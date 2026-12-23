"""Parse GitHub's Linux instructions. Only the verified release supplies code."""

import hashlib
import json
import os
from pathlib import Path
import platform
import re
import shlex
import signal
import socket
import subprocess
import tarfile
import tempfile
import urllib.error
import urllib.request
from urllib.parse import urlsplit


class SetupError(Exception):
    pass


VALUES = {"url", "token", "name", "labels", "runnergroup", "work"}
FLAGS = {"ephemeral", "replace", "no-default-labels"}
BAD = "Paste the Linux config.sh command from GitHub. Include the URL and token."
RELEASES = "https://api.github.com/repos/actions/runner/releases/latest"
BASE = "https://github.com/actions/runner/releases/download/"
ARCH = {"x86_64": "x64", "aarch64": "arm64", "armv7l": "arm"}


def parse(text):
    if not 0 < len(text) <= 32768 or "\0" in text:
        raise SetupError(BAD)
    command = None
    for line in text.splitlines():
        line = line.strip().removeprefix("$ ")
        if not line or line.startswith("#"):
            continue
        if line.startswith("./config.sh ") and command is None:
            command = line
        elif not re.fullmatch(
            r"runs-on: self-hosted|mkdir actions-runner && cd actions-runner|\./run\.sh|"
            r"curl -o actions-runner-linux-[\w.-]+\.tar\.gz -L https://github\.com/actions/runner/releases/download/[\w./-]+|"
            r"echo ['\"][a-fA-F0-9]{64} +actions-runner-linux-[\w.-]+\.tar\.gz['\"] \| shasum -a 256 -c|"
            r"tar xzf? \./actions-runner-linux-[\w.-]+\.tar\.gz", line):
            raise SetupError(BAD)
    if not command or re.search(r"[;&|`$<>\\]", command):
        raise SetupError(BAD)
    try:
        args = shlex.split(command)[1:]
    except ValueError:
        raise SetupError(BAD)
    opts = {}
    while args:
        flag = args.pop(0)
        key = flag[2:]
        if not flag.startswith("--") or key in opts:
            raise SetupError(BAD)
        if key in FLAGS:
            opts[key] = True
        elif key in VALUES and args and not args[0].startswith("-"):
            opts[key] = args.pop(0)
        else:
            raise SetupError(BAD)
    if not re.fullmatch(r"[a-zA-Z0-9_.-]{1,512}", opts.get("token", "")):
        raise SetupError(BAD)
    match = re.fullmatch(r"https://([a-zA-Z0-9-]+(?:\.[a-zA-Z0-9-]+)+)"
                         r"/([a-zA-Z0-9][a-zA-Z0-9-]{0,99})(?:/([\w.-]{1,100}))?/?",
                         opts.get("url", ""), re.ASCII)
    if not match or match[3] in (".", "..") or len(match[1]) > 253:
        raise SetupError("Use an HTTPS address for a GitHub organization or repository.")
    host = match[1].lower()
    opts["name"] = opts.get("name", socket.gethostname())
    for key in ("labels", "name", "runnergroup", "work"):
        if key in opts and not re.fullmatch(r"[\w.][\w. ,+-]{0,199}", opts[key]):
            raise SetupError("Check the name, labels, runner group and work folder.")
    if opts.get("work") in (".", ".."):
        raise SetupError("Choose a work folder inside the runner folder.")
    return host, opts


class ReleaseRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        dest = urlsplit(newurl)
        if dest.scheme != "https" or dest.netloc not in (
                "release-assets.githubusercontent.com", "objects.githubusercontent.com"):
            raise SetupError("GitHub redirected the download to an unexpected host.")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def fetch(url):
    return urllib.request.build_opener(ReleaseRedirect).open(url, timeout=30)


def download(stream, progress):
    arch = ARCH.get(platform.machine())
    if not arch:
        raise SetupError("GitHub has no Linux runner for this processor.")
    try:
        with fetch(RELEASES) as response:
            release = json.loads(response.read(2**20))
        version = release["tag_name"].removeprefix("v")
        if not re.fullmatch(r"\d+\.\d+\.\d+", version):
            raise SetupError("GitHub returned an unexpected runner version.")
        name = f"actions-runner-linux-{arch}-{version}.tar.gz"
        asset = next(a for a in release["assets"] if a["name"] == name)
        expected = asset.get("digest") or ""
        if not re.fullmatch("sha256:[0-9a-f]{64}", expected):
            raise SetupError("GitHub did not publish a SHA-256 checksum for this runner.")
        sha = hashlib.sha256()
        with fetch(BASE + "v" + version + "/" + name) as response:
            while chunk := response.read(1024 * 1024):
                if stream.tell() + len(chunk) > 512 * 1024**2:
                    raise SetupError("The download is larger than expected.")
                stream.write(chunk)
                sha.update(chunk)
                progress(f"Downloading the runner… {stream.tell() // 1024**2} MB")
        if "sha256:" + sha.hexdigest() != expected:
            raise SetupError("The SHA-256 checksum does not match. Workspace discarded the download.")
    except (StopIteration, KeyError, TypeError, ValueError):
        raise SetupError("GitHub did not return a Linux runner release.")
    except (urllib.error.URLError, TimeoutError, ConnectionError):
        raise SetupError("Could not reach GitHub. Check your connection and try again.")


def unpack(stream, folder):
    stream.seek(0)
    if not hasattr(tarfile, "data_filter"):
        raise SetupError("Update Python to unpack the runner safely.")
    total = 0

    def safe(member, destination):
        nonlocal total
        total += member.size
        if (total > 2 * 1024**3 or member.name.startswith("/") or ".." in Path(member.name).parts
                or not (member.isfile() or member.isdir() or member.issym())):
            raise SetupError("The runner archive contains an unsafe file.")
        return tarfile.data_filter(member, destination)

    try:
        with tarfile.open(fileobj=stream, mode="r:gz") as archive:
            archive.extractall(folder, filter=safe)
    except tarfile.TarError:
        raise SetupError("Could not unpack the runner safely.")
    if (folder / "config.sh").is_symlink() or not (folder / "config.sh").is_file():
        raise SetupError("The runner archive has no setup script.")


def configure(folder, options):
    args = ["./config.sh", "--unattended"]
    env = {k: v for k, v in os.environ.items() if not k.startswith("ACTIONS_RUNNER_INPUT_")}
    # config.sh saves PATH in .path. Avoid executing shell startup scripts.
    paths = env.get("PATH", os.defpath).split(os.pathsep)
    for suffix in (".cargo/bin", ".local/bin", ".bun/bin"):
        directory = Path.home() / suffix
        if directory.is_dir() and str(directory) not in paths:
            paths.append(str(directory))
    env["PATH"] = os.pathsep.join(paths)
    env["ACTIONS_RUNNER_INPUT_TOKEN"] = options["token"]
    for key, value in options.items():
        if key != "token":
            args.append("--" + key)
            if value is not True:
                args.append(value)
    try:
        proc = subprocess.Popen(args, cwd=folder, env=env, stdin=subprocess.DEVNULL,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)
        try:
            output = proc.communicate(timeout=120)[0].lower()
        except BaseException:
            if proc.poll() is None:
                os.killpg(proc.pid, signal.SIGKILL)
                proc.wait()
            raise
    except (OSError, subprocess.TimeoutExpired):
        raise SetupError("Setup could not finish. Check the runner files and your connection.")
    if proc.returncode:
        if any(s in output for s in (b"already exists", b"already been added", b"exists with the same name")):
            raise SetupError("That name is taken. Choose another runner name and try again.")
        if any(s in output for s in (b"libicu", b"dependencies", b"shared libraries", b"not found: lib")):
            raise SetupError("System libraries are missing. Check GitHub's Linux runner requirements.")
        if any(s in output for s in (b"timed out", b"resolve", b"network", b"connection refused")):
            raise SetupError("Could not reach GitHub. Check your connection.")
        if any(s in output for s in (b"401", b"403", b"404", b"token", b"unauthorized")):
            raise SetupError("The token may have expired. Copy a new setup command from GitHub.")
        raise SetupError("GitHub could not register the runner. Check the URL and runner group.")


def request(req, send, mutate):
    host, opts = parse(req["text"])
    if "name" in req:
        if not re.fullmatch(r"[\w.][\w. +-]{0,99}", req["name"]):
            raise SetupError("Choose a runner name with at most 100 letters, numbers or spaces.")
        opts["name"] = req["name"]
    if req["action"] == "review":
        opts.pop("token")
        return {"host": host, "options": opts}
    if host != "github.com" and req.get("approvedHost") != host:
        raise SetupError("Check the GitHub Enterprise host before continuing.")

    def cancel(*_):
        raise SetupError("Setup cancelled.")

    def progress(text):
        send({"progress": text})

    signal.signal(signal.SIGTERM, cancel)
    root = Path(os.getenv("XDG_DATA_HOME", Path.home() / ".local/share")) / "workspace/github-runners"
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.TemporaryFile(dir=root) as stream:
        progress("Checking the latest GitHub release…")
        download(stream, progress)
        progress("Unpacking the verified download…")
        folder = Path(tempfile.mkdtemp(dir=root, prefix="runner-"))
        try:
            unpack(stream, folder)
            progress("Registering the runner…")
            configure(folder, opts)
            signal.signal(signal.SIGTERM, signal.SIG_IGN)
        except BaseException:
            if (folder / ".runner").is_file():
                mutate({"action": "add", "path": str(folder)})
            else:
                import shutil
                shutil.rmtree(folder)
            raise
    try:
        progress("Starting the runner…")
    except OSError:
        # Settings may have closed while GitHub registered this runner.
        pass
    return mutate({"action": "add", "path": str(folder), "setup": True})
