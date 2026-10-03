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
trap '[ -n "${KEEP:-}" ] || rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# A PATH with only these tools, so whether xwayland-satellite is installed is ours
# to decide (the host may have one in /usr/bin).
mkdir -p "$T/bin"
for tool in bash env date stat mv mkdir chmod sed tr seq sleep id basename rm cat timeout grep; do
    ln -s "$(command -v "$tool")" "$T/bin/$tool"
done
cat > "$T/bin/systemctl" <<'FAKE'
#!/usr/bin/env bash
echo "systemctl $*" >> "$CALLS"
case "$*" in
    "--user is-active --quiet workspace-x11.socket") [ "${X11_ACTIVE:-$X11_UP}" = 1 ] && exit 0; exit 3 ;;
    "--user start workspace-x11.socket") [ "$X11_UP" = 1 ] && exit 0; exit 1 ;;
    "--user start workspace-session.target") [ "${TARGET_FAIL:-0}" = 1 ] && exit 1; exit 0 ;;
    "--user is-active"*) exit 3 ;;
    "--user show -p Result"*)
        # CRASHES=n: the compositor crashes n times before a clean exit.
        n=$(grep -c 'start --wait workspace-compositor.service' "$CALLS")
        if [ "$n" -le "${CRASHES:-0}" ]; then echo exit-code; else echo success; fi ;;
    "--user show -p ExecMainStatus"*) echo 0 ;;
esac
exit 0
FAKE
cat > "$T/bin/dbus-update-activation-environment" <<'FAKE'
#!/usr/bin/env bash
echo "dbus $* DISPLAY=${DISPLAY:-unset}" >> "$CALLS"
# DBUS_FAIL=1: every D-Bus update fails (a timeout ends the same way).
[ "${DBUS_FAIL:-0}" = 1 ] && exit 1
exit 0
FAKE
printf '#!/bin/sh\nexit 0\n' > "$T/bin/xwayland-satellite"
printf '#!/bin/sh\nexit 1\n' > "$T/bin/localectl"
chmod +x "$T/bin/systemctl" "$T/bin/dbus-update-activation-environment" \
    "$T/bin/xwayland-satellite" "$T/bin/localectl"

run_wrapper() { # $1 = whether the socket comes up, $2 = 1 if the target start fails
    rm -f "$T/calls"
    local rc=0
    env -i PATH="$T/bin" HOME="$T/home" CALLS="$T/calls" X11_UP="$1" TARGET_FAIL="${2:-0}" \
        ${X11_ACTIVE:+X11_ACTIVE="$X11_ACTIVE"} CRASHES="${CRASHES:-0}" DBUS_FAIL="${DBUS_FAIL:-0}" \
        XDG_RUNTIME_DIR="$T/run" DISPLAY=:0 bash "$WRAPPER" >/dev/null 2>"$T/err" || rc=$?
    if [ "${2:-0}" = 1 ]; then
        [ "$rc" = 1 ] || fail "a failed target start exited $rc, want 1"
    else
        [ "$rc" = 0 ] || fail "wrapper exited $rc (X11_UP=$1)"
    fi
}
# Line number of the first call matching $1 (empty when none).
first() { grep -n -- "$1" "$T/calls" | head -1 | cut -d: -f1; }
last() { grep -n -- "$1" "$T/calls" | tail -1 | cut -d: -f1; }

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

# A symlinked log is replaced, not followed: nothing reaches the target, which keeps
# its mode, and the new log is a private regular file.
rm -f "$state/session.log"; : > "$T/elsewhere"; chmod 0644 "$T/elsewhere"
ln -s "$T/elsewhere" "$state/session.log"
run_wrapper 1
[ ! -s "$T/elsewhere" ] || fail "the wrapper wrote through a symlinked session.log"
[ "$(stat -c %a "$T/elsewhere")" = 644 ] || fail "the wrapper changed a symlink target's mode"
[ -f "$state/session.log" ] && [ ! -L "$state/session.log" ] || fail "a symlinked session.log was not replaced"
[ "$(stat -c %a "$state/session.log")" = 600 ] || fail "the replaced session.log is $(stat -c %a "$state/session.log")"

# A hard-linked log is unlinked, not appended to: the other name keeps its bytes and mode.
rm -f "$state/session.log"; printf 'keep\n' > "$T/linked"; chmod 0644 "$T/linked"
ln "$T/linked" "$state/session.log"
run_wrapper 1
[ "$(cat "$T/linked")" = keep ] || fail "the wrapper appended to a hard-linked session.log"
[ "$(stat -c %a "$T/linked")" = 644 ] || fail "the wrapper chmodded a hard-linked session.log"
[ "$(stat -c %h "$state/session.log")" = 1 ] || fail "a hard-linked session.log was not replaced"

# A FIFO at the log path must not block the login.
rm -f "$state/session.log"; mkfifo "$state/session.log"
rc=0; timeout 30 env -i PATH="$T/bin" HOME="$T/home" CALLS="$T/calls" X11_UP=1 TARGET_FAIL=0 CRASHES=0 \
    XDG_RUNTIME_DIR="$T/run" bash "$WRAPPER" >/dev/null 2>&1 || rc=$?
[ "$rc" = 0 ] || fail "a FIFO session.log blocked or failed the login (exit $rc)"
[ -f "$state/session.log" ] || fail "a FIFO session.log was not replaced"

# --- DISPLAY --------------------------------------------------------------------
run_wrapper 1
scrub=$(first 'unset-environment DISPLAY$'); imp=$(first 'import-environment')
[ -n "$scrub" ] && [ "$scrub" -lt "$imp" ] || fail "a stale DISPLAY was not scrubbed first"
grep -q 'systemctl --user import-environment DISPLAY$' "$T/calls" || fail "DISPLAY not published"
grep -q 'dbus DISPLAY DISPLAY=:12' "$T/calls" || fail "DISPLAY not given to D-Bus activation"
# Published before the session target starts, so the compositor inherits it.
pub=$(grep -n 'import-environment DISPLAY$' "$T/calls" | head -1 | cut -d: -f1)
tgt=$(grep -n 'start workspace-session.target' "$T/calls" | head -1 | cut -d: -f1)
[ "$pub" -lt "$tgt" ] || fail "DISPLAY published after the session target started"
# The early bulk import must not carry DISPLAY.
grep 'import-environment' "$T/calls" | grep -v 'import-environment DISPLAY$' | grep -qw DISPLAY \
    && fail "DISPLAY went out with the early import"

# A stale DISPLAY=:12 from an earlier session is cleared from D-Bus activation
# before the reservation is attempted.
clear=$(first 'dbus DISPLAY= '); res=$(first 'start workspace-x11.socket')
[ -n "$clear" ] && [ "$clear" -lt "$res" ] || fail "D-Bus DISPLAY not cleared before reserving :12"
# The 20 s bulk update clears it as well, so one successful D-Bus call is enough,
# and the empty value --systemd sets in the user manager is unset right after.
bulk=$(first '^dbus --systemd ')
[ -n "$bulk" ] && sed -n "${bulk}p" "$T/calls" | grep -q ' DISPLAY= ' || fail "the bulk D-Bus update does not clear DISPLAY"
sed -n "$((bulk + 1))p" "$T/calls" | grep -qx 'systemctl --user unset-environment DISPLAY' \
    || fail "DISPLAY= from the bulk update was left in the user manager"

run_wrapper 0
grep -q 'import-environment DISPLAY$' "$T/calls" && fail "DISPLAY published without the socket"
grep -q 'DISPLAY=:12' "$T/calls" && fail "DISPLAY=:12 reached D-Bus without the socket"
# And cleared again after the failed reservation, before the target starts.
res=$(first 'start workspace-x11.socket'); tgt=$(first 'start workspace-session.target')
sed -n "${res},${tgt}p" "$T/calls" | grep -q '^dbus DISPLAY= ' \
    || fail "D-Bus DISPLAY not cleared after a failed reservation"

# A D-Bus update that always fails does not block the login. With :12 reserved a
# stale DISPLAY=:12 in D-Bus points at our own socket, so nothing is logged.
DBUS_FAIL=1 run_wrapper 1
grep -q 'start workspace-session.target' "$T/calls" || fail "a dead session bus blocked the login"
grep -q 'display :12 is not ours' "$T/err" && fail "warned about :12 while it was reserved"
# Without :12 the clear is retried and the failure logged, and the login goes on.
DBUS_FAIL=1 run_wrapper 0
grep -q 'start workspace-session.target' "$T/calls" || fail "a dead session bus blocked the login"
res=$(first 'start workspace-x11.socket'); tgt=$(first 'start workspace-session.target')
sed -n "${res},${tgt}p" "$T/calls" | grep -q '^dbus DISPLAY= ' \
    || fail "D-Bus DISPLAY clear not retried after a failed reservation"
grep -q 'display :12 is not ours and DISPLAY could not be cleared' "$T/err" \
    || fail "a stale D-Bus DISPLAY without :12 was not logged"
# A working bus logs nothing about it.
run_wrapper 0
grep -q 'reach another user' "$T/err" && fail "warned about D-Bus DISPLAY on a working bus"

# At logout DISPLAY leaves D-Bus activation before :12 is released.
run_wrapper 1
tgt=$(first 'start workspace-session.target'); stop=$(last 'stop workspace-session.target')
clear=$(grep -n '^dbus DISPLAY= ' "$T/calls" | cut -d: -f1 | awk -v t="$tgt" '$1 > t' | head -1)
[ -n "$clear" ] && [ "$clear" -lt "$stop" ] || fail "DISPLAY not cleared from D-Bus before :12 was released"
grep -q 'reach another user' "$T/err" && fail "warned at a normal logout"
# A clear that fails through logout is retried after the release and logged.
DBUS_FAIL=1 run_wrapper 1
grep -q 'before releasing display :12' "$T/err" || fail "a failed D-Bus clear at logout was not logged"

# A failed target start releases :12 and unpublishes DISPLAY everywhere.
run_wrapper 1 1
tgt=$(first 'start workspace-session.target')
stop=$(last 'stop workspace-x11.socket'); unset_=$(last 'unset-environment DISPLAY$'); clear=$(last 'dbus DISPLAY= ')
[ -n "$stop" ] && [ "$stop" -gt "$tgt" ] || fail "the X11 socket was left bound after a failed login"
[ -n "$unset_" ] && [ "$unset_" -gt "$tgt" ] || fail "DISPLAY left in the user manager after a failed login"
[ -n "$clear" ] && [ "$clear" -gt "$tgt" ] || fail "DISPLAY left in D-Bus activation after a failed login"

# A normal logout (the compositor exits cleanly) releases it too.
run_wrapper 1
tgt=$(first 'start workspace-session.target'); stop=$(last 'stop workspace-x11.socket')
[ -n "$stop" ] && [ "$stop" -gt "$tgt" ] || fail "the X11 socket was left bound after logout"

rm "$T/bin/xwayland-satellite"
run_wrapper 1
grep -q 'start workspace-x11.socket' "$T/calls" && fail "socket started without satellite"
grep -q 'import-environment DISPLAY$' "$T/calls" && fail "DISPLAY published without satellite"

# A socket start that returns 0 but leaves the unit inactive publishes nothing.
X11_ACTIVE=0 run_wrapper 1
grep -q 'import-environment DISPLAY$' "$T/calls" && fail "DISPLAY published for an inactive socket"

# A compositor crash relaunches without releasing :12: the socket outlives the
# compositor, so apps that already have DISPLAY=:12 keep a display that is ours.
CRASHES=1 run_wrapper 1
[ "$(grep -c 'start --wait workspace-compositor.service' "$T/calls")" = 2 ] || fail "no relaunch after a crash"
second=$(last 'start --wait workspace-compositor.service')
tgt=$(first 'start workspace-session.target')
sed -n "${tgt},${second}p" "$T/calls" | grep -q 'stop workspace-x11.socket\|unset-environment DISPLAY' \
    && fail "a compositor crash released :12 or unpublished DISPLAY"
sed -n "1,${second}p" "$T/calls" | grep -q 'reset-failed .*workspace-x11.socket' \
    || fail "the relaunch does not reset a failed X11 socket"

echo "session-wrapper: all checks passed"
