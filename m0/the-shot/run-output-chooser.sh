#!/usr/bin/env bash
# The screencast output picker, launched by xdg-desktop-portal-wlr (chooser_type=simple).
#
# xdpw runs this and reads stdout: "Monitor: <name>" picks a screen, empty means the user
# declined. Exit code 127 is RESERVED by xdpw for "no chooser found", so this wrapper must
# never exit 127 — hence no `set -e` and an explicit exit 0 on every failure path. A
# missing gjs or a broken script has to read as "declined", not as "chooser absent",
# or xdpw silently falls back to slurp and the user gets the bare crosshair again.
set -u

# Unlike the other run-*.sh wrappers this does NOT override WAYLAND_DISPLAY: xdpw is a
# session service, so it already runs on the compositor's socket, and forcing the
# dev-default (wayland-1) would send the picker to a display that isn't there.
export GDK_BACKEND=wayland
export GSK_RENDERER="${GSK_RENDERER:-gl}"
# Strip the layer-shell shim: this is an ordinary toplevel, and the session exports the
# preload globally for the shell's own chrome.
if [ -n "${LD_PRELOAD:-}" ]; then
    LD_PRELOAD="$(printf '%s' "$LD_PRELOAD" | tr ' :' '\n\n' | grep -v 'libgtk4-layer-shell' | paste -sd: -)"
    if [ -n "$LD_PRELOAD" ]; then export LD_PRELOAD; else unset LD_PRELOAD; fi
fi

command -v gjs >/dev/null 2>&1 || exit 0   # declined, NOT "no chooser"
exec gjs -m "$(dirname "$(readlink -f "$0")")/output-chooser.js" "$@"
