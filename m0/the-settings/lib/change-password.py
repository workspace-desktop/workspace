"""Send credentials to the local passwd program through a private terminal."""

import errno
import os
import pty
import re
import resource
import select
import signal
import sys
import termios
import time


PROMPTS = (
    rb"(?:\(current\) UNIX password|current (?:UNIX )?password|old password): *",
    rb"(?:enter )?new (?:UNIX )?password: *",
    rb"(?:retype|repeat|re-enter|confirm|verify)(?: the)? new (?:UNIX )?password: *",
)
PROMPTS = tuple(re.compile(text, re.I) for text in PROMPTS)
PROMPT_END = re.compile(rb"[:?][ \t]*$")


def converse(argv, current, new, timeout=30):
    pid, fd = pty.fork()
    if pid == 0:
        try:
            os.execve(argv[0], argv, {"PATH": "/usr/bin:/bin", "LC_ALL": "C", "LANGUAGE": "C"})
        finally:
            os._exit(127)

    deadline = time.monotonic() + timeout
    stage = 0 if current else 1
    pending = b""
    reaped = asked = False
    try:
        while select.select([fd], [], [], max(0, deadline - time.monotonic()))[0]:
            try:
                chunk = os.read(fd, 4096)
            except OSError as error:
                if error.errno != errno.EIO:
                    raise
                chunk = b""
            if not chunk:
                break
            lines = (pending + chunk).splitlines(keepends=True)
            pending = b""
            if lines and asked:
                # The space after the last prompt can come in a read of its own.
                lines[0] = lines[0].lstrip(b" ")
                asked = not lines[0]
            for line in lines:
                if line.endswith((b"\r", b"\n")):
                    if PROMPT_END.search(line.rstrip(b"\r\n")):
                        return 3
                else:
                    pending = line
            if len(pending) > 4096:
                return 3
            if not PROMPT_END.search(pending):
                continue
            if stage >= len(PROMPTS) or not PROMPTS[stage].fullmatch(pending):
                return 3
            if termios.tcgetattr(fd)[3] & (termios.ECHO | termios.ECHONL):
                return 3
            secret = current if stage == 0 else new
            if os.write(fd, secret + b"\n") != len(secret) + 1:
                return 3
            pending = b""
            asked = True
            stage += 1
            if time.monotonic() >= deadline:
                return 3

        while time.monotonic() < deadline:
            done, status = os.waitpid(pid, os.WNOHANG)
            if done:
                reaped = True
                if stage == len(PROMPTS) and os.waitstatus_to_exitcode(status) == 0:
                    return 0
                return 1 if stage <= 1 else 2
            time.sleep(0.01)
        return 3
    finally:
        if not reaped:
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            os.waitpid(pid, 0)
        os.close(fd)


def main():
    resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    if os.getuid() == 0 or os.getuid() != os.geteuid():
        return 3
    fields = sys.stdin.buffer.read(1155).split(b"\n")
    if len(fields) != 3:
        return 3
    current, new, end = fields
    if end or len(current) > 1024 or not 1 <= len(new) <= 128:
        return 3
    if any(byte < 32 or byte == 127 for byte in current + new):
        return 3
    return converse(("/usr/bin/passwd",), current, new)


if __name__ == "__main__":
    try:
        result = main()
    except Exception:
        result = 3
    print(result)
    sys.exit(result)
