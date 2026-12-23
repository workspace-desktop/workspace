"""Copy a bounded, regular image to a private file for header checks and decoding."""

import os
import stat
import sys


MAX_BYTES = 1024 * 1024
PNG = b"\x89PNG\r\n\x1a\n"
JPEG = b"\xff\xd8\xff"


def copy_image(source, destination):
    fd = os.open(source, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_size > MAX_BYTES:
            return False
        data = stream.read(MAX_BYTES + 1)
    if len(data) > MAX_BYTES or not data.startswith((PNG, JPEG)):
        return False
    fd = os.open(destination, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as stream:
        stream.write(data)
    return True


if __name__ == "__main__":
    try:
        copied = copy_image(*sys.argv[1:])
    except OSError:
        copied = False
    sys.exit(0 if copied else 1)
