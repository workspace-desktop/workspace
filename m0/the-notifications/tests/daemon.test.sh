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

THESHELL_ROOT="$ROOT" gjs -m "$HERE/../notifications.js" &
DAEMON=$!
gdbus wait --session --timeout 15 org.freedesktop.Notifications
gdbus wait --session --timeout 15 org.theshell.Notifications

fail=0
check() { if [[ "$3" == *"$2"* ]]; then echo "ok   $1"; else echo "FAIL $1: expected *$2*, got: $3"; fail=1; fi; }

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
[ "$fail" = 0 ] && echo "daemon.test.sh: all passed"
exit $fail
