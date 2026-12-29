#!/usr/bin/env bash
# The hardware check: a window on any desktop, or text in a terminal. See check.js.
set -euo pipefail
export GSK_RENDERER="${GSK_RENDERER:-gl}"
display="${CORE_WAYLAND_DISPLAY:-${WAYLAND_DISPLAY:-}}"
case "$display" in /*) socket="$display" ;; *) socket="${XDG_RUNTIME_DIR:-}/$display" ;; esac
# A login of Workspace that failed can leave its display behind, without the socket.
if [ -n "$display" ] && [ -S "$socket" ]; then
    export WAYLAND_DISPLAY="$display" GDK_BACKEND=wayland
elif [ -n "${DISPLAY:-}" ]; then
    unset WAYLAND_DISPLAY
    export GDK_BACKEND=x11
elif [ $# = 0 ]; then
    # Nothing can show a window.
    set -- --cli
fi
exec gjs -m "$(dirname "$(readlink -f "$0")")/check.js" "$@"
