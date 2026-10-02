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

# Replace and close are tied to the sender. DND is on, so none of this opens
# a toast.
own="$(gjs -m "$HERE/app-caller.js" own "$ROOT/the-bar/bar.js")"
check "another app_name's replaces_id gets a fresh id" "foreign_same_id=false" "$own"
check "a live poster's id is not replaced under its app_name" "live_same_app_same_id=false" "$own"
check "the owner replaces its own id in place" "own_replace_same_id=true" "$own"
check "a close from another connection is ignored" "replaced by owner" "$(grep '^after_foreign_close=' <<<"$own" || true)"
check_not "a close from the poster removes it" "replaced by owner" "$(grep '^after_owner_close=' <<<"$own" || true)"
hist="$(gjs -m "$ROOT/the-bar/bar.js" history)"
check_not "the owner's old text is gone" "owned by app-caller" "$hist"
check "the foreign replace became its own notification" "foreign replace" "$hist"
check "the same-name replace became its own notification" "same app replace" "$hist"

# notify-send -r: each run is a new connection and the one before has exited,
# so the same app_name replaces in place. Another app_name does not.
busn() { busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications \
    org.freedesktop.Notifications Notify susssasa{sv}i "$1" "$2" '' "$3" '' 0 0 0 | awk '{print $2}'; }
osd="$(busn osd 0 'volume 10')"
# The bus handles the first busctl's hangup on its own schedule; until it has,
# the poster still counts as connected and the replace (rightly) gets a fresh id.
for _ in 1 2 3 4 5 6 7 8 9 10; do
    replaced="$(busn osd "$osd" 'volume 20')"
    [ "$replaced" = "$osd" ] && break
    sleep 0.1
done
check "an exited poster's id is replaced under its app_name" "u $osd" "u $replaced"
other="$(busn other-osd "$osd" 'not the volume')"
check_not "an exited poster's id is not replaced under another app_name" "u $osd." "u $other."
# Two scripts started back to back, both replacing the same id once its
# poster has left: they are decided in order, so both update the one
# notification instead of the second getting a fresh id.
read -r bright poster <<<"$(gjs -m "$HERE/app-caller.js" post bright 'brightness 10')"
for _ in $(seq 1 20); do
    busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus \
        NameHasOwner s "$poster" | grep -q false && break
    sleep 0.1
done
busn bright "$bright" 'brightness 20' >"$ROOT/r1" &
p1=$!
busn bright "$bright" 'brightness 30' >"$ROOT/r2" &
p2=$!
wait "$p1" "$p2"
check "the first of two concurrent replaces keeps the id" "u $bright" "u $(cat "$ROOT/r1")"
check "the second of two concurrent replaces keeps the id" "u $bright" "u $(cat "$ROOT/r2")"
hist="$(gjs -m "$ROOT/the-bar/bar.js" history)"
check "concurrent replaces leave one notification" "bright=1" "bright=$(grep -o '"app":"bright"' <<<"$hist" | wc -l)"
check "the replaced volume text is in history" "volume 20" "$hist"
check_not "the old volume text is gone" "volume 10" "$hist"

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
# Many connections under one app_name share one history limit.
for i in $(seq 1 25); do busn spam 0 "spam $i" >/dev/null; done
hist="$(gjs -m "$ROOT/the-bar/bar.js" history)"
spam="$(grep -o '"app":"spam"' <<<"$hist" | wc -l)"
check "one app_name across connections holds at most 20 entries" "spam=20" "spam=$spam"
check "the newest of them is kept" '"spam 25"' "$hist"
check_not "the oldest of them made room" '"spam 5"' "$hist"
check "other apps' entries survive many connections" "foreign replace" "$hist"
[ "$fail" = 0 ] && echo "daemon.test.sh: all passed"
exit $fail
