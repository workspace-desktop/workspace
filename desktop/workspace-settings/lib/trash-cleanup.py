"""Remove expired entries from the user's freedesktop home Trash."""

from contextlib import contextmanager, ExitStack, suppress
import ctypes
from datetime import datetime, timedelta
import errno
import fcntl
import os
from pathlib import Path
import re
import secrets
import stat
import sys


DIR_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
INFO_LIMIT = 16 * 1024
# Entries are deleted in this folder of the Trash. Nobody can restore one from there halfway.
# Each one is in a folder of its own, called "new" plus a number. While the entry is being
# deleted, after the check, the folder is called "expired" plus the number.
WORK = ".workspace-cleanup"
LIBC = ctypes.CDLL(None, use_errno=True)
RENAME_NOREPLACE = 1
DELETION_DATE = re.compile(rb"DeletionDate=([0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2})")


@contextmanager
def directory(name, parent=None):
    fd = os.open(name, DIR_FLAGS, dir_fd=parent)
    try:
        yield fd
    finally:
        os.close(fd)


def identity(info):
    return info.st_dev, info.st_ino, info.st_ctime_ns, info.st_mtime_ns


def entry_stat(parent, name):
    return os.stat(name, dir_fd=parent, follow_symlinks=False)


def trash_date(parent, name):
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
    except OSError:
        return None
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_size > INFO_LIMIT:
            return None
        chunks = []
        total = 0
        while total <= INFO_LIMIT:
            chunk = os.read(fd, INFO_LIMIT + 1 - total)
            if not chunk:
                break
            chunks.append(chunk)
            total += len(chunk)
        if total > INFO_LIMIT:
            return None
        data = chunks[0] if len(chunks) == 1 else b"".join(chunks)
    finally:
        os.close(fd)
    lines = data.splitlines()
    if not lines or lines[0] != b"[Trash Info]":
        return None
    for line in lines[1:]:
        if line.startswith(b"["):
            break
        if line.startswith(b"DeletionDate="):
            match = DELETION_DATE.fullmatch(line)
            if match is None:
                break
            try:
                return datetime.fromisoformat(match[1].decode("ascii")), identity(info)
            except ValueError:
                break
    return None


def remove_entry(parent, name, info, device):
    if info.st_dev != device:
        raise OSError("Refusing to cross a filesystem boundary")
    if stat.S_ISDIR(info.st_mode):
        with directory(name, parent) as child:
            opened = os.fstat(child)
            if identity(opened) != identity(info):
                raise OSError("Trash entry changed")
            for entry in os.listdir(child):
                remove_entry(child, entry, entry_stat(child, entry), device)
            latest = entry_stat(parent, name)
            if (latest.st_dev, latest.st_ino) != (opened.st_dev, opened.st_ino):
                raise OSError("Trash entry changed")
            os.rmdir(name, dir_fd=parent)
    else:
        if identity(entry_stat(parent, name)) != identity(info):
            raise OSError("Trash entry changed")
        os.unlink(name, dir_fd=parent)


@contextmanager
def work_folder(trash):
    """The private folder, or None while another run has it."""
    try:
        os.mkdir(WORK, 0o700, dir_fd=trash)
    except FileExistsError:
        pass
    with directory(WORK, trash) as work:
        try:
            fcntl.flock(work, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            yield None
            return
        try:
            yield work
        finally:
            try:
                os.rmdir(WORK, dir_fd=trash)
            except OSError:
                pass  # Something is left in it. The next run tries again.


def exists(parent, name):
    try:
        entry_stat(parent, name)
        return True
    except FileNotFoundError:
        return False


def move(name, source, new_name, target):
    """Rename without ever replacing something that has the new name.

    Some file systems, such as NFS, cannot do that. The first move of an entry fails
    there, so the Trash stays as it is.
    """
    if LIBC.renameat2(source, os.fsencode(name), target, os.fsencode(new_name), RENAME_NOREPLACE) != 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code), name)


def put_back(slot, token, files, info):
    """Move an entry and its record back to the Trash.

    Both get the token as their name, which nobody else uses. So neither move can meet
    another file, and a run that stops after the first one leaves the second to the next
    run. File managers show and restore the name in the record.
    """
    # On overlayfs a folder that is already open does not list what came in later.
    with directory(".", slot) as fresh:
        names = sorted(os.listdir(fresh), key=len)
    if not names:
        return
    # The entry comes in first and goes out last, so what is alone here is the entry.
    name = names[0]
    if len(names) > 1:
        move(names[1], slot, f"{token}.trashinfo", info)
    elif not exists(info, f"{token}.trashinfo"):
        # Its record never came in, so it still has the old name.
        try:
            return move(name, slot, name, files)
        except FileExistsError:
            pass
    move(name, slot, token, files)


def finish(work, files, info, device):
    """What a run left behind that was stopped halfway."""
    errors = 0
    for name in os.listdir(work):
        try:
            if name.startswith("expired-"):
                remove_entry(work, name, entry_stat(work, name), device)
            else:
                with directory(name, work) as slot:
                    put_back(slot, name.removeprefix("new-"), files, info)
                os.rmdir(name, dir_fd=work)
        except (OSError, RecursionError):
            errors += 1
    return errors


def remove_expired(work, files, info, name, saved, device):
    """Take an entry and its record out of the Trash, then delete both."""
    record = f"{name}.trashinfo"
    entry = entry_stat(files, name)
    if entry.st_dev != device:
        raise OSError("Refusing to cross a filesystem boundary")
    token = secrets.token_hex(8)
    folder = f"new-{token}"
    os.mkdir(folder, 0o700, dir_fd=work)
    with directory(folder, work) as slot:
        try:
            move(name, files, name, slot)
            move(record, info, record, slot)
            # The move changes the ctime, and of a folder maybe the mtime, so this leaves them out.
            moved, written = entry_stat(slot, name), entry_stat(slot, record)
            if (moved.st_ino, written.st_ino, written.st_mtime_ns) == (entry.st_ino, saved[1], saved[3]):
                os.rename(folder, f"expired-{token}", src_dir_fd=work, dst_dir_fd=work)
                folder = f"expired-{token}"
                try:
                    remove_entry(slot, name, moved, device)
                except BaseException:
                    # What could not be deleted goes back, also when a later run has to do it.
                    # If only the record is left, the next run deletes it.
                    if exists(slot, name):
                        os.rename(folder, f"new-{token}", src_dir_fd=work, dst_dir_fd=work)
                        folder = f"new-{token}"
                    raise
                os.unlink(record, dir_fd=slot)
        finally:
            if folder.startswith("new-"):
                put_back(slot, token, files, info)
            # What is left in it is for the next run. The first error is the one to report.
            with suppress(OSError):
                os.rmdir(folder, dir_fd=work)


def cleanup(data_home, days, now=None):
    if not 1 <= days <= 2_147_483_647:
        return 0
    try:
        cutoff = (now or datetime.now()) - timedelta(days=days)
    except OverflowError:
        return 0
    root = Path(data_home)
    if not root.is_absolute() or ".." in root.parts:
        raise ValueError("Expected an absolute data directory")
    # The way to the data folder may go through links, such as a /home on another
    # disk. From Trash down no link is followed.
    root = Path(os.path.realpath(root))

    with ExitStack() as stack:
        try:
            data = stack.enter_context(directory("/"))
            for part in root.parts[1:]:
                data = stack.enter_context(directory(part, data))
            trash = stack.enter_context(directory("Trash", data))
            files = stack.enter_context(directory("files", trash))
            info = stack.enter_context(directory("info", trash))
        except FileNotFoundError:
            return 0
        device = os.fstat(trash).st_dev
        if os.fstat(files).st_dev != device or os.fstat(info).st_dev != device:
            raise OSError("Trash directories must be on the same filesystem")
        errors = 0
        expired = []
        with os.scandir(files) as entries:
            for item in entries:
                try:
                    parsed = trash_date(info, f"{item.name}.trashinfo")
                except OSError:
                    errors += 1
                    continue
                if parsed is not None and parsed[0] < cutoff:
                    expired.append((item.name, parsed[1]))
        if not expired and not exists(trash, WORK):
            return 0
        work = stack.enter_context(work_folder(trash))
        if work is None:
            return 0
        errors += finish(work, files, info, device)
        for name, saved in expired:
            try:
                if identity(entry_stat(info, f"{name}.trashinfo")) == saved:
                    remove_expired(work, files, info, name, saved, device)
            except FileNotFoundError:
                continue  # Another Trash client can restore an entry at any time.
            except (OSError, RecursionError):
                errors += 1
        return errors


if __name__ == "__main__":
    data_home = os.environ.get("XDG_DATA_HOME", "")
    if not os.path.isabs(data_home):
        data_home = str(Path.home() / ".local" / "share")
    try:
        errors = cleanup(data_home, int(sys.argv[1]))
    except (OSError, ValueError):
        sys.exit("Could not open the home Trash for automatic cleanup.")
    if errors:
        sys.exit(f"Could not remove {errors} expired items from the home Trash.")
