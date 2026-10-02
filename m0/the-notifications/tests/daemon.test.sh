#!/usr/bin/env bash
# The real daemon on a PRIVATE session bus: Notify stays public, the shell
# interface answers a bar and refuses everyone else, GetDnd stays open. Needs a
# display for GTK to start (no window is ever created: DND is switched on
# before the one notification is posted). Skips, passing, without one.
#
#   bash the-notifications/tests/daemon.test.sh
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
if [ -z "${WAYLAND_DISPLAY:-}${DISPLAY:-}" ]; then
    echo "daemon.test.sh: no display; skipped"; exit 0
fi
if [ "${DAEMON_TEST_INNER:-}" != 1 ]; then
    exec env DAEMON_TEST_INNER=1 GIO_USE_VFS=local dbus-run-session -- bash "$0"
fi

ROOT="$(mktemp -d)"
trap 'kill $DAEMON 2>/dev/null || true; wait $DAEMON 2>/dev/null || true; rm -rf "$ROOT"' EXIT
mkdir -p "$ROOT/the-bar"
cp "$HERE/daemon-caller.js" "$ROOT/the-bar/bar.js"

# A private state dir: the daemon shows a crash notice when it finds a crash
# marker there, and the user's real one must not be read or consumed.
mkdir -p "$ROOT/state"
XDG_STATE_HOME="$ROOT/state" THESHELL_ROOT="$ROOT" gjs -m "$HERE/../notifications.js" &
DAEMON=$!
gdbus wait --session --timeout 15 org.freedesktop.Notifications
gdbus wait --session --timeout 15 org.theshell.Notifications

fail=0
check() { if [[ "$3" == *"$2"* ]]; then echo "ok   $1"; else echo "FAIL $1: expected *$2*, got: $3"; fail=1; fi; }
check_not() { if [[ "$3" != *"$2"* ]]; then echo "ok   $1"; else echo "FAIL $1: did not expect *$2*"; fail=1; fi; }

check "History refused for a non-component" "Access denied" \
    "$(busctl --user call org.theshell.Notifications /org/theshell/Notifications org.theshell.Notifications1 History 2>&1 || true)"
check "shell interface is NOT on the fd.o name" "No such interface" \
    "$(busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications org.theshell.Notifications1 History 2>&1 || true)"
check "SetDnd from a bar" "ok" "$(gjs -m "$ROOT/the-bar/bar.js" setdnd)"
check "Notify stays public" "u 1" \
    "$(busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications org.freedesktop.Notifications Notify susssasa{sv}i test 0 '' 'hello from the test' 'body' 0 0 0 2>&1)"
check "GetDnd stays open" "b true" \
    "$(busctl --user call org.theshell.Notifications /org/theshell/Notifications org.theshell.Notifications1 GetDnd 2>&1)"
check "History from a bar shows the notification" "hello from the test" "$(gjs -m "$ROOT/the-bar/bar.js" history)"

# Replace is tied to the sender or its app_name. DND is on, so none of this
# opens a toast.
own="$(gjs -m "$HERE/app-caller.js" own)"
check "another app_name's replaces_id gets a fresh id" "foreign_same_id=false" "$own"
check "the same app_name replaces across connections" "same_app_same_id=true" "$own"
check "the owner replaces its own id in place" "own_replace_same_id=true" "$own"
hist="$(gjs -m "$ROOT/the-bar/bar.js" history)"
check "the owner's update is in history" "replaced by owner" "$hist"
check_not "the owner's old text is gone" "owned by app-caller" "$hist"
check_not "the same-app replace was itself replaced" "same app replace" "$hist"
check "the foreign replace became its own notification" "foreign replace" "$hist"

# One connection posting 30 at once: the first 20 are kept, the rest dropped,
# and the bar hears about it in one or two Changed signals, not 30.
# Then, once the rate limit has refilled, 20 more from the same connection push
# out that app's own older entries and nobody else's.
flood="$(gjs -m "$HERE/app-caller.js" flood "$ROOT/the-bar/bar.js")"
mid="$(grep '^mid_history=' <<<"$flood" || true)"
check "Changed is coalesced during a flood" "changed_ok=true" "$flood"
check "flood ids are unique and non-zero" "ids_unique=true" "$flood"
check "the first 20 of a flood are kept" '"flood 19"' "$mid"
check_not "posts past the rate limit are dropped" '"flood 20"' "$mid"
hist="$(gjs -m "$ROOT/the-bar/bar.js" history)"
check "the second batch is in history" '"second 19"' "$hist"
check_not "one app's older entries made room for its newer ones" '"flood 19"' "$hist"
check "other apps' entries survive the flood" "foreign replace" "$hist"
check "the first notification survives the flood" "hello from the test" "$hist"
[ "$fail" = 0 ] && echo "daemon.test.sh: all passed"
exit $fail
