#!/usr/bin/env python3
"""Run one test with two private buses, no D-Bus activation, and a temporary home.

Check inherited addresses with DBUS_SYSTEM_BUS_ADDRESS=tcp:host=127.0.0.1,port=1 python3 tests/private-buses.py true
"""

import os
from pathlib import Path
import re
import shutil
import socket
import stat
import subprocess
import sys
import tempfile
from urllib.parse import unquote_to_bytes


BUS_NAMES = ("SYSTEM", "SESSION")
GUID = rb"[0-9a-f]{32}"


def addresses():
    return [os.environ.get(f"DBUS_{name}_BUS_ADDRESS", "") for name in BUS_NAMES]


def write_config(root, name):
    config = root / f"{name}.conf"
    config.write_text(f"""<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type><listen>unix:path={root}/{name}.sock</listen><auth>EXTERNAL</auth>
  <policy context="default"><allow send_destination="*"/><allow receive_sender="*"/><allow own="*"/></policy>
</busconfig>
""")
    return config


def auth_guid(address):
    # Read the authentication greeting only. Closing before BEGIN precludes D-Bus messages.
    transport, _, options = address.partition(":")
    if transport != "unix":
        raise RuntimeError(f"Cannot verify a {transport} D-Bus address")
    fields = dict(option.split("=", 1) for option in options.split(","))
    peer = unquote_to_bytes(fields["path"]) if "path" in fields else b"\0" + unquote_to_bytes(fields["abstract"])
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(2)
        conn.connect(peer)
        conn.sendall(b"\0AUTH EXTERNAL " + str(os.getuid()).encode().hex().encode() + b"\r\n")
        with conn.makefile("rb") as stream:
            reply = stream.readline(128)
    match = re.fullmatch(rb"OK (" + GUID + rb")\r\n", reply)
    if not match:
        raise RuntimeError("Could not verify the D-Bus authentication GUID")
    return match[1].decode()


def run_test(root, inherited, command):
    private = addresses()
    advertised_guids = []
    for name, address in zip(BUS_NAMES, private, strict=True):
        path = root / f"{name.lower()}.sock"
        match = re.fullmatch(re.escape(f"unix:path={path}") + r"(?:,guid=([0-9a-f]{32}))?", address)
        if not match or not stat.S_ISSOCK(path.lstat().st_mode):
            raise RuntimeError(f"The {name.lower()} bus must use the socket created by this fixture")
        advertised_guids.append(match[1])
    # The fixture addresses are checked before any client connects, including these probes.
    guids = [auth_guid(address) for address in private]
    if any(expected and expected != actual for expected, actual in zip(advertised_guids, guids, strict=True)):
        raise RuntimeError("The test bus advertised a different authentication GUID")
    host_guids = set()
    for candidate in set(filter(None, ";".join(inherited).split(";"))):
        if not candidate.startswith("unix:"):
            continue
        try:
            host_guids.add(auth_guid(candidate))
        except (FileNotFoundError, ConnectionRefusedError, PermissionError, TimeoutError):
            pass  # The host bus may be absent or inaccessible in CI.
    if guids[0] == guids[1] or host_guids.intersection(guids):
        raise RuntimeError("The test needs two distinct buses, separate from the host buses")
    os.environ.update({f"WORKSPACE_TEST_{name}_GUID": guid for name, guid in zip(BUS_NAMES, guids, strict=True)})
    os.environ["WORKSPACE_TEST_ROOT"] = str(root)
    if command[:1] == ["--broadway"]:
        return run_broadway(root / "xdg_runtime_dir", command[1:])
    return subprocess.call(command)


def run_broadway(runtime, command):
    executable = shutil.which("gtk4-broadwayd")
    if not executable:
        print("SKIP: GTK interaction needs gtk4-broadwayd", file=sys.stderr)
        return 77
    with subprocess.Popen([executable, "--unixsocket", str(runtime / "http.sock"), ":1"],
                          stdout=subprocess.PIPE, text=True) as server:
        try:
            while line := server.stdout.readline():
                if "Listening on" in line:
                    return subprocess.call(command, env=dict(os.environ, GDK_BACKEND="broadway", BROADWAY_DISPLAY=":1"))
            raise RuntimeError("The test display did not start")
        finally:
            if server.poll() is None:
                server.terminate()


def main(argv):
    if argv[:1] == ["--inside"]:
        return run_test(Path(argv[1]), argv[2:4], argv[4:])
    if not argv:
        raise SystemExit("Usage: private-buses.py COMMAND [ARG ...]")
    inherited = addresses()
    inherited[0] += ";unix:path=/run/dbus/system_bus_socket"
    inherited[1] += f";unix:path=/run/user/{os.getuid()}/bus"
    with tempfile.TemporaryDirectory(prefix="workspace-settings-", dir="/tmp") as directory:
        root = Path(directory)
        env = os.environ.copy()
        for key in ("HOME", "TMPDIR", "XDG_RUNTIME_DIR", "XDG_CONFIG_HOME",
                    "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_CACHE_HOME"):
            path = root / key.lower()
            path.mkdir(mode=0o700)
            env[key] = str(path)
        for key in ("DISPLAY", "WORKSPACE_CONFIG", "WORKSPACE_THEME", "WORKSPACE_DISPLAYS", "WORKSPACE_WORKSPACES",
                    "GDK_BACKEND", "DBUS_SESSION_BUS_ADDRESS"):
            env.pop(key, None)
        env.update(GTK_A11Y="none", WAYLAND_DISPLAY="wayland-nonexistent", GIO_USE_VFS="local",
                   GSETTINGS_BACKEND="memory", GDK_DEBUG="no-portals")
        system = write_config(root, "system")
        session = write_config(root, "session")
        with subprocess.Popen(["dbus-daemon", f"--config-file={system}", "--nofork", "--print-address=1"],
                              stdout=subprocess.PIPE, text=True, env=env) as daemon:
            try:
                env["DBUS_SYSTEM_BUS_ADDRESS"] = daemon.stdout.readline().strip()
                return subprocess.call(["dbus-run-session", f"--config-file={session}", "--",
                                        sys.executable, "-B", __file__, "--inside", directory,
                                        *inherited, *argv], env=env)
            finally:
                if daemon.poll() is None:
                    daemon.terminate()


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
