# The test script of test.nix. It uses the desktop through the keyboard and the pointer,
# and asks the Core what came of it. The pictures are in the output of the test.
from typing import Any
import shlex

LIB = "/run/current-system/sw/lib/workspace"
LOG = "/home/alice/.local/state/workspace/session.log"
CORE = "org.workspacedesktop.Core"


def user(command):
    bus = "XDG_RUNTIME_DIR=/run/user/1000 DBUS_SESSION_BUS_ADDRESS=unix:path=/run/user/1000/bus"
    return f"su - alice -c {shlex.quote(f'export {bus} WAYLAND_DISPLAY=wayland-0; {command}')}"


def pause(seconds):
    machine.succeed(f"sleep {seconds}")


def core(path, name):
    return machine.succeed(
        user(f"busctl --user get-property {CORE} /org/workspacedesktop/{path} {CORE.replace('Core', path + '1')} {name}")
    )


def has_window(title, there=True, tries=60):
    for _ in range(tries):
        if (title in core("Windows", "Windows")) == there:
            pause(2)
            return True
        pause(0.5)
    return False


def fail(what):
    print(machine.execute(f"tail -n 80 {LOG}")[1])
    raise Exception(f"{what}: {core('Windows', 'Windows')}")


def wait_window(title, there=True):
    with machine.nested(f"waiting until '{title}' is {'open' if there else 'closed'}"):
        if not has_window(title, there):
            fail(f"'{title}' did not {'open' if there else 'close'}")


def pointer(*events):
    qemu: Any = machine.qmp_client
    qemu.send("input-send-event", {"events": list(events)})


def move(x, y):
    at = {"x": round(x * 32767 / 1280), "y": round(y * 32767 / 800)}
    pointer(*({"type": "abs", "data": {"axis": a, "value": v}} for a, v in at.items()))
    pause(0.5)


def press(button):
    for down in (True, False):
        pointer({"type": "btn", "data": {"down": down, "button": button}})
        pause(0.1)


def click(x, y):
    move(x, y)
    press("left")
    pause(1)


def allow(answers):
    # On a slow machine the question comes late, and a click before that hits the desktop.
    for tries in range(12):
        pause(5)
        machine.screenshot(f"07-portal-question-{tries}")
        click(785, 437)
        if machine.execute(f"grep -q file:// {answers}")[0] == 0:
            return
    fail(f"no answer from the portal: {machine.execute(f'cat {answers}')[1]}")


def launch(name, title):
    # Its first start takes a while on a slow machine, and keys before that are lost.
    for wait in (2, 6, 15):
        machine.send_key("meta_l-spc")
        pause(wait)
        machine.send_chars(name)
        pause(wait)
        machine.send_key("ret")
        if has_window(title, tries=30):
            return
        machine.send_key("esc")
        pause(2)
    fail(f"the launcher did not open '{title}'")


def logged_in():
    # systemctl -M opens a session of its own, which can disturb a login that is not done.
    machine.wait_until_succeeds("pgrep -u alice -x workspace-core")
    machine.wait_until_succeeds("systemctl --user -M alice@ is-active workspace-session.target")
    machine.wait_until_succeeds("systemctl --user -M alice@ is-active workspace-bar.service workspace-wallpaper.service")
    machine.wait_until_succeeds(f"grep -q 'loaded workspace-switcher' {LOG}")
    pause(5)


def no_failures():
    for manager in ("--system", "--user -M alice@"):
        failed = machine.succeed(f"systemctl {manager} --failed --no-legend --plain")
        assert failed.strip() == "", failed
    bad = r"panicked|cannot open shared|JS ERROR|Typelib|No such file|command not found|\bERROR\b"
    found = machine.execute(f"grep -E '{bad}' {LOG}")[1]
    assert found == "", found


start_all()

with subtest("the login screen starts the session"):
    logged_in()
    wait_window("Set up Workspace")
    machine.screenshot("01-first-login")
    no_failures()
    machine.send_key("esc")
    wait_window("Set up Workspace", there=False)
    machine.succeed("grep -q leaves.jpg /run/current-system/sw/share/workspace/wallpapers/workspace/wallpapers.json")
    pause(2)
    machine.screenshot("01-photo")

with subtest("a full memory does not end the desktop first"):
    uid = machine.succeed("id -u alice").strip()
    score = machine.succeed("cat /proc/$(pgrep -u alice -x workspace-core | head -n 1)/oom_score_adj")
    assert score.strip() == "-100", score
    # The protection only counts when every group above the compositor has it.
    group = "/sys/fs/cgroup"
    for part in ("user.slice", f"user-{uid}.slice", f"user@{uid}.service", "session.slice"):
        group += f"/{part}"
        kept = machine.succeed(f"cat {group}/memory.min").strip()
        assert kept == str(512 * 1024 * 1024), f"{group}: {kept}"
    # It keeps the code of its libraries too. Those can count for the login screen.
    kept = "grep VmLck /proc/$(pgrep -u alice -x workspace-core | head -n 1)/status"
    locked = int(machine.succeed(kept).split()[1])
    assert locked > 50000, f"{locked} kB"
    # The programs that it starts keep the usual limit.
    limit = "grep 'locked memory' /proc/$(pgrep -u alice -x workspace-core | head -n 1)/limits"
    assert machine.succeed(limit).split()[3:5] == ["8388608", str(1 << 30)]

with subtest("the launcher starts a terminal and an X11 app"):
    launch("foot", "foot")
    machine.succeed("pgrep -x foot")
    launch("xterm", "XTerm")
    machine.succeed("pgrep -x Xwayland")
    # An app must not inherit the low score of the compositor, or Linux closes the rest of
    # the desktop first. A tool that plays a sound can have it for a moment.
    low = (
        "grep -l '^-' $(pgrep -u alice | sed 's|.*|/proc/&/oom_score_adj|') 2>/dev/null"
        " | sed 's|oom_score_adj|comm|' | xargs cat 2>/dev/null"
        " | grep -vxE 'workspace-core|systemd|[(]sd-pam[)]'"
    )
    machine.wait_until_succeeds(
        f'names=$({low} || true); echo "$names" >&2; test -z "$names"', timeout=30
    )
    score = machine.succeed("cat /proc/$(pgrep -x foot | head -n 1)/oom_score_adj")
    assert score.strip() == "0", score
    machine.screenshot("02-terminal-and-x11")
    machine.send_key("meta_l")
    pause(3)
    machine.screenshot("03-overview")
    machine.send_key("esc")
    machine.succeed("pkill -x foot; pkill -f '[x]term'")
    wait_window("XTerm", there=False)

with subtest("the apps of Workspace open"):
    launch("hardware check", "Hardware check")
    machine.screenshot("04-hardware-check")
    result = machine.succeed(user(f"{LIB}/tools/workspace-check/run-check.sh --cli"))
    print(result)
    # The machine has no graphics card.
    problems = [line for line in result.splitlines() if line.startswith("Problem")]
    assert all("Graphics" in line for line in problems), problems
    machine.succeed("pkill -f '[w]orkspace-check/check.js'")
    launch("workspace monitor", "Monitor")
    machine.screenshot("05-monitor")
    machine.succeed("pkill -f '[w]orkspace-monitor/'")
    launch("workspace settings", "Settings")
    machine.screenshot("06-settings")

with subtest("only the shell controls the Core"):
    assert core("Overview", "State").split()[1] == "0"
    click(51, 24)
    pause(2)
    assert core("Overview", "State").split()[1] != "0", "the Core refused our own bar"
    machine.send_key("esc")
    pause(2)
    # The same gjs with a script of another folder that has the name of ours.
    machine.succeed("install -D -m 644 /etc/foreign.js /home/alice/workspace-bar/bar.js")
    answer = machine.succeed(user(f"{LIB}/nix/gjs -m ~/workspace-bar/bar.js"))
    assert "AccessDenied" in answer, answer

with subtest("an app takes a screenshot through the portal"):
    machine.succeed(user("portal-ask screenshot > /tmp/portal.txt 2>&1 &"))
    allow("/tmp/portal.txt")
    machine.succeed("file $(sed -n 's|.*file://||p' /tmp/portal.txt) | grep 'PNG image data, 1280 x 800'")

with subtest("an app that asks for a file gets our file picker"):
    machine.succeed(user("touch ~/holiday.txt; portal-ask file > /tmp/file.txt 2>&1 &"))
    machine.wait_until_succeeds("pgrep -x workspace-picke")
    pause(5)
    machine.screenshot("07-file-picker")
    # It starts in the recent files, and nothing is there yet.
    machine.send_key("ctrl-l")
    pause(1)
    machine.send_chars("/home/alice/holiday.txt")
    pause(2)
    machine.screenshot("07-file-path")
    machine.send_key("ret")
    machine.wait_until_succeeds("grep -qx file:///home/alice/holiday.txt /tmp/file.txt", timeout=60)

with subtest("an app that wants to share the screen gets our chooser"):
    machine.succeed(user("portal-ask screencast > /tmp/cast.txt 2>&1 &"))
    wait_window("Share your screen")
    machine.screenshot("07-share-screen")
    machine.send_key("esc")
    machine.wait_until_succeeds("grep 'refused with' /tmp/cast.txt")

with subtest("a widget runs in its sandbox"):
    machine.succeed("pkill -f '[w]orkspace-settings/'")
    widget = "workspace-widget"
    print(machine.succeed(user(f"{widget} new my-try && {widget} check my-try && {widget} add my-try")))
    pause(6)
    machine.screenshot("08-widget")
    machine.succeed(user(f"{widget} remove my-try"))
    # The code of a widget sees what its sandbox needs of the store, and not the system.
    machine.succeed(user(f"{widget} new my-look && install -m 644 /etc/look.js ~/.local/share/workspace/widgets/my-look/widget.js"))
    seen = machine.succeed(user(f"{widget} check my-look --json"))
    assert "gjs true, system 0" in seen, seen

with subtest("the programs that units in the home folder name are there"):
    machine.succeed(f"{LIB}/nix/python3 --version && {LIB}/nix/gjs --version")

with subtest("the lock screen knows the password"):
    session = machine.succeed("loginctl list-sessions --no-legend | awk '$4 == \"seat0\" {print $1}'").strip()
    machine.succeed(f"loginctl lock-session {session}")
    machine.wait_until_succeeds("pgrep -x workspace-lock")
    pause(3)
    machine.send_chars("wrong horse\n")
    machine.wait_until_succeeds("journalctl -b -t workspace-lock | grep 'authentication failure'")
    # PAM and the lock screen make a wrong password wait, and Enter does nothing until then.
    pause(5)
    machine.screenshot("09-wrong-password")
    machine.succeed("pgrep -x workspace-lock")
    machine.send_chars("correct horse\n")
    machine.wait_until_fails("pgrep -x workspace-lock")

with subtest("the DNS resolver can be switched on and off"):
    # pkexec, which Settings uses, leaves the programs this environment.
    control = f"env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin:/root/bin {LIB}/workspace-resolver-ctl"
    status = user(f"{control} status")
    assert '"installed":true,"enabled":false,"active":false' in machine.succeed(status)
    config = '{"servers":[{"address":"9.9.9.9"}]}'
    # Nothing to start with: the switch stays off.
    machine.fail(f"{control} enable")
    assert '"enabled":false,"active":false' in machine.succeed(status)
    machine.succeed("systemctl reset-failed workspace-resolver")
    machine.succeed(f"echo '{config}' | {control} set-config && {control} enable")
    assert '"enabled":true,"active":true' in machine.succeed(status)
    machine.succeed("systemctl restart multi-user.target && systemctl is-active workspace-resolver")
    machine.succeed(f"{control} disable")
    assert '"enabled":false,"active":false' in machine.succeed(status)

with subtest("Settings changes the accent, and a new login keeps it"):
    machine.succeed(user(f"{LIB}/workspace-settings/run-settings.sh appearance > /tmp/settings.txt 2>&1 &"))
    wait_window("Settings")
    pause(3)
    machine.screenshot("10-appearance")
    move(876, 600)
    for _ in range(8):
        press("wheel-down")
    pause(2)
    accent = "sed -n 's/.*\"accent\": *\"\\(#[0-9a-f]*\\)\".*/\\1/p' /home/alice/.config/workspace/config.json"
    # A new row on the page moves the purple dot a little. There is nothing else to press between these heights.
    for height in range(255, 300, 10):
        click(1044, height)
        pause(1)
        chosen = machine.succeed(accent).split()
        if chosen:
            break
    machine.screenshot("11-accent")
    assert chosen and chosen[0] != "#3a944a", chosen
    no_failures()

with subtest("a new version waits for the next login"):
    before = machine.succeed("pgrep -x workspace-core").strip()
    # The folder in the system has links to the files of the package.
    package = f"dirname $(readlink -f {LIB}/workspace-core)"
    old = machine.succeed(package).strip()
    machine.succeed("pkill -f '[w]orkspace-settings/'")
    machine.succeed("/run/current-system/specialisation/next/bin/switch-to-configuration test >&2")
    pause(3)
    assert machine.succeed("pgrep -x workspace-core").strip() == before, "the update ended the session"
    assert machine.succeed(package).strip() != old
    # Until then, what starts anew is the version that the Core knows.
    bar = machine.succeed("pgrep -f '[w]orkspace-bar/bar.js'").strip()
    machine.succeed(f"kill -9 {bar}")
    machine.wait_until_fails(f"kill -0 {bar}")
    machine.wait_until_succeeds(f"pgrep -f '{old}/[w]orkspace-bar/bar.js'")
    pause(8)
    click(51, 24)
    pause(2)
    assert core("Overview", "State").split()[1] != "0", "the Core refused a bar that started again"
    machine.send_key("esc")
    pause(2)
    launch("workspace settings", "Settings")
    machine.succeed(f"pgrep -f '{old}/[w]orkspace-settings/settings.js'")
    # The switch gave the system a new polkit. It has to know who asks for the password.
    machine.succeed(user("systemd-run --user --collect /run/wrappers/bin/pkexec /run/current-system/sw/bin/touch /root/asked"))
    pause(3)
    machine.screenshot("12-password")
    machine.fail("test -e /root/asked")
    machine.send_chars("correct horse\n")
    machine.wait_until_succeeds("test -e /root/asked", timeout=30)
    machine.send_key("meta_l-ctrl-alt-delete")
    machine.wait_until_fails(f"kill -0 {before}")
    # A portal of the old session would tell the new one nothing about fonts.
    machine.wait_until_fails("pgrep -u alice -f 'libexec/[x]dg-desktop-portal$'")
    machine.succeed(f"mv {LOG} {LOG}.before")
    machine.succeed("systemctl restart display-manager.service")
    logged_in()
    exe = machine.succeed("readlink /proc/$(pgrep -x workspace-core)/exe").strip()
    assert exe == machine.succeed(f"readlink -f {LIB}/workspace-core").strip(), exe
    machine.succeed(f"grep -q commit=next {LIB}/BUILD-INFO")
    assert machine.succeed(accent).split() == chosen
    assert "Set up Workspace" not in core("Windows", "Windows")
    machine.screenshot("13-next-login")
    no_failures()
