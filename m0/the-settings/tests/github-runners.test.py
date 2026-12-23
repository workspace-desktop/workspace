"""Run under dbus-run-session in a fresh PID namespace. No real unit or runner is used."""

from contextlib import contextmanager
import hashlib
from http.server import BaseHTTPRequestHandler, HTTPServer
import io
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import unittest
from unittest.mock import patch
import urllib.request

# On the host the helper would find the real runners of this account.
if Path("/proc/1/comm").read_text().strip() == "systemd":
    sys.exit("Run this test in a fresh PID namespace.")

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "tools"))
import github_runners as runners
import runner_setup as setup

URL = "https://github.com/group/first"
COMMAND = f"./config.sh --url {URL} --token FAKE_TOKEN"
CONFIG = b"""#!/bin/sh
test "$ACTIONS_RUNNER_INPUT_TOKEN" = FAKE_TOKEN || exit 1
case "$*" in *FAKE_TOKEN*) exit 2;; esac
echo '{"agentName":"desktop","gitHubUrl":"https://github.com/group/first"}' > .runner
"""


def archive(files):
    stream = io.BytesIO()
    with tarfile.open(fileobj=stream, mode="w:gz") as tar:
        for name, body in files.items():
            item = tarfile.TarInfo(name)
            item.size, item.mode = len(body), 0o755
            tar.addfile(item, io.BytesIO(body))
    return stream.getvalue()


@contextmanager
def releases(body, bad=False):
    arch = setup.ARCH[setup.platform.machine()]
    name = f"actions-runner-linux-{arch}-2.3.4.tar.gz"
    digest = hashlib.sha256(b"wrong" if bad else body).hexdigest()
    data = {"tag_name": "v2.3.4", "assets": [{"name": name, "digest": "sha256:" + digest}]}

    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps(data).encode() if self.path == "/latest" else body)

        def log_message(self, *_):
            pass

    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.01,))
        thread.start()
        mapping = {setup.RELEASES: "latest", setup.BASE + "v2.3.4/" + name: name}
        try:
            def local(url):
                return urllib.request.urlopen(f"http://127.0.0.1:{server.server_port}/{mapping[url]}")
            with patch.object(setup, "fetch", local):
                yield
        finally:
            server.shutdown()
            thread.join()


class FakeSystemd:
    def __init__(self):
        self.enabled, self.active, self.failed = set(), set(), set()

    def __call__(self, action, *args, **kwargs):
        if action == "show":
            def props(unit):
                state = "failed" if unit in self.failed else "active" if unit in self.active else "inactive"
                boot = "enabled" if unit in self.enabled else "disabled"
                return f"Id={unit}\nActiveState={state}\nUnitFileState={boot}\nResult=start-limit-hit"
            return "\n\n".join(map(props, args[2:]))
        if action == "enable":
            self.enabled.add(args[-1])
        elif action == "disable":
            self.enabled.discard(args[-1])
        elif action == "start":
            self.active.add(args[-1])
        elif action == "stop":
            self.active.discard(args[-1])
        elif action == "reset-failed":
            self.failed.discard(args[-1])


class Runners(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        home = self.home = Path(tmp.name)
        data = home / "data/workspace/github-runners"
        self.manager = FakeSystemd()
        self.enterContext(patch.multiple(runners, HOME=home, DATA=data, INDEX=data / "folders.json",
                                         UNITS=home / "units", system=self.manager))
        self.enterContext(patch.dict(os.environ, XDG_DATA_HOME=str(home / "data")))
        self.addCleanup(signal.signal, signal.SIGTERM, signal.getsignal(signal.SIGTERM))

    def folder(self, name="first"):
        path = self.home / name
        (path / "bin").mkdir(parents=True)
        (path / "_diag").mkdir()
        (path / "config.sh").write_bytes(CONFIG)
        (path / "run.sh").write_text("#!/bin/bash\nsleep 5\n")
        (path / "run.sh").chmod(0o700)
        (path / ".runner").write_text(json.dumps({"agentName": "desktop",
            "gitHubUrl": "https://github.com/group/" + path.name}), encoding="utf-8-sig")
        return path

    def fake_process(self, path, kind):
        # Linux reports the interpreter as exe for shell scripts. Give each
        # fixture its own executable so tests also check the inode comparison.
        exe = path / "bin" / ("Runner." + kind)
        shutil.copy(sys.executable, exe)
        (path / "run").write_text("import time; time.sleep(20)")
        proc = subprocess.Popen([exe, "run"], cwd=path, stderr=subprocess.DEVNULL)
        self.addCleanup(proc.wait)
        self.addCleanup(proc.terminate)
        return proc

    def rows(self):
        return runners.discover(runners.registry())

    def registered(self, script="exit 0"):
        path = self.folder()
        (path / "run.sh").write_text("#!/bin/sh\n" + script + "\n")
        row, = self.rows()
        runners.mutate(dict(row, action="boot", enabled=True))
        return path, row

    def serve(self, row, **kwargs):
        return subprocess.run([runners.PYTHON, "-I", "-B", runners.SCRIPT, "serve", row["id"]],
                              timeout=3, capture_output=True, text=True, **kwargs)

    def test_a_folder_that_cannot_be_read_keeps_its_row(self):
        path, row = self.registered()
        self.folder("second")
        path.chmod(0)
        self.addCleanup(path.chmod, 0o700)
        rows = {r["name"] + Path(r["path"]).name: r for r in self.rows()}
        self.assertEqual({k: r["missing"] for k, r in rows.items()}, {"desktopfirst": True, "desktopsecond": False})

    def test_identity_survives_remount(self):
        path, row = self.registered()
        self.assertEqual(row["identity"], str(path.stat().st_ino))
        index = runners.registry()
        saved = index["known"][row["id"]]
        saved["identity"] = "999999:" + row["identity"]
        runners.write(runners.INDEX, json.dumps(index))
        self.assertFalse(self.rows()[0]["missing"])
        self.assertEqual(self.serve(row).returncode, 0)
        runners.mutate(dict(saved, action="boot", enabled=False))
        self.assertEqual(runners.registry()["known"][row["id"]]["identity"], row["identity"])
        path.rename(self.home / "old")
        replacement = self.folder()
        self.assertNotEqual(replacement.stat().st_ino, int(row["identity"]))
        self.assertTrue(next(r for r in self.rows() if r["path"] == str(replacement))["missing"])
        self.assertEqual(self.serve(row).returncode, 78)

    def test_saved_status_is_per_folder(self):
        self.registered()
        self.folder("second")
        self.assertEqual([row["known"] for row in self.rows()], [True, False])

    def test_runner_path(self):
        path, row = self.registered('echo "$PATH"')
        normal = os.environ["PATH"] + "\n"
        self.assertEqual(self.serve(row).stdout, normal)
        (path / ".path").write_text("/custom/tools:/usr/bin\n")
        self.assertEqual(self.serve(row).stdout, "/custom/tools:/usr/bin\n")
        (path / ".path").write_text("\n")
        self.assertEqual(self.serve(row).stdout, normal)

    def test_setup_path(self):
        dirs = [self.home / suffix for suffix in (".cargo/bin", ".local/bin", ".bun/bin")]
        for d in dirs:
            d.mkdir(parents=True)
        config = CONFIG + b'echo "$PATH" > .path\n'
        with patch.dict(os.environ, HOME=str(self.home), PATH="/usr/bin:" + str(dirs[0])), \
                releases(archive({"config.sh": config, "run.sh": b"#!/bin/sh\nexit 0"})):
            setup.request({"action": "setup", "text": COMMAND}, lambda _: None, runners.mutate)
        row, = self.rows()
        self.assertEqual((Path(row["path"]) / ".path").read_text().strip().split(":"),
                         ["/usr/bin", *map(str, dirs)])

    def test_job_umask(self):
        path, row = self.registered("touch artifact")
        unit = runners.UNITS / runners.unit(row["id"])
        self.assertNotIn("UMask=", unit.read_text())
        self.assertEqual(self.serve(row, umask=0o077).returncode, 0)
        self.assertEqual((path / "artifact").stat().st_mode & 0o777, 0o644)
        for private in (unit, runners.INDEX, runners.DATA / row["id"]):
            self.assertEqual(private.stat().st_mode & 0o077, 0)

    def test_lock_does_not_reach_jobs(self):
        _, row = self.registered("exec /usr/bin/python3 -c 'import fcntl, sys; "
                                 "fcntl.flock(open(sys.argv[1]), fcntl.LOCK_EX | fcntl.LOCK_NB)' "
                                 '"$RUNNER_LOCK"')
        result = self.serve(row, env={**os.environ, "RUNNER_LOCK": str(runners.DATA / row["id"])})
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_stop_timeout(self):
        _, row = self.registered()
        text = (runners.UNITS / runners.unit(row["id"])).read_text()
        self.assertIn("TimeoutStopSec=90\n", text)

    def test_expected_service_exits(self):
        _, row = self.registered()
        unit = runners.unit(row["id"])
        text = (runners.UNITS / unit).read_text()
        self.assertIn("SuccessExitStatus=78\n", text)
        self.assertIn("RestartPreventExitStatus=78\n", text)
        for reason, code, expected in (("timeout", "9", "Off"), ("exit-code", "78", "Off"),
                                       ("exit-code", "1", "Failed. The runner exited.")):
            status = {"ActiveState": "failed", "Result": reason, "ExecMainStatus": code}
            with patch.object(runners, "states", return_value={unit: status}):
                self.assertEqual(self.rows()[0]["state"], expected)

    def test_paste(self):
        block = """# Download
$ mkdir actions-runner && cd actions-runner
curl -o actions-runner-linux-x64-2.3.4.tar.gz -L https://github.com/actions/runner/releases/download/v2.3.4/actions-runner-linux-x64-2.3.4.tar.gz
tar xzf ./actions-runner-linux-x64-2.3.4.tar.gz
# Configure
""" + COMMAND + " --name 'my machine' --labels ci,home --work _work --runnergroup Test --ephemeral --no-default-labels\n./run.sh"
        review = setup.request({"action": "review", "text": block}, None, None)
        self.assertNotIn("FAKE_TOKEN", str(review))
        self.assertNotIn("replace", review["options"])
        self.assertEqual(review["options"]["name"], "my machine")
        self.assertEqual(setup.parse(COMMAND.replace("/first", ""))[1]["url"], "https://github.com/group")
        for text in [COMMAND + suffix for suffix in ["\nwhoami", " && pwd", ";true", " $(pwd)", " >x",
                     " --work ../bad", " --token OTHER", " --unknown", " --name `pwd`", "\n" * 33000]] + [
                     COMMAND.replace("https", "http"), COMMAND.replace("github.com", "github.com@elsewhere")]:
            with self.subTest(text=text[:80]), self.assertRaises(setup.SetupError):
                setup.parse(text)
        with self.assertRaisesRegex(setup.SetupError, "Enterprise"):
            setup.request({"action": "setup", "text": COMMAND.replace("github.com", "enterprise.example")}, None, None)

    def test_setup(self):
        events = []
        with releases(archive({"config.sh": CONFIG, "run.sh": b"#!/bin/sh\nexit 0"})):
            setup.request({"action": "setup", "text": COMMAND}, events.append, runners.mutate)
        row, = self.rows()
        self.assertTrue(row["on"] and row["boot"])
        self.assertNotIn("FAKE_TOKEN", str(events) + runners.read(runners.INDEX))
        self.assertEqual(Path(row["path"]).stat().st_mode & 0o077, 0)
        self.assertNotIn("FAKE_TOKEN", runners.read(runners.UNITS / runners.unit(row["id"])))

    def test_settings_closes_during_registration(self):
        def progress(event):
            if event["progress"].startswith("Starting"):
                raise BrokenPipeError()
        with releases(archive({"config.sh": CONFIG, "run.sh": b"#!/bin/sh\nexit 0"})):
            setup.request({"action": "setup", "text": COMMAND}, progress, runners.mutate)
        row, = self.rows()
        self.assertTrue(row["on"] and row["boot"] and row["known"])

    def test_cancel(self):
        def progress(event):
            if event["progress"].startswith("Registering"):
                signal.raise_signal(signal.SIGTERM)
        with releases(archive({"config.sh": CONFIG})), self.assertRaisesRegex(setup.SetupError, "cancelled"):
            setup.request({"action": "setup", "text": COMMAND}, progress, runners.mutate)
        self.assertEqual(list(runners.DATA.iterdir()), [])

    def test_setup_errors(self):
        for bad, files, message in [
            (True, {"config.sh": CONFIG}, "checksum"),
            (False, {"../escape": b"!"}, "unsafe"),
            (False, {"config.sh": b"#!/bin/sh\necho '401 FAKE_TOKEN'; exit 1"}, "expired"),
            (False, {"config.sh": b"#!/bin/sh\necho 'already exists'; exit 1"}, "name is taken"),
            (False, {"config.sh": b"#!/bin/sh\necho 'A runner exists with the same name box.'; exit 1"}, "name is taken"),
            (False, {"config.sh": b"#!/bin/sh\necho 'libicu'; exit 1"}, "libraries"),
        ]:
            with self.subTest(message=message), releases(archive(files), bad), self.assertRaisesRegex(setup.SetupError, message):
                setup.request({"action": "setup", "text": COMMAND}, lambda _: None, runners.mutate)
            self.assertFalse(runners.INDEX.exists())
            self.assertFalse((runners.DATA / "escape").exists())
        with patch.object(setup, "fetch", side_effect=ConnectionRefusedError), self.assertRaisesRegex(setup.SetupError, "reach"):
            setup.download(io.BytesIO(), None)

    def test_adopt_job_and_pid_reuse(self):
        path = self.folder("nested/first")
        listener = self.fake_process(path, "Listener")
        worker = self.fake_process(path, "Worker")
        (path / "_diag/Runner_1.log").write_text("[2026-12-16 10:30:15Z INFO Terminal] Running job: test")
        row, = self.rows()
        self.assertEqual((row["state"], row["job"]), ("Working", "test"))
        with self.assertRaises(runners.Problem):
            runners.mutate(dict(row, action="stop"))
        with self.assertRaises(runners.Problem):
            runners.pinned(path, str(listener.pid) + ":0", "Runner.Listener")
        self.assertIsNone(listener.poll())
        runners.mutate(dict(row, action="now"))
        listener.wait(timeout=3)
        worker.terminate()
        worker.wait(timeout=3)
        self.assertEqual(self.rows()[0]["state"], "Off")

    def test_stop_after(self):
        path = self.folder()
        listener = self.fake_process(path, "Listener")
        worker = self.fake_process(path, "Worker")
        row, = self.rows()
        def launch(argv, **kwargs):
            self.assertEqual(argv[0], "systemd-run")
            self.drain = subprocess.Popen(argv[argv.index(runners.PYTHON):])
            self.addCleanup(self.drain.wait)
            self.addCleanup(self.drain.terminate)
            self.manager.active.add(runners.watcher(row["id"]))
            return subprocess.CompletedProcess(argv, 0)
        with patch.object(subprocess, "run", launch):
            runners.mutate(dict(row, action="after"))
            self.assertTrue(self.rows()[0]["draining"])
            runners.mutate(dict(row, action="undo"))
            self.drain.terminate()
            self.drain.wait(timeout=3)
            self.assertFalse(self.rows()[0]["draining"])
            runners.mutate(dict(row, action="after"))
        time.sleep(0.15)
        self.assertIsNone(listener.poll())
        worker.terminate()
        worker.wait(timeout=3)
        listener.wait(timeout=3)
        self.assertEqual(self.drain.wait(timeout=3), 0)

    def test_add_and_forget(self):
        path = self.folder("somewhere/second")
        self.assertEqual(self.rows(), [])
        runners.mutate({"action": "add", "path": str(path)})
        row, = self.rows()
        self.assertFalse(row["boot"])
        runners.mutate(dict(row, action="forget"))
        self.assertEqual(self.rows(), [])
        self.assertTrue((path / ".runner").exists())

    def test_job_uses_local_time(self):
        path = self.folder()
        log = path / "_diag/Runner_1.log"
        try:
            with patch.dict(os.environ, TZ="Europe/Berlin"):
                time.tzset()
                for month, expected in (("07", "12:30:15"), ("12", "11:30:15")):
                    log.write_text(f"[2026-{month}-16 10:30:16Z INFO Terminal] WRITE LINE: "
                                   f"2026-{month}-16 10:30:15Z: Running job: test")
                    self.assertEqual(runners.log_info(path, None)["since"], expected)
        finally:
            time.tzset()

    def test_connection_needs_current_listening_marker(self):
        path = self.folder()
        log = path / "_diag/Runner_1.log"
        self.fake_process(path, "Listener")
        self.assertEqual(self.rows()[0]["state"], "Connecting to GitHub")
        log.write_text("Listening for Jobs")
        os.utime(log, (1, 1))
        self.assertEqual(self.rows()[0]["state"], "Connecting to GitHub")
        log.write_text("[2001-01-01 10:30:15Z INFO Terminal] Listening for Jobs")
        self.assertEqual(self.rows()[0]["state"], "Connecting to GitHub")
        log.write_text("Runner reconnected")
        self.assertEqual(self.rows()[0]["state"], "Connecting to GitHub")
        log.write_text("Listening for Jobs\n" + "x" * 65537)
        self.assertEqual(self.rows()[0]["state"], "Connection status unknown")
        log.write_text("x" * 65537 + "\nListening for Jobs")
        self.assertEqual(self.rows()[0]["state"], "Waiting for work")

    def test_offline(self):
        path = self.folder()
        self.fake_process(path, "Listener")
        log = path / "_diag/Runner_1.log"
        log.write_text("Runner connect error: timed out")
        self.assertIn("Offline", self.rows()[0]["state"])
        log.write_text("Listening for Jobs\nRunner connect error: timed out\nRunner reconnected")
        self.assertEqual(self.rows()[0]["state"], "Waiting for work")

    def test_same_name_and_system_owner(self):
        a = self.folder()
        self.folder("second")
        (a / ".service").write_text("actions.runner.group-first.desktop.service\n")
        self.manager.active.add("actions.runner.group-first.desktop.service")
        first, second = self.rows()
        self.assertEqual(first["name"], second["name"])
        self.assertNotEqual(first["id"], second["id"])
        self.assertTrue(first["system"] and first["on"])
        self.assertFalse(second["boot"])
        with self.assertRaises(runners.Problem):
            runners.mutate(dict(first, action="stop"))

    def test_service_lifecycle(self):
        path = self.folder()
        row, = self.rows()
        runners.mutate(dict(row, action="boot", enabled=True))
        unit = runners.unit(row["id"])
        service = runners.UNITS / unit
        text = runners.read(service)
        self.assertIn("StartLimitBurst=4", text)
        self.assertIn("Restart=always", text)
        self.manager.failed.add(unit)
        self.assertIn("Too many restarts", self.rows()[0]["state"])
        self.assertTrue(self.rows()[0]["boot"])
        self.fake_process(path, "Listener")
        proc = self.serve(row)
        self.assertEqual(proc.returncode, 78)
        path.rename(self.home / ".moved")
        row = next(r for r in self.rows() if r["id"] == row["id"])
        self.assertTrue(row["missing"])
        self.manager.failed.clear()
        self.manager.active.add(unit)
        runners.mutate(dict(row, action="stop"))
        self.assertNotIn(unit, self.manager.active)
        runners.mutate(dict(row, action="forget"))
        self.assertFalse(service.exists())
        self.assertFalse((runners.UNITS / runners.SLICE).exists())
        self.assertNotIn(unit, self.manager.enabled)
        self.assertTrue((self.home / ".moved/.runner").exists())

    def test_manual_start_before_listener(self):
        path = self.folder()
        (path / "run.sh").write_text("#!/bin/bash\nread -r line\n")
        with subprocess.Popen(["./run.sh"], cwd=path, stdin=subprocess.PIPE) as proc:
            try:
                self.assertTrue(runners.manual_start(path))
                runners.mutate(dict(self.rows()[0], action="start"))
                self.assertFalse(self.manager.active)
            finally:
                proc.terminate()

    def test_crash_loop(self):
        path = self.folder()
        (path / "run.sh").write_text("#!/bin/sh\necho crash >> attempts; exit 1\n")
        row, = self.rows()
        runners.mutate(dict(row, action="start"))
        unit = runners.unit(row["id"])
        limits = dict(line.split("=", 1) for line in runners.read(runners.UNITS / unit).splitlines() if "=" in line)
        self.assertEqual(limits["RestartSec"], "10")
        self.assertEqual(limits["StartLimitIntervalSec"], "5min")
        for _ in range(int(limits["StartLimitBurst"])):
            result = self.serve(row)
            self.assertEqual(result.returncode, 1)
        self.manager.failed.add(unit)
        self.assertEqual((path / "attempts").read_text().count("crash"), 4)
        self.assertIn("Too many restarts", self.rows()[0]["state"])

    def test_run_sh_self_update(self):
        path = self.folder()
        script = path / "run.sh"
        script.write_text("#!/bin/sh\necho update > phase; exec ./updated\n")
        (path / "updated").write_text("#!/bin/sh\necho restarted >> phase\n")
        for f in (script, path / "updated"):
            f.chmod(0o700)
        row, = self.rows()
        runners.mutate(dict(row, action="boot", enabled=True))
        self.serve(row, check=True)
        self.assertEqual((path / "phase").read_text(), "update\nrestarted\n")


if __name__ == "__main__":
    if Path("/proc/1/comm").read_text().strip() != "bwrap" or not os.getenv("DBUS_SESSION_BUS_ADDRESS"):
        sys.exit("Run in bwrap --unshare-pid --proc /proc with a private dbus-run-session.")
    unittest.main()
