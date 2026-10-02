#!/usr/bin/env bash
# workspace-systemd-session.sh against a fake systemctl, in a temporary HOME:
#   - the state directory ends up 0700 and session.log 0600, also when an older
#     install left them 0755/0644;
#   - DISPLAY=:12 is published only when workspace-x11.socket came up, and is
#     scrubbed otherwise.
# Nothing reaches the real user manager.
#
#   bash m0/session/tests/session-wrapper.test.sh
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
WRAPPER="$HERE/../workspace-systemd-session.sh"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# A PATH with only these tools, so whether xwayland-satellite is installed is ours
# to decide (the host may have one in /usr/bin).
mkdir -p "$T/bin"
for tool in bash env date stat mv mkdir chmod sed tr seq sleep id basename rm cat; do
    ln -s "$(command -v "$tool")" "$T/bin/$tool"
done
cat > "$T/bin/systemctl" <<'FAKE'
#!/usr/bin/env bash
echo "systemctl $*" >> "$CALLS"
case "$*" in
    "--user is-active --quiet workspace-x11.socket") [ "$X11_UP" = 1 ] && exit 0; exit 3 ;;
    "--user start workspace-x11.socket") [ "$X11_UP" = 1 ] && exit 0; exit 1 ;;
    "--user is-active"*) exit 3 ;;
    "--user show -p Result"*) echo success ;;
    "--user show -p ExecMainStatus"*) echo 0 ;;
esac
exit 0
FAKE
cat > "$T/bin/dbus-update-activation-environment" <<'FAKE'
#!/usr/bin/env bash
echo "dbus $* DISPLAY=${DISPLAY:-unset}" >> "$CALLS"
FAKE
printf '#!/bin/sh\nexit 0\n' > "$T/bin/xwayland-satellite"
printf '#!/bin/sh\nexit 1\n' > "$T/bin/localectl"
chmod +x "$T/bin/systemctl" "$T/bin/dbus-update-activation-environment" \
    "$T/bin/xwayland-satellite" "$T/bin/localectl"

run_wrapper() { # $1 = whether the socket comes up
    rm -f "$T/calls"
    env -i PATH="$T/bin" HOME="$T/home" CALLS="$T/calls" X11_UP="$1" \
        XDG_RUNTIME_DIR="$T/run" DISPLAY=:0 bash "$WRAPPER" >/dev/null 2>&1 \
        || fail "wrapper exited $? (X11_UP=$1)"
}

# --- permissions ----------------------------------------------------------------
state="$T/home/.local/state/workspace"
mkdir -p "$state" "$T/run"
chmod 0755 "$state"
: > "$state/session.log"; chmod 0644 "$state/session.log"
: > "$state/session.log.1"; chmod 0644 "$state/session.log.1"
run_wrapper 1
[ "$(stat -c %a "$state")" = 700 ] || fail "state dir is $(stat -c %a "$state"), want 700"
[ "$(stat -c %a "$state/session.log")" = 600 ] || fail "session.log is $(stat -c %a "$state/session.log")"
[ "$(stat -c %a "$state/session.log.1")" = 600 ] || fail "session.log.1 is $(stat -c %a "$state/session.log.1")"
grep -q 'workspace session start' "$state/session.log" || fail "no start marker in the log"

rm -rf "$T/home"
run_wrapper 1
[ "$(stat -c %a "$state")" = 700 ] || fail "new state dir is $(stat -c %a "$state")"
[ "$(stat -c %a "$state/session.log")" = 600 ] || fail "new session.log is $(stat -c %a "$state/session.log")"

# --- DISPLAY --------------------------------------------------------------------
run_wrapper 1
grep -q 'systemctl --user unset-environment DISPLAY THESHELL_XWS_BIN' "$T/calls" \
    || fail "a stale DISPLAY was not scrubbed first"
grep -q 'systemctl --user import-environment DISPLAY$' "$T/calls" || fail "DISPLAY not published"
grep -q 'dbus DISPLAY DISPLAY=:12' "$T/calls" || fail "DISPLAY not given to D-Bus activation"
# Published before the session target starts, so the compositor inherits it.
pub=$(grep -n 'import-environment DISPLAY$' "$T/calls" | head -1 | cut -d: -f1)
tgt=$(grep -n 'start workspace-session.target' "$T/calls" | head -1 | cut -d: -f1)
[ "$pub" -lt "$tgt" ] || fail "DISPLAY published after the session target started"
# The early bulk import must not carry DISPLAY.
grep 'import-environment' "$T/calls" | grep -v 'import-environment DISPLAY$' | grep -qw DISPLAY \
    && fail "DISPLAY went out with the early import"

run_wrapper 0
grep -q 'import-environment DISPLAY$' "$T/calls" && fail "DISPLAY published without the socket"
grep -q 'DISPLAY=:12' "$T/calls" && fail "DISPLAY=:12 reached D-Bus without the socket"

rm "$T/bin/xwayland-satellite"
run_wrapper 1
grep -q 'start workspace-x11.socket' "$T/calls" && fail "socket started without satellite"
grep -q 'import-environment DISPLAY$' "$T/calls" && fail "DISPLAY published without satellite"

echo "session-wrapper: all checks passed"
