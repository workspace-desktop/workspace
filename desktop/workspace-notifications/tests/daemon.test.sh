#!/usr/bin/env bash
# The real daemon on a PRIVATE session bus: Notify stays public, the shell
# interface answers a bar and refuses everyone else, GetDnd stays open. Needs a
# display for GTK to start (no window is ever created: DND is switched on
# before the one notification is posted). Skips, passing, without one.
#
#   bash workspace-notifications/tests/daemon.test.sh
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
if [ -z "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ]; then
    echo "daemon.test.sh: no display; skipped"; exit 0
fi
if [ "${DAEMON_TEST_INNER:-}" != 1 ]; then
    exec env DAEMON_TEST_INNER=1 GIO_USE_VFS=local dbus-run-session -- bash "$0"
fi

ROOT="$(mktemp -d)"
DAEMON=
stop_daemon() {
    if [ -n "$DAEMON" ]; then
        kill "$DAEMON" 2>/dev/null || true
        wait "$DAEMON" 2>/dev/null || true
        DAEMON=
    fi
}
trap 'stop_daemon; rm -rf "$ROOT"' EXIT
mkdir -p "$ROOT/workspace-bar"
cp "$HERE/daemon-caller.js" "$ROOT/workspace-bar/bar.js"

# A private state dir: the daemon shows a crash notice when it finds a crash
# marker there, and the user's real one must not be read or consumed.
mkdir -p "$ROOT/state" "$ROOT/config"
printf '{}\n' > "$ROOT/config.json"
# A player that writes down what it is asked to play, so that the test is silent.
mkdir -p "$ROOT/bin" "$ROOT/data/sounds/freedesktop/stereo"
touch "$ROOT/data/sounds/freedesktop/stereo/dialog-warning.oga"
printf '#!/bin/sh\necho "$*" >>"%s"\n' "$ROOT/played" >"$ROOT/bin/pw-play"
chmod +x "$ROOT/bin/pw-play"
start_daemon() {
    XDG_STATE_HOME="$ROOT/state" XDG_CONFIG_HOME="$ROOT/config" WORKSPACE_ROOT="$ROOT" \
        WORKSPACE_CONFIG="$ROOT/config.json" PATH="$ROOT/bin:$PATH" XDG_DATA_HOME="$ROOT/data" \
        gjs -m "$HERE/../notifications.js" &
    DAEMON=$!
    gdbus wait --session --timeout 15 org.freedesktop.Notifications
    for _ in $(seq 1 50); do
        if busctl --user call org.workspacedesktop.Notifications /org/workspacedesktop/Notifications org.workspacedesktop.Notifications1 GetDnd >/dev/null 2>&1; then
            return
        fi
        sleep 0.1
    done
    echo "Notification service did not export its shell interface" >&2
    exit 1
}
start_daemon

fail=0
check() { if [[ "$3" == *"$2"* ]]; then echo "ok   $1"; else echo "FAIL $1: expected *$2*, got: $3"; fail=1; fi; }
check_not() { if [[ "$3" != *"$2"* ]]; then echo "ok   $1"; else echo "FAIL $1: did not expect *$2*"; fail=1; fi; }

check "History refused for a non-component" "Access denied" \
    "$(busctl --user call org.workspacedesktop.Notifications /org/workspacedesktop/Notifications org.workspacedesktop.Notifications1 History 2>&1 || true)"
check "shell interface is NOT on the fd.o name" "No such interface" \
    "$(busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications org.workspacedesktop.Notifications1 History 2>&1 || true)"
check "SetDnd from a bar" "ok" "$(gjs -m "$ROOT/workspace-bar/bar.js" setdnd)"
check "Notify stays public" "u 1" \
    "$(busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications org.freedesktop.Notifications Notify susssasa{sv}i test 0 '' 'hello from the test' 'body' 0 0 0 2>&1)"
check "GetDnd stays open" "b true" \
    "$(busctl --user call org.workspacedesktop.Notifications /org/workspacedesktop/Notifications org.workspacedesktop.Notifications1 GetDnd 2>&1)"
check "History from a bar shows the notification" "hello from the test" "$(gjs -m "$ROOT/workspace-bar/bar.js" history)"

# Everything here runs as host. A host caller may replace a host notification
# under the same app_name from any connection (notify-send -r), and close only
# what its own connection posted. DND is on, so none of this opens a toast.
own="$(gjs -m "$HERE/app-caller.js" own "$ROOT/workspace-bar/bar.js")"
check "another app_name's replaces_id gets a fresh id" "foreign_same_id=false" "$own"
check "the same app_name replaces from another connection" "same_app_same_id=true" "$own"
check "the owner replaces its own id in place" "own_replace_same_id=true" "$own"
check "a close from another connection is ignored" "replaced by owner" "$(grep '^after_foreign_close=' <<<"$own" || true)"
check_not "a close from the poster removes it" "replaced by owner" "$(grep '^after_owner_close=' <<<"$own" || true)"
hist="$(gjs -m "$ROOT/workspace-bar/bar.js" history)"
check_not "the owner's old text is gone" "owned by app-caller" "$hist"
check_not "the same-name replace was replaced again" "same app replace" "$hist"
check "the foreign replace became its own notification" "foreign replace" "$hist"

# notify-send -r: each run is a new connection, and the same app_name
# replaces in place. Another app_name does not.
busn() { busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications \
    org.freedesktop.Notifications Notify susssasa{sv}i "$1" "$2" '' "$3" '' 0 0 0 | awk '{print $2}'; }
osd="$(busn osd 0 'volume 10')"
check "the same app_name replaces across runs" "u $osd" "u $(busn osd "$osd" 'volume 20')"
other="$(busn other-osd "$osd" 'not the volume')"
check_not "another app_name does not replace" "u $osd." "u $other."
# Two scripts started at once, both replacing the same id: both update the
# one notification.
bright="$(busn bright 0 'brightness 10')"
busn bright "$bright" 'brightness 20' >"$ROOT/r1" &
p1=$!
busn bright "$bright" 'brightness 30' >"$ROOT/r2" &
p2=$!
wait "$p1" "$p2"
check "the first of two concurrent replaces keeps the id" "u $bright" "u $(cat "$ROOT/r1")"
check "the second of two concurrent replaces keeps the id" "u $bright" "u $(cat "$ROOT/r2")"
hist="$(gjs -m "$ROOT/workspace-bar/bar.js" history)"
check "concurrent replaces leave one notification" "bright=1" "bright=$(grep -o '"app":"bright"' <<<"$hist" | wc -l)"
check "the replaced volume text is in history" "volume 20" "$hist"
check_not "the old volume text is gone" "volume 10" "$hist"

# A sandboxed caller: busctl in a bwrap root with a made-up .flatpak-info, the
# file the daemon reads through /proc/<pid>/root. Skipped where bwrap cannot
# make a user namespace.
printf '[Application]\nname=org.example.Sandboxed\n' >"$ROOT/flatpak-info"
sandboxed() {
    bwrap --tmpfs / --ro-bind /usr /usr --ro-bind /etc /etc \
        --symlink usr/bin /bin --symlink usr/sbin /sbin --symlink usr/lib /lib --symlink usr/lib64 /lib64 \
        --proc /proc --dev /dev --bind /tmp /tmp --ro-bind "$ROOT/flatpak-info" /.flatpak-info \
        -- "$@"
}
if command -v bwrap >/dev/null && sandboxed true 2>/dev/null; then
    sbusn() { sandboxed busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications \
        org.freedesktop.Notifications Notify susssasa{sv}i "$1" "$2" '' "$3" '' 0 0 0 | awk '{print $2}'; }
    host="$(busn shared 0 'host shared')"
    sbx="$(sbusn shared "$host" 'sandbox shared')"
    check_not "a sandboxed app cannot replace a host notification under its app_name" "u $host." "u $sbx."
    check "the same sandboxed app replaces from another process" "u $sbx" "u $(sbusn shared "$sbx" 'sandbox again')"
    check_not "a host caller cannot replace a sandboxed notification under its app_name" \
        "u $sbx." "u $(busn shared "$sbx" 'host over sandbox')."
    hist="$(gjs -m "$ROOT/workspace-bar/bar.js" history)"
    check "the host notification is unchanged" "host shared" "$hist"
    check "the sandboxed update is in history" "sandbox again" "$hist"
    check_not "the first sandboxed text was replaced" '"sandbox shared"' "$hist"
else
    echo "skip sandboxed caller checks: bwrap cannot run here"
fi

# One connection posting 30 at once: the bar hears about it in a few Changed
# signals, not 30.
burst="$(gjs -m "$HERE/app-caller.js" burst)"
check "Changed is coalesced during a burst" "changed_ok=true" "$burst"
check "burst ids are unique and non-zero" "ids_unique=true" "$burst"

# 64 calls at once from a sender whose identity is not read yet, and one from
# another new sender: every call is answered, none refused.
conc="$(gjs -m "$HERE/app-caller.js" concurrent)"
check "64 concurrent calls from one new sender are answered" "first_answered=64" "$conc"
check "a second new sender is answered alongside them" "second_answered=1" "$conc"
check "no call is refused" "errors=0" "$conc"
check "concurrent ids are unique and non-zero" "ids_unique=true" "$conc"
# Each identity read closes the fds the bus sent with the credentials (the
# pidfd): 40 new connections leave the daemon's fd count where it was.
sleep 0.5 # let earlier connections finish closing
before="$(ls /proc/$DAEMON/fd | wc -l)"
for i in $(seq 1 40); do busn fds 0 "fd check $i" >/dev/null; done
after="$(ls /proc/$DAEMON/fd | wc -l)"
check "identity reads do not leak fds" "fd_leak=no" "fd_leak=$([ $((after - before)) -lt 10 ] && echo no || echo "yes ($before -> $after)")"
check "app list refused for a non-component" "Access denied" \
    "$(busctl --user call org.workspacedesktop.Notifications /org/workspacedesktop/Notifications org.workspacedesktop.Notifications1 GetApps 2>&1 || true)"
apps="$(gjs -m "$ROOT/workspace-bar/bar.js" apps)"
check "the app list includes apps that have posted" '"name":"bright"' "$apps"

busn test 0 'old rule' >/dev/null
hist="$(gjs -m "$ROOT/workspace-bar/bar.js" history)"
key="$(python3 -c 'import json,sys; print(json.load(sys.stdin)["notifications"][0]["appKey"])' <<<"$hist")"
python3 - "$ROOT/config.next" "$key" <<'PYRULE'
import json
import sys
with open(sys.argv[1], 'w') as f:
    json.dump({'notifications': {'apps': {sys.argv[2]: {'lockScreen': False}}}}, f)
PYRULE
mv "$ROOT/config.next" "$ROOT/config.json"
for _ in $(seq 1 25); do
    hist="$(gjs -m "$ROOT/workspace-bar/bar.js" history)"
    [[ "$hist" == *'"showOnLockScreen":false'* ]] && break
    sleep 0.1
done
check "the lock screen policy is reloaded for existing history entries" '"showOnLockScreen":false' "$hist"
sed 's/"lockScreen"/"allow"/' "$ROOT/config.json" > "$ROOT/config.next"
mv "$ROOT/config.next" "$ROOT/config.json"
for _ in $(seq 1 25); do
    hist="$(gjs -m "$ROOT/workspace-bar/bar.js" history)"
    [[ "$hist" != *'"showOnLockScreen":false'* ]] && break
    sleep 0.1
done
busn test 0 'blocked by live rule' >/dev/null
check_not "a live allow rule keeps a new notification out of history" "blocked by live rule" \
    "$(gjs -m "$ROOT/workspace-bar/bar.js" history)"

for _ in $(seq 1 25); do
    [ -s "$ROOT/state/workspace/notification-apps.json" ] && break
    sleep 0.1
done
stop_daemon
start_daemon
check "the app list survives a daemon restart" '"name":"bright"' "$(gjs -m "$ROOT/workspace-bar/bar.js" apps)"
check "Do not disturb starts off after a restart" "b false" \
    "$(busctl --user call org.workspacedesktop.Notifications /org/workspacedesktop/Notifications org.workspacedesktop.Notifications1 GetDnd)"
busn test 0 'blocked after restart' >/dev/null
check_not "the allow rule survives a daemon restart" "blocked after restart" "$(gjs -m "$ROOT/workspace-bar/bar.js" history)"

# The user clicked a window that waits for its dialog: one short sound. Only the Core is
# heard, and not with Do not disturb or with sounds off.
waits() { # what the player was asked to play for one DialogWaits
    sleep 1.1 # the player rests a second between sounds
    : >"$ROOT/played"
    gjs -m "$HERE/core-caller.js" "$@"
    for _ in $(seq 1 20); do
        [ -s "$ROOT/played" ] && break
        sleep 0.1
    done
    echo "played: $(cat "$ROOT/played")"
}
configure() {
    printf '%s\n' "$1" >"$ROOT/config.next"
    mv "$ROOT/config.next" "$ROOT/config.json"
    sleep 1 # the daemon reads it again
}
configure '{}'
played="$(waits)"
check "a window that waits for its dialog makes a sound" "dialog-warning.oga" "$played"
check "the sound is played once" "plays=1" "plays=$(wc -l <"$ROOT/played")"
check_not "a signal from another program is not heard" "dialog-warning" "$(waits stranger)"
configure '{"notifications":{"sounds":false}}'
check_not "no sound with notification sounds off" "dialog-warning" "$(waits)"
configure '{"shell":{"alertSound":"none"}}'
check_not "no sound with the alert sound off" "dialog-warning" "$(waits)"
configure '{}'
check "the sound comes back" "dialog-warning.oga" "$(waits)"
gjs -m "$ROOT/workspace-bar/bar.js" setdnd >/dev/null
check_not "no sound with Do not disturb" "dialog-warning" "$(waits)"
[ "$fail" = 0 ] && echo "daemon.test.sh: all passed"
exit $fail
