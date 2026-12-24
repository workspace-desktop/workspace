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
# gtk4-layer-shell, preloaded BEFORE libwayland: the numbered badge the picker puts on
# each screen is a layer-shell overlay, and the library only works when it is loaded
# first. The dialog stays an ordinary toplevel, because the library changes only the
# windows that ask for a layer surface (Settings runs the same way). A copy already in
# LD_PRELOAD (the session exports one) is dropped, so the library is loaded once and
# first. A missing library is not fatal: ld.so skips it with a warning, and the picker
# works without badges. Soname resolved per distro via ldconfig, as session/lib/run-gjs.sh
# does.
soname="libgtk4-layer-shell.so.0"
lib="$(ldconfig -p 2>/dev/null | awk -v s="$soname" '$1==s {print $NF; exit}')"
[ -n "$lib" ] || lib="$soname"
rest=""
if [ -n "${LD_PRELOAD:-}" ]; then
    rest="$(printf '%s' "$LD_PRELOAD" | tr ' :' '\n\n' | grep -v -e 'libgtk4-layer-shell' -e '^$' | paste -sd: -)"
fi
export LD_PRELOAD="${lib}${rest:+:$rest}"

command -v gjs >/dev/null 2>&1 || exit 0   # declined, NOT "no chooser"
# A failed exec would exit 126 or 127. With execfail the script carries on instead.
shopt -s execfail
exec gjs -m "$(dirname "$(readlink -f "$0")")/output-chooser.js" "$@"
exit 0   # declined, NOT "no chooser"
