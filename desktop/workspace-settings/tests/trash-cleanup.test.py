"""Exercise the local Trash cleaner with directories created by the test."""

import ctypes
from datetime import datetime
import errno
import importlib.util
from itertools import product
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


SPEC = importlib.util.spec_from_file_location(
    "trash_cleanup", Path(__file__).resolve().parents[1] / "lib/trash-cleanup.py"
)
CLEANER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CLEANER)
NOW = datetime(2026, 12, 13)
OLD = "2026-10-01T10:00:00"


class CleanupTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.data = Path(tmp.name) / "data"
        self.trash = self.data / "Trash"
        self.files = self.trash / "files"
        self.info = self.trash / "info"
        self.files.mkdir(parents=True)
        self.info.mkdir()
        self.outside = Path(tmp.name) / "outside"
        self.outside.mkdir()
        self.sentinel = self.outside / "keep"
        self.sentinel.write_text("outside Trash")

    def metadata(self, name, date=OLD):
        path = self.info / f"{name}.trashinfo"
        path.write_text(f"[Trash Info]\nPath=/{name}\nDeletionDate={date}\n")
        return path

    def left(self):
        found = sorted(str(p.relative_to(self.trash)) for p in self.trash.rglob("*"))
        return [] if found == ["files", "info"] else found

    def entries(self):
        """What is in the Trash: the text of each entry with the name of its record."""
        found = {}
        for path in self.files.iterdir():
            text = path.read_text() if path.is_file() else sorted(p.name for p in path.iterdir())[0]
            record = self.info / f"{path.name}.trashinfo"
            found[text] = record.read_text().splitlines()[1] if record.exists() else None
        return found

    def cleanup(self, days=30):
        return CLEANER.cleanup(self.data, days, NOW)

    def test_only_expired_entries_and_their_metadata_are_deleted(self):
        for name, date in (("old", OLD), ("cutoff", "2026-11-13T00:00:00"),
                           ("recent", "2026-12-12T10:00:00"), ("invalid", "20201001")):
            (self.files / name).write_text(name)
            self.metadata(name, date)
        (self.files / "no-date").touch()
        self.metadata("orphan")
        self.assertEqual(self.cleanup(0), 0)
        self.assertTrue((self.files / "old").exists())
        self.assertEqual(self.cleanup(), 0)
        self.assertEqual(sorted(p.name for p in self.files.iterdir()), ["cutoff", "invalid", "no-date", "recent"])
        self.assertEqual(sorted(p.name for p in self.info.iterdir()), [
            "cutoff.trashinfo", "invalid.trashinfo", "orphan.trashinfo", "recent.trashinfo"
        ])
        self.assertTrue(self.sentinel.exists())

    def test_nested_directories_and_symlinks_are_removed_without_following_links(self):
        nested = self.files / "old-folder" / "nested"
        nested.mkdir(parents=True)
        (nested / "file").touch()
        (nested / "link").symlink_to(self.outside, target_is_directory=True)
        (self.files / "old-link").symlink_to(self.outside, target_is_directory=True)
        self.metadata("old-folder")
        self.metadata("old-link")
        self.assertEqual(self.cleanup(), 0)
        self.assertEqual(list(self.files.iterdir()), [])
        self.assertTrue(self.sentinel.exists())

    def test_a_link_on_the_way_to_the_data_folder_is_followed(self):
        (self.files / "old").touch()
        self.metadata("old")
        link = self.data.parent / "link"
        link.symlink_to(self.data.parent, target_is_directory=True)
        self.assertEqual(CLEANER.cleanup(link / "data", 30, NOW), 0)
        self.assertEqual(list(self.files.iterdir()), [])

    def test_symlinked_trash_or_required_subdirectory_is_refused(self):
        for target in (self.trash, self.files, self.info):
            with self.subTest(target=target.name):
                saved = target.with_name(f"{target.name}-saved")
                target.rename(saved)
                target.symlink_to(saved, target_is_directory=True)
                try:
                    with self.assertRaises(OSError):
                        self.cleanup()
                finally:
                    target.unlink()
                    saved.rename(target)

    def test_expunge_staging_and_other_volumes_are_left_alone(self):
        volume = self.outside / ".Trash-123"
        (volume / "files").mkdir(parents=True)
        (volume / "files" / "old").touch()
        (self.trash / "expunged").symlink_to(self.outside, target_is_directory=True)
        (self.files / "old").touch()
        self.metadata("old")
        self.assertEqual(self.cleanup(), 0)
        self.assertFalse((self.files / "old").exists())
        self.assertTrue(self.sentinel.exists())
        self.assertTrue((volume / "files" / "old").exists())
        self.assertTrue((self.trash / "expunged").is_symlink())

    def test_symlinked_and_special_metadata_are_ignored(self):
        for name in ("symlink", "fifo"):
            (self.files / name).touch()
        (self.info / "symlink.trashinfo").symlink_to(self.metadata("orphan"))
        os.mkfifo(self.info / "fifo.trashinfo")
        self.assertEqual(self.cleanup(), 0)
        self.assertEqual(sorted(p.name for p in self.files.iterdir()), ["fifo", "symlink"])

    def test_replaced_metadata_cannot_authorize_deletion(self):
        (self.files / "old").touch()
        self.metadata("old")
        original = CLEANER.trash_date

        def retrash(fd, name):
            result = original(fd, name)
            # Some kernels give two changes within a few milliseconds the same time.
            os.utime(self.metadata("old", "2026-12-12T10:00:00"), (NOW.timestamp(), NOW.timestamp()))
            return result

        with patch.object(CLEANER, "trash_date", retrash):
            self.assertEqual(self.cleanup(), 0)
        self.assertTrue((self.files / "old").exists())

    def test_a_folder_restored_during_the_cleanup_keeps_its_files(self):
        folder = self.files / "old"
        folder.mkdir()
        (folder / "a").touch()
        self.metadata("old")
        original = CLEANER.remove_entry
        restored = self.outside / "restored"

        def restore(parent, name, info, device):
            if not restored.exists():
                try:
                    folder.rename(restored)
                except FileNotFoundError:
                    pass  # What a file manager gets when the entry is gone.
            original(parent, name, info, device)

        with patch.object(CLEANER, "remove_entry", restore):
            self.assertEqual(self.cleanup(), 0)
        self.assertFalse(restored.exists())
        self.assertEqual(self.left(), [])

    def test_an_entry_replaced_at_the_last_moment_goes_back(self):
        (self.files / "old").write_text("old")
        self.metadata("old")
        original = CLEANER.secrets.token_hex

        def replace(size):
            if (self.files / "old").exists() and (self.files / "old").read_text() == "old":
                (self.files / "new").write_text("new file")
                (self.files / "new").rename(self.files / "old")
            return original(size)

        with patch.object(CLEANER.secrets, "token_hex", replace):
            self.assertEqual(self.cleanup(), 0)
        self.assertEqual(self.entries(), {"new file": "Path=/old"})
        self.assertFalse((self.trash / CLEANER.WORK).exists())

    def test_an_entry_that_cannot_be_deleted_stays_in_the_trash(self):
        (self.files / "old").mkdir()
        (self.files / "old" / "a").touch()
        self.metadata("old")
        (self.files / "taken").write_text("mine")
        self.metadata("taken")

        def fail(parent, name, info, device):
            if name == "taken":
                (self.files / "taken").write_text("newer")
            raise PermissionError("read-only")

        with patch.object(CLEANER, "remove_entry", fail):
            self.assertEqual(self.cleanup(), 2)
        self.assertEqual(self.entries(), {"a": "Path=/old", "mine": "Path=/taken", "newer": None})
        self.assertFalse((self.trash / CLEANER.WORK).exists())

    def test_a_record_that_cannot_be_deleted_is_no_entry(self):
        (self.files / "old").touch()
        self.metadata("old")
        unlink = os.unlink

        def fail(name, **kwargs):
            if name == "old.trashinfo":
                raise OSError(errno.EIO, "no")
            unlink(name, **kwargs)

        with patch.object(CLEANER.os, "unlink", fail):
            self.assertEqual(self.cleanup(), 1)
        self.assertEqual([*self.files.iterdir(), *self.info.iterdir()], [])
        self.assertEqual(self.cleanup(), 0)
        self.assertEqual(self.left(), [])

    def test_a_stop_right_after_the_deletion_leaves_no_record_as_an_entry(self):
        (self.files / "old").touch()
        self.metadata("old")
        remove = CLEANER.remove_entry

        def stop(*args):
            remove(*args)
            raise KeyboardInterrupt

        with patch.object(CLEANER, "remove_entry", stop):
            with self.assertRaises(KeyboardInterrupt):
                self.cleanup()
        self.assertEqual([*self.files.iterdir(), *self.info.iterdir()], [])
        self.assertEqual(self.cleanup(), 0)
        self.assertEqual(self.left(), [])

    def test_an_entry_whose_record_cannot_be_moved_keeps_its_name(self):
        (self.files / "old").touch()
        self.metadata("old")
        move = CLEANER.move

        def fail(name, *args):
            if name == "old.trashinfo":
                raise PermissionError("no")
            move(name, *args)

        with patch.object(CLEANER, "move", fail):
            self.assertEqual(self.cleanup(), 1)
        self.assertEqual(self.left(), ["files", "files/old", "info", "info/old.trashinfo"])

    def test_a_file_system_without_safe_renames_keeps_everything(self):
        (self.files / "old").touch()
        self.metadata("old")

        def fail(*args):
            ctypes.set_errno(errno.EINVAL)
            return -1

        with patch.object(CLEANER.LIBC, "renameat2", fail):
            self.assertEqual(self.cleanup(), 1)
        self.assertEqual(self.left(), ["files", "files/old", "info", "info/old.trashinfo"])

    def stopped_after(self, moves, step):
        """Run step in a process that ends right after that many moves. False if it made fewer."""
        child = os.fork()
        if child == 0:
            move, count = CLEANER.move, 0

            def counted(*args):
                nonlocal count
                move(*args)
                count += 1
                if count == moves:
                    os._exit(9)

            CLEANER.move = counted
            try:
                step()
            finally:
                os._exit(0)
        return os.waitstatus_to_exitcode(os.waitpid(child, 0)[1]) == 9

    def test_a_run_that_stops_after_any_move_loses_nothing(self):
        def newer(record):
            (self.files / "old").write_text("newer")
            if record:
                (self.info / "old.trashinfo").write_text("[Trash Info]\nPath=/newer\n")

        def rollback(record):
            def fail(*args):
                newer(record)
                raise PermissionError("read-only")

            with patch.object(CLEANER, "remove_entry", fail):
                self.cleanup()

        def recovery(record):
            slot = self.trash / CLEANER.WORK / "new-1"
            slot.mkdir(parents=True)
            (self.files / "old").rename(slot / "old")
            (self.info / "old.trashinfo").rename(slot / "old.trashinfo")
            newer(record)
            self.cleanup()

        def contest(record):
            """Another program takes the old name right before a move to it."""
            move = CLEANER.move

            def late(name, source, new_name, target):
                if new_name == "old" and os.path.samestat(os.fstat(target), self.files.stat()):
                    newer(record)
                move(name, source, new_name, target)

            with patch.object(CLEANER, "move", late), patch.object(CLEANER, "remove_entry", side_effect=PermissionError):
                self.cleanup()

        for step, record in product((rollback, recovery, contest), (True, False)):
            for moves in range(1, 9):
                with self.subTest(step=step.__name__, record=record, moves=moves):
                    for path in (*self.files.iterdir(), *self.info.iterdir()):
                        path.unlink()
                    (self.files / "old").write_text("mine")
                    self.metadata("old")
                    stopped = self.stopped_after(moves, lambda: step(record))
                    self.assertEqual(CLEANER.cleanup(self.data, 30, datetime(2026, 10, 2)), 0)
                    entries = self.entries()
                    self.assertEqual(entries["mine"], "Path=/old")
                    self.assertFalse((self.trash / CLEANER.WORK).exists())
                    if not stopped:
                        self.assertEqual(sorted(entries), ["mine"] if step is contest else ["mine", "newer"])
                        break
            else:
                self.fail("the run never came to its end")

    def test_an_interrupted_run_is_finished_by_the_next_one(self):
        work = self.trash / CLEANER.WORK
        (work / "expired-1" / "a" / "b").mkdir(parents=True)
        (work / "expired-1" / "a.trashinfo").touch()
        self.assertEqual(self.cleanup(), 0)
        self.assertEqual(self.left(), [])

    def test_what_an_interrupted_run_had_not_checked_goes_back(self):
        work = self.trash / CLEANER.WORK
        for number, name in enumerate(("both", "alone", "taken")):
            (work / f"new-{number}").mkdir(parents=True)
            (work / f"new-{number}" / name).write_text(name)
            if name != "alone":
                self.metadata(name, "2026-12-12T10:00:00").rename(work / f"new-{number}" / f"{name}.trashinfo")
        self.metadata("alone", "2026-12-12T10:00:00")
        (work / "new-9").mkdir()
        (self.files / "taken").write_text("newer")
        self.assertEqual(self.cleanup(), 0)
        self.assertFalse(work.exists())
        self.assertEqual(self.entries(), {"both": "Path=/both", "alone": "Path=/alone", "taken": "Path=/taken", "newer": None})
        self.assertTrue((self.files / "alone").exists())

    def test_a_move_never_replaces_a_file(self):
        (self.files / "a").write_text("a")
        (self.info / "b").write_text("b")
        with CLEANER.directory(self.files) as files, CLEANER.directory(self.info) as info:
            with self.assertRaises(FileExistsError):
                CLEANER.move("a", files, "b", info)
            CLEANER.move("a", files, "c", info)
        self.assertEqual((self.info / "b").read_text(), "b")
        self.assertEqual((self.info / "c").read_text(), "a")

    def test_a_second_run_leaves_the_first_one_alone(self):
        (self.files / "old").touch()
        self.metadata("old")
        with CLEANER.directory(self.trash) as trash, CLEANER.work_folder(trash) as work:
            self.assertIsNotNone(work)
            self.assertEqual(self.cleanup(), 0)
            self.assertTrue((self.files / "old").exists())
        self.assertEqual(self.cleanup(), 0)
        self.assertEqual(self.left(), [])

    def test_a_link_in_place_of_the_work_folder_is_refused(self):
        (self.files / "old").touch()
        self.metadata("old")
        (self.trash / CLEANER.WORK).symlink_to(self.outside, target_is_directory=True)
        with self.assertRaises(OSError):
            self.cleanup()
        self.assertTrue((self.files / "old").exists())
        self.assertTrue(self.sentinel.exists())

    def test_oversized_metadata_is_ignored(self):
        (self.files / "big").touch()
        padding = "x" * (CLEANER.INFO_LIMIT + 64)
        (self.info / "big.trashinfo").write_text(f"[Trash Info]\nPath={self.sentinel}\nDeletionDate={OLD}\n{padding}\n")
        self.assertEqual(self.cleanup(), 0)
        self.assertTrue((self.files / "big").exists())


if __name__ == "__main__":
    unittest.main()
