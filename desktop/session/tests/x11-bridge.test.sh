#!/usr/bin/env bash
# x11-bridge.sh against fake satellite/systemctl binaries. Nothing here binds a
# socket or talks to the real user manager.
#
#   bash desktop/session/tests/x11-bridge.test.sh
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
BRIDGE="$HERE/../lib/x11-bridge.sh"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# A PATH with only what the script needs, so "Xwayland is installed" is ours to decide.
mkdir -p "$T/bin"
for tool in bash env stat timeout cat; do
    ln -s "$(command -v "$tool")" "$T/bin/$tool"
done
export CALLS="$T/calls"
cat > "$T/bin/systemctl" <<'FAKE'
#!/usr/bin/env bash
echo "systemctl $*" >> "$CALLS"
FAKE
cat > "$T/bin/dbus-update-activation-environment" <<'FAKE'
#!/usr/bin/env bash
echo "dbus $*" >> "$CALLS"
FAKE
# A satellite with -listenfd: answers the probe, otherwise records how it was run.
cat > "$T/new-satellite" <<'FAKE'
#!/usr/bin/env bash
[ "$*" = ":12 --test-listenfd-support" ] && exit 0
echo "cursor $XCURSOR_THEME $XCURSOR_SIZE" >> "$CALLS"
echo "satellite $* LISTEN_FDS=${LISTEN_FDS:-unset} LISTEN_PID=${LISTEN_PID:-unset}" >> "$CALLS"
FAKE
# Satellite 0.6 and older: a second argument is a panic.
cat > "$T/old-satellite" <<'FAKE'
#!/usr/bin/env bash
[ "$#" -gt 1 ] && exit 101
echo "old satellite started as $*" >> "$CALLS"
FAKE
chmod +x "$T/bin/systemctl" "$T/bin/dbus-update-activation-environment" "$T/new-satellite" "$T/old-satellite"
run() { env -i PATH="$T/bin" CALLS="$CALLS" HOME="$T" "$@"; }

# --- run ------------------------------------------------------------------------
: > "$CALLS"
rc=0; run WORKSPACE_XWS_BIN="$T/new-satellite" bash "$BRIDGE" run 2>/dev/null || rc=$?
[ "$rc" = 1 ] || fail "run without sockets exited $rc, want 1"
[ ! -s "$CALLS" ] || fail "run without sockets started satellite: $(cat "$CALLS")"

: > "$CALLS"
rc=0; run WORKSPACE_XWS_BIN="$T/new-satellite" bash -c 'export LISTEN_PID=$((1 + $$)) LISTEN_FDS=2; exec bash "$0" run' "$BRIDGE" 2>/dev/null || rc=$?
[ "$rc" = 1 ] || fail "run with another process's sockets exited $rc, want 1"

: > "$CALLS"
run XCURSOR_THEME=Adwaita XCURSOR_SIZE=32 WORKSPACE_XWS_BIN="$T/new-satellite" bash -c 'export LISTEN_PID=$$ LISTEN_FDS=2; exec bash "$0" run' "$BRIDGE" \
    || fail "run with sockets failed"
grep -qx 'cursor Adwaita 32' "$CALLS" || fail "the bridge dropped the session cursor settings"
grep -qx 'satellite :12 -listenfd 3 -listenfd 4 LISTEN_FDS=unset LISTEN_PID=unset' "$CALLS" \
    || fail "satellite run as: $(cat "$CALLS")"

rc=0; run WORKSPACE_XWS_BIN="$T/missing" bash "$BRIDGE" run 2>/dev/null || rc=$?
[ "$rc" = 127 ] || fail "run without satellite exited $rc, want 127"

# --- check ----------------------------------------------------------------------
if [ -d /tmp/.X11-unix ] && [ -k /tmp/.X11-unix ] && [ "$(stat -c %u /tmp/.X11-unix)" = 0 ]; then
    : > "$CALLS"
    rc=0; run WORKSPACE_XWS_BIN="$T/new-satellite" bash "$BRIDGE" check 2>/dev/null || rc=$?
    [ "$rc" = 1 ] || fail "check without Xwayland exited $rc, want 1"
    # systemd skips ExecStopPost after a failed ExecStartPre, and an older wrapper
    # has already published DISPLAY=:12, so a refusal unpublishes it itself.
    grep -qx 'systemctl --user unset-environment DISPLAY' "$CALLS" || fail "a refused check left DISPLAY set"
    grep -qx 'dbus DISPLAY=' "$CALLS" || fail "a refused check left D-Bus DISPLAY set"
    printf '#!/bin/sh\n' > "$T/bin/Xwayland"; chmod +x "$T/bin/Xwayland"
    run WORKSPACE_XWS_BIN="$T/new-satellite" bash "$BRIDGE" check 2>/dev/null \
        || fail "check refused a satellite with -listenfd"
    : > "$CALLS"
    rc=0; run WORKSPACE_XWS_BIN="$T/old-satellite" bash "$BRIDGE" check 2>/dev/null || rc=$?
    [ "$rc" = 1 ] || fail "check accepted a satellite without -listenfd"
    grep -q 'old satellite started' "$CALLS" && fail "the probe started an old satellite"
    # A probe that ignores SIGTERM is killed, so the check cannot hold up the login.
    # It gives up by itself after 30 s, so a regression fails the test instead of
    # leaving a process behind.
    printf '#!/usr/bin/env bash\ntrap "" TERM\nfor ((i = 0; i < 30; i++)); do %s 1; done\n' "$(command -v sleep)" > "$T/stuck-satellite"
    chmod +x "$T/stuck-satellite"
    start=$SECONDS; rc=0
    run WORKSPACE_XWS_BIN="$T/stuck-satellite" bash "$BRIDGE" check 2>/dev/null || rc=$?
    [ "$rc" = 1 ] || fail "check accepted a probe that never exited (exit $rc)"
    [ $((SECONDS - start)) -lt 15 ] || fail "a probe that ignores SIGTERM held the check for $((SECONDS - start)) s"
    # A /tmp/.X11-unix owned by another user: a stat that reports uid 1000.
    rm "$T/bin/stat"
    printf '#!/bin/sh\necho 1000\n' > "$T/bin/stat"; chmod +x "$T/bin/stat"
    rc=0; run WORKSPACE_XWS_BIN="$T/new-satellite" bash "$BRIDGE" check 2>/dev/null || rc=$?
    [ "$rc" = 1 ] || fail "check accepted a /tmp/.X11-unix not owned by root"
    rm "$T/bin/stat"; ln -s "$(command -v stat)" "$T/bin/stat"
    rm -f "$T/bin/Xwayland"
else
    # Loud on purpose: without this block the check verb is barely tested.
    echo "SKIPPED the check tests: /tmp/.X11-unix is not a root-owned sticky directory here" >&2
fi
: > "$CALLS"
rc=0; run WORKSPACE_XWS_BIN="$T/missing" bash "$BRIDGE" check 2>/dev/null || rc=$?
[ "$rc" = 1 ] || fail "check without satellite exited $rc, want 1"
grep -qx 'systemctl --user unset-environment DISPLAY' "$CALLS" || fail "check without satellite left DISPLAY set"

# --- publish / unpublish --------------------------------------------------------
: > "$CALLS"
run bash "$BRIDGE" publish || fail "publish failed"
grep -qx 'systemctl --user set-environment DISPLAY=:12' "$CALLS" || fail "publish: $(cat "$CALLS")"
grep -qx 'dbus DISPLAY=:12' "$CALLS" || fail "publish skipped D-Bus: $(cat "$CALLS")"
: > "$CALLS"
run bash "$BRIDGE" unpublish || fail "unpublish failed"
grep -qx 'systemctl --user unset-environment DISPLAY' "$CALLS" || fail "unpublish: $(cat "$CALLS")"
grep -qx 'dbus DISPLAY=' "$CALLS" || fail "unpublish skipped D-Bus: $(cat "$CALLS")"

echo "x11-bridge: all checks passed"
