"""Exercise the PTY conversation with a stand-in for passwd."""

import importlib.util
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

SPEC = importlib.util.spec_from_file_location(
    "change_password", Path(__file__).resolve().parents[1] / "lib/change-password.py"
)
PASSWORD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(PASSWORD)

MOCK = r"""
import sys
import termios
import time

def hide_input():
    fd = sys.stdin.fileno()
    attrs = termios.tcgetattr(fd)
    attrs[3] &= ~(termios.ECHO | termios.ECHONL)
    termios.tcsetattr(fd, termios.TCSANOW, attrs)

def read(prompt, expected):
    if "split" in sys.argv[1]:
        sys.stdout.write(prompt[:-1])
        sys.stdout.flush()
        time.sleep(0.1)
        prompt = " "
    sys.stdout.write(prompt)
    sys.stdout.flush()
    value = sys.stdin.buffer.readline()
    assert not termios.tcgetattr(sys.stdin.fileno())[3] & (termios.ECHO | termios.ECHONL)
    assert value == expected + b'\n'

mode = sys.argv[1]
if mode != "echo":
    hide_input()
bad_prompt = {
    "unexpected": "PIN: ",
    "generic": "Password: ",
    "order": "New password: ",
    "echo": "(current) UNIX password: ",
}.get(mode)
if bad_prompt:
    read(bad_prompt, b"")
    sys.exit(1)
if not mode.startswith("no-current"):
    read("(current) UNIX password: ", b"current secret")
if mode == "bad-current":
    sys.exit(1)
read("New password: ", "new secret ä".encode())
if mode == "reject-new":
    sys.exit(1)
read("Retype new password: ", "new secret ä".encode())
"""


class PasswordTest(unittest.TestCase):
    def converse(self, mode, current=b"current secret", timeout=3):
        argv = (sys.executable, "-I", "-c", MOCK, mode)
        return PASSWORD.converse(argv, current, "new secret ä".encode(), timeout)

    def test_the_space_after_a_prompt_can_come_later(self):
        for mode in ("split", "no-current split"):
            current = b"" if mode.startswith("no") else b"current secret"
            self.assertEqual(self.converse(mode, current), 0)

    def test_password_change_uses_three_prompts_without_echo(self):
        self.assertEqual(self.converse("normal"), 0)

    def test_account_with_no_password_can_start_at_new_password(self):
        self.assertEqual(self.converse("no-current", current=b""), 0)

    def test_wrong_current_password(self):
        self.assertEqual(self.converse("bad-current"), 1)

    def test_new_password_rejection(self):
        self.assertEqual(self.converse("reject-new"), 2)

    def test_unknown_prompt_gets_no_secret(self):
        self.check_refusal("unexpected")

    def test_generic_password_prompt_gets_no_secret(self):
        self.check_refusal("generic")

    def test_prompt_out_of_order_gets_no_secret(self):
        self.check_refusal("order")

    def test_prompt_with_echo_on_gets_no_secret(self):
        self.check_refusal("echo")

    def check_refusal(self, mode):
        with patch.object(PASSWORD.os, "write", wraps=PASSWORD.os.write) as write:
            self.assertEqual(self.converse(mode), 3)
            write.assert_not_called()


if __name__ == "__main__":
    unittest.main()
