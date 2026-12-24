#!/usr/bin/env bash
# Every test of the widgets, away from the running session. Needs bwrap, node, gjs,
# gtk4-broadwayd and, for the keys, gnome-keyring-daemon.
set -u
here=$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")
failed=0
node "$here/parts.mjs" || failed=1
home=$(mktemp -d "${TMPDIR:-/tmp}/widget-tests-XXXXXX")
mkdir -m 700 "$home/run"
alone=(env -u DISPLAY -u WORKSPACE_ROOT -u WORKSPACE_CONFIG -u LD_PRELOAD HOME="$home" XDG_RUNTIME_DIR="$home/run"
    XDG_CONFIG_HOME="$home/config" XDG_DATA_HOME="$home/data" XDG_STATE_HOME="$home/state" XDG_CACHE_HOME="$home/cache"
    WAYLAND_DISPLAY=wayland-nonexistent GTK_A11Y=none GIO_USE_VFS=local GSETTINGS_BACKEND=memory GDK_DEBUG=no-portals
    DBUS_SYSTEM_BUS_ADDRESS=unix:path=/nonexistent dbus-run-session --)
for t in sandbox guide time; do "${alone[@]}" gjs -m "$here/$t.mjs" || failed=1; done
"$here/closed.sh" bash -c 'echo -n pw | gnome-keyring-daemon --unlock --components=secrets >/dev/null; exec gjs -m "$0"' "$here/web.mjs" || failed=1
exit $failed
