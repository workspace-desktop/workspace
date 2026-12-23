"""Remove expired entries from the user's freedesktop home Trash."""

from contextlib import contextmanager, ExitStack
from datetime import datetime, timedelta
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
WORK = ".workspace-cleanup"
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


def put_back(work, token, files, info, name):
    record = exists(work, f"{token}.trashinfo")
    if exists(files, name) or (record and exists(info, f"{name}.trashinfo")):
        name = token  # Something new has the old name by now.
    if exists(work, token):
        os.rename(token, name, src_dir_fd=work, dst_dir_fd=files)
    if record:
        os.rename(f"{token}.trashinfo", f"{name}.trashinfo", src_dir_fd=work, dst_dir_fd=info)


def remove_expired(work, files, info, name, saved, device):
    """Take an entry and its record out of the Trash, then delete both."""
    metadata = f"{name}.trashinfo"
    entry = entry_stat(files, name)
    if entry.st_dev != device:
        raise OSError("Refusing to cross a filesystem boundary")
    token = secrets.token_hex(8)
    try:
        os.rename(name, token, src_dir_fd=files, dst_dir_fd=work)
        os.rename(metadata, f"{token}.trashinfo", src_dir_fd=info, dst_dir_fd=work)
        # The move changes the ctime, and of a folder maybe the mtime, so this leaves them out.
        moved, record = entry_stat(work, token), entry_stat(work, f"{token}.trashinfo")
        if (moved.st_ino, record.st_ino, record.st_mtime_ns) != (entry.st_ino, saved[1], saved[3]):
            put_back(work, token, files, info, name)
            return
        remove_entry(work, token, entry_stat(work, token), device)
        os.unlink(f"{token}.trashinfo", dir_fd=work)
    except (OSError, RecursionError):
        put_back(work, token, files, info, name)
        raise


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
        # What a run left behind that was stopped halfway.
        for name in os.listdir(work):
            try:
                remove_entry(work, name, entry_stat(work, name), device)
            except (OSError, RecursionError):
                errors += 1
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
