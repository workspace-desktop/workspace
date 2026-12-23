#!/usr/bin/env bash
# Open Workspace Settings inside the running Core.
set -euo pipefail

# Settings handles passwords. Keep them out of crash dumps.
ulimit -c 0

# CORE_WAYLAND_DISPLAY (nested dev Core) wins; otherwise keep the session's own
# display and only fall back to the nested default when nothing is set at all.
export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:-${WAYLAND_DISPLAY:-wayland-1}}"
export GDK_BACKEND=wayland
export GSK_RENDERER="${GSK_RENDERER:-gl}"

# gtk4-layer-shell, preloaded BEFORE libwayland: the Displays page's identify
# badges are overlay layer surfaces. Soname resolved per-distro via ldconfig
# (same logic as session/lib/run-gjs.sh — inlined so this script stays
# runnable from both the repo and the installed tree).
soname="libgtk4-layer-shell.so.0"
if lib="$(ldconfig -p 2>/dev/null | awk -v s="$soname" '$1==s {print $NF; exit}')" \
    && [ -n "$lib" ]; then
    export LD_PRELOAD="${lib}${LD_PRELOAD:+:$LD_PRELOAD}"
else
    export LD_PRELOAD="${soname}${LD_PRELOAD:+:$LD_PRELOAD}"
fi

exec gjs -m "$(dirname "$(readlink -f "$0")")/settings.js" "$@"
