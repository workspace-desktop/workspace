"""One request per process. Only a deferred stop needs a long-lived helper."""

from datetime import datetime, timezone
import fcntl
import hashlib
import json
import os
from pathlib import Path
import re
import select
import signal
import stat
import subprocess
import sys
import tempfile
import time

HOME = Path(os.path.realpath(Path.home()))  # /proc shows the real path, such as /var/home.
DATA = Path(os.getenv("XDG_DATA_HOME", HOME / ".local/share")) / "workspace/github-runners"
UNITS = Path(os.getenv("XDG_CONFIG_HOME", HOME / ".config")) / "systemd/user"
INDEX = DATA / "folders.json"
SCRIPT = str(Path(__file__).resolve())
PYTHON = "/usr/bin/python3"
PREFIX = "workspace-runner-"
SLICE = "workspacerunners.slice"
MARK = "# Managed by Workspace GitHub runners\n"


class Problem(Exception):
    """Only these messages may reach the UI."""


def read(path, limit=65536, tail=False):
    fd = os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode):
            raise ValueError()
        if tail:
            stream.seek(max(0, info.st_size - limit))
        return stream.read(limit).decode("utf-8-sig", "replace")


def write(path, text):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False, mode="w") as stream:
        stream.write(text)
    os.replace(stream.name, path)


def folder_id(path):
    return hashlib.sha256(os.fsencode(path)).hexdigest()[:32]


def unit(key):
    return PREFIX + key + ".service"


def watcher(key):
    return PREFIX + "drain-" + key + ".service"


def system(*args, user=True, check=True):
    try:
        proc = subprocess.run(["systemctl", *(["--user"] if user else []), *args],
                              capture_output=True, timeout=15, text=True)
    except (OSError, subprocess.TimeoutExpired):
        raise Problem("Could not reach systemd. Check your user session.")
    if check and proc.returncode:
        raise Problem("Systemd could not change this runner. Check its log.")
    return proc.stdout


def states(names, user=True):
    if not names:
        return {}
    text = system("show", "-p", "Id,ActiveState,SubState,Result,ExecMainStatus,UnitFileState",
                  *names, user=user, check=False)
    result = {}
    for block in text.strip().split("\n\n"):
        props = dict(line.split("=", 1) for line in block.splitlines() if "=" in line)
        if "Id" in props:
            result[props["Id"]] = props
    return result


def metadata(path):
    try:
        if not (path / ".runner").is_file() or not (path / "config.sh").is_file() or path.is_symlink():
            return None
        record = json.loads(read(path / ".runner"))
        name, url = record["agentName"], record["gitHubUrl"]
        if not isinstance(name, str) or not re.fullmatch(r"https://[a-zA-Z0-9._:/-]{1,512}", url):
            return None
        name = "".join(c for c in name[:128] if c.isprintable())
        info = path.stat()
        if not name or not str(path).isprintable():
            return None
        return dict(path=str(path), name=name, repo=url.removeprefix("https://").removeprefix("github.com/"),
                    identity=str(info.st_ino), id=folder_id(path))
    except (OSError, ValueError, TypeError, KeyError, RecursionError):
        return None


def service(path):
    try:
        name = read(path / ".service", 512).strip()
        if re.fullmatch(r"actions\.runner\.[a-zA-Z0-9._@\\-]+\.service", name):
            return name
    except (OSError, ValueError):
        pass
    return None


# A runner update may replace bin with a symlink to bin.<version>. Check the
# executable inode and the directory that owns bin, even for an adopted process.
def process(pid, kind):
    proc = Path("/proc") / str(pid)
    try:
        if proc.stat().st_uid != os.getuid():
            return None
        start = read(proc / "stat").rsplit(")", 1)[1].split()[19]
        exe = proc / "exe"
        binary = Path(os.readlink(exe))
        path = binary.parent.parent
        if binary.name != kind or not exe.samefile(path / "bin" / kind):
            return None
        if kind == "Runner.Listener" and b"run" not in (proc / "cmdline").read_bytes().split(b"\0")[1:3]:
            return None
        return path, f"{pid}:{start}"
    except (OSError, ValueError, IndexError):
        return None


def processes():
    found = {}
    with os.scandir("/proc") as entries:
        for entry in entries:
            if not entry.name.isdigit():
                continue
            try:
                with open(entry.path + "/comm", "rb") as stream:
                    kind = stream.read(32).strip()
            except OSError:
                continue
            if kind not in (b"Runner.Listener", b"Runner.Worker"):
                continue
            kind = kind.decode()
            item = process(entry.name, kind)
            if item:
                path, ref = item
                found.setdefault(path, {})[kind.split(".")[1].lower()] = ref
    return found


def pinned(path, ref, kind):
    pid = int(ref.split(":")[0])
    try:
        fd = os.pidfd_open(pid)
    except OSError:
        raise Problem("The runner exited. Refresh and try again.")
    if process(pid, kind) != (path, ref):
        os.close(fd)
        raise Problem("The runner changed. Refresh and try again.")
    return fd


def wait_for_job(path, listener, worker, managed):
    # Register both before waiting. A restarted listener must never receive
    # a request intended for its predecessor.
    target = pinned(path, listener, "Runner.Listener")
    try:
        job = pinned(path, worker, "Runner.Worker")
    except Problem:
        # The job can finish while systemd starts this helper.
        if processes().get(path, {}).get("worker"):
            return
    else:
        poll = select.poll()
        poll.register(target, select.POLLIN)
        poll.register(job, select.POLLIN)
        if target in dict(poll.poll()):
            return
    if process(listener.split(":")[0], "Runner.Listener") == (path, listener):
        signal.pidfd_send_signal(target, signal.SIGINT)
        if managed:
            system("stop", "--no-block", unit(folder_id(path)))


def log_time(prefix, modified):
    # A Terminal line can have both a log timestamp and a job timestamp.
    stamps = re.findall(r"((?:\d{4}-\d{2}-\d{2}[ T])?\d{2}:\d{2}:\d{2}(?:\.\d+)?)Z", prefix)
    if not stamps:
        return None
    stamp = stamps[-1]
    if stamp[2] == ":":
        stamp = datetime.fromtimestamp(modified, timezone.utc).strftime("%Y-%m-%d ") + stamp
    try:
        return datetime.fromisoformat(stamp).replace(tzinfo=timezone.utc)
    except ValueError:
        return None


def log_info(path, listener):
    result = {}
    try:
        diag = path / "_diag"
        if diag.is_symlink():
            return result
        latest = max(diag.glob("Runner_*.log"))
        info = latest.stat()
        started = 0
        if listener:
            start = int(listener.split(":")[1]) / os.sysconf("SC_CLK_TCK")
            started = time.time() - time.clock_gettime(time.CLOCK_BOOTTIME) + start
            if info.st_mtime < started:
                return result
        result["truncated"] = info.st_size > 65536
        for line in read(latest, tail=True).splitlines():
            if "Running job: " in line:
                prefix, job = line.split("Running job: ", 1)
                result["job"] = "".join(c for c in job[:150] if c.isprintable())
                stamp = log_time(prefix, info.st_mtime)
                result["since"] = stamp.astimezone().strftime("%H:%M:%S") if stamp else ""
                result["offline"] = False
            elif "Listening for Jobs" in line:
                stamp = log_time(line, info.st_mtime)
                if stamp is None or stamp.timestamp() >= int(started):
                    result["listening"] = True
                    result["offline"] = False
            elif "Runner reconnected" in line:
                result["offline"] = False
            elif "Runner connect error" in line or "Failed to connect" in line:
                result["offline"] = True
    except (OSError, ValueError, OverflowError):
        pass
    return result


def inode(identity):
    # Older records included st_dev. On btrfs it can change at every mount.
    return re.sub(r"^[0-9]+:([0-9]+)$", r"\1", identity)


def registry():
    try:
        index = json.loads(read(INDEX, 2**20))
        for record in index["known"].values():
            record["identity"] = inode(record["identity"])
        return index
    except FileNotFoundError:
        return {"known": {}, "hidden": []}


def discover(index):
    running = processes()
    folders = set(running) | {Path(r["path"]) for r in index["known"].values()}
    with os.scandir(HOME) as dirs:
        for entry in dirs:
            if entry.is_dir(follow_symlinks=False):
                folders.add(Path(entry.path))
    rows = []
    units, systems = [], []
    for path in sorted(folders):
        key = folder_id(path)
        if key in index["hidden"]:
            continue
        saved = index["known"].get(key)
        row = metadata(path)
        if not row and not saved:
            continue
        missing = not row or bool(saved and saved != row)
        row = dict(saved if missing else row, missing=missing, system=service(path), **running.get(path, {}))
        if row["system"]:
            systems.append(row["system"])
        if (UNITS / unit(key)).is_file() or saved:
            units.append(unit(key))
        if row.get("listener"):
            units.append(watcher(key))
        rows.append(row)
    status = states(units) | states(systems, user=False)
    for row in rows:
        key = row["id"]
        info = status.get(row["system"] or unit(key), {})
        active = info.get("ActiveState", "")
        managed = active in ("active", "activating", "deactivating", "reloading")
        listener, worker = row.get("listener"), row.get("worker")
        on = bool(listener or worker or managed)
        log = log_info(Path(row["path"]), listener) if on else {}
        if row["missing"]:
            state = "The runner folder is missing or has changed."
        elif active == "deactivating":
            state = "Stopping"
        elif worker:
            state = "Working"
            row.update(job=log.get("job", ""), since=log.get("since", ""))
        elif listener:
            if log.get("offline"):
                state = "Offline. GitHub is unreachable."
            elif log.get("listening"):
                state = "Waiting for work"
            elif log.get("truncated"):
                state = "Connection status unknown"
            else:
                state = "Connecting to GitHub"
        elif managed:
            state = "Restarting" if info.get("SubState") == "auto-restart" else "Starting"
        elif active == "failed" and not row["system"] and (
            info.get("Result") == "timeout" or
            (info.get("Result") == "exit-code" and info.get("ExecMainStatus") == "78")
        ):
            # Our Type=exec unit has no startup handshake. A timeout is a
            # forced stop. Older units reported a refused duplicate as failed.
            state = "Off"
        elif active == "failed":
            state = ("Failed. Too many restarts." if info.get("Result") == "start-limit-hit"
                     else "Failed. The runner exited.")
        else:
            state = "Off"
        diag = Path(row["path"]) / "_diag"
        try:
            has_diag = not diag.is_symlink() and diag.is_dir()
        except OSError:
            has_diag = False  # A folder that can't be read still gets its row.
        row.update(on=on, state=state, managed=managed, known=key in index["known"],
                   diag=has_diag,
                   boot=info.get("UnitFileState") == "enabled",
                   draining=status.get(watcher(key), {}).get("ActiveState") in ("activating", "active"))
    return rows


def quote(text):
    return '"' + text.replace("\\", "\\\\").replace('"', '\\"').replace("%", "%%") + '"'


def install(row):
    name = unit(row["id"])
    content = MARK + f"""[Unit]
Description=Workspace GitHub runner
StartLimitIntervalSec=5min
StartLimitBurst=4
ConditionPathExists={row['path'].replace('%', '%%')}/.runner

[Service]
Type=exec
ExecStart=:{PYTHON} -I -B {quote(SCRIPT)} serve {row['id']}
Slice={SLICE}
Restart=always
RestartSec=10
RestartPreventExitStatus=78
KillSignal=SIGINT
TimeoutStopSec=90
SuccessExitStatus=78

[Install]
WantedBy=default.target
"""
    changed = False
    for filename, text in [(SLICE, MARK + "[Slice]\nCPUWeight=10\nIOWeight=10\n"), (name, content)]:
        path = UNITS / filename
        if path.exists():
            old = read(path)
            if not old.startswith(MARK):
                raise Problem("A different service already uses this name.")
            if old == text:
                continue
        write(path, text)
        changed = True
    if changed:
        system("daemon-reload")


def manual_start(path):
    # During startup and self-update run.sh can be alive without a listener.
    # This check only refuses a duplicate launch. Never signal a shell.
    with os.scandir("/proc") as entries:
        for entry in entries:
            if not entry.name.isdigit():
                continue
            proc = Path(entry.path)
            try:
                if proc.stat().st_uid != os.getuid() or read(proc / "comm", 32).strip() not in ("bash", "run.sh"):
                    continue
                args = read(proc / "cmdline", 8192).split("\0")
                script = Path(args[1])
                if script.name == "run.sh" and (proc / "cwd" / script).samefile(path / "run.sh"):
                    return True
            except (OSError, ValueError, IndexError):
                continue
    return False


def serve(key):
    row = registry()["known"].get(key)
    if not row:
        return 78
    path = Path(row["path"])
    lock = os.open(DATA / key, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        return 78
    if metadata(path) != row or service(path) or path in processes() or manual_start(path):
        print("The runner changed or is already running.", file=sys.stderr)
        return 78
    os.chdir(path)
    # run.sh skips the PATH restoration in GitHub's runsvc.sh.
    try:
        saved_path = read(path / ".path", 65537).rstrip("\r\n")
        if saved_path and len(saved_path) <= 65536 and saved_path.isprintable():
            os.environ["PATH"] = saved_path
    except (OSError, ValueError):
        pass
    os.umask(0o022)
    os.execv("./run.sh", ["./run.sh"])


def forget(row):
    name = unit(row["id"])
    path = UNITS / name
    if path.exists() and read(path).startswith(MARK):
        system("disable", name)
        path.unlink()
        if not any(UNITS.glob(PREFIX + "*.service")):
            slice_file = UNITS / SLICE
            if slice_file.exists() and read(slice_file).startswith(MARK):
                slice_file.unlink()
        system("daemon-reload")
        system("reset-failed", name, check=False)


def mutate(req):
    DATA.mkdir(parents=True, mode=0o700, exist_ok=True)
    with open(DATA / "lock", "a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        return change(req, registry())


def change(req, index):
    action = req["action"]
    if action == "add":
        path = Path(req["path"]).resolve(strict=True)
        record = metadata(path)
        if not record:
            raise Problem("Choose the folder with .runner and config.sh.")
        key = record["id"]
        if key in index["hidden"]:
            index["hidden"].remove(key)
        index["known"][key] = record
        write(INDEX, json.dumps(index))
        if req.get("setup"):
            install(record)
            system("enable", unit(key))
            system("start", "--no-block", unit(key))
        return {}
    key = req["id"]
    row = next((r for r in discover(index) if r["id"] == key), None)
    if not row or inode(req.get("identity", "")) != row["identity"]:
        raise Problem("The runner changed. Refresh and try again.")
    path, name = Path(row["path"]), unit(key)
    if row["system"] and action != "forget":
        raise Problem("The system manages this runner.")
    if action == "forget":
        if row["on"] and not row["system"]:
            raise Problem("Stop the runner first.")
        forget(row)
        index["known"].pop(key, None)
        index["hidden"].append(key)
        write(INDEX, json.dumps(index))
        return {}
    if row["missing"] and not (row["managed"] and action in ("stop", "now", "after", "undo")):
        raise Problem("Check the runner folder or forget this runner.")
    if action in ("start", "boot"):
        if action == "start" and (row["on"] or manual_start(path)):
            return {}
        if not (path / "run.sh").is_file() or not os.access(path / "run.sh", os.X_OK):
            if action != "boot" or req["enabled"]:
                raise Problem("The runner folder needs an executable run.sh.")
        record = metadata(path)
        if not record or record["identity"] != row["identity"] or record["repo"] != req.get("repo"):
            raise Problem("The runner folder changed. Refresh and try again.")
        index["known"][key] = record
        write(INDEX, json.dumps(index))
        install(row)
        if action == "boot":
            system("enable" if req["enabled"] else "disable", name)
        else:
            system("reset-failed", name, check=False)
            system("start", "--no-block", name)
    elif action == "undo":
        system("stop", watcher(key))
    elif action in ("stop", "now", "after") and row["on"]:
        if row.get("listener") != req.get("listener") or row.get("worker") != req.get("worker"):
            raise Problem("The runner changed. Check its current job and try again.")
        if row.get("worker") and action == "after" and not row.get("listener"):
            raise Problem("The listener exited. Wait for the worker to finish closing.")
        if row.get("worker") and action == "stop":
            raise Problem("The runner picked up a job. Choose when to stop it.")
        # A listener outside HOME may be the only way we found this folder.
        # Keep it in the list after the adopted process exits.
        if not row["known"] and path.parent != HOME:
            record = metadata(path)
            if not record or record["identity"] != row["identity"]:
                raise Problem("The runner folder changed. Refresh and try again.")
            index["known"][key] = record
            write(INDEX, json.dumps(index))
        if action == "after" and row.get("worker"):
            result = subprocess.run(["systemd-run", "--user", "--collect", "--quiet",
                                     "--unit=" + watcher(key), PYTHON, "-I", "-B", SCRIPT,
                                     "drain", str(path), row["listener"], row["worker"],
                                     str(int(row["managed"]))], timeout=10)
            if result.returncode:
                raise Problem("Could not schedule the stop. Check the current job.")
        elif row["managed"]:
            system("stop", "--no-block", name)
        elif row.get("listener"):
            fd = pinned(path, row["listener"], "Runner.Listener")
            try:
                signal.pidfd_send_signal(fd, signal.SIGINT)
            finally:
                os.close(fd)
        else:
            raise Problem("Wait for the worker to finish closing.")
    return {}


def notify_exits(address, rows):
    # Pass pidfds back with SCM_RIGHTS. The UI can wait in its normal main loop.
    import socket
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(1)
        sock.connect("\0" + address)
        for row in rows:
            for field in ("listener", "worker"):
                if not row.get(field):
                    continue
                try:
                    fd = pinned(Path(row["path"]), row[field], "Runner." + field.title())
                except Problem:
                    return False
                try:
                    socket.send_fds(sock, [b"x"], [fd])
                finally:
                    os.close(fd)
    return True


def send(data):
    print(json.dumps(data), flush=True)


def show_log(req):
    row = next((r for r in discover(registry()) if r["id"] == req["id"]), None)
    if not row:
        raise Problem("This runner is no longer available.")
    diag = Path(row["path"]) / "_diag"
    text = ""
    if not diag.is_symlink():
        try:
            text = read(max(diag.glob("Runner_*.log")), 32768, tail=True)
        except (ValueError, OSError):
            pass
    if row["known"] or row["system"]:
        args = ["journalctl", "--no-pager", "-n", "60", "-u", row["system"] or unit(row["id"])]
        if not row["system"]:
            args.append("--user")
        journal = subprocess.run(args, timeout=5, capture_output=True)
        text += "\n" + journal.stdout[-32768:].decode("utf-8", "replace")
    return {"text": text.strip() or "This runner has no log yet."}


def main():
    if len(sys.argv) > 1:
        if sys.argv[1] == "serve":
            return serve(sys.argv[2])
        if sys.argv[1] == "drain":
            wait_for_job(Path(sys.argv[2]), sys.argv[3], sys.argv[4], sys.argv[5] == "1")
            return
        return 1
    req = json.loads(sys.stdin.buffer.readline(256 * 1024))
    if req["action"] == "list":
        rows = discover(registry())
        retry = bool(req.get("notify") and any(r["on"] for r in rows)
                     and not notify_exits(req["notify"], rows))
        send({"rows": rows, "retry": retry})
    elif req["action"] == "log":
        send(show_log(req))
    elif req["action"] in ("review", "setup"):
        sys.path.insert(0, str(Path(SCRIPT).parent))
        import runner_setup
        try:
            send(runner_setup.request(req, send, mutate))
        except runner_setup.SetupError as error:
            send({"error": str(error)})
    else:
        send(mutate(req))


if __name__ == "__main__":
    os.umask(0o077)
    try:
        sys.exit(main())
    except Problem as error:
        send({"error": str(error)})
        sys.exit(1)
    except Exception:
        send({"error": "Could not read or update the runner. Check the folder and your user session."})
        sys.exit(1)
