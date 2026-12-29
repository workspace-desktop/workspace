#!/usr/bin/env bash
# The hardware check: a window on any desktop, or text in a terminal. See check.js.
set -euo pipefail
export GSK_RENDERER="${GSK_RENDERER:-gl}"
display="${CORE_WAYLAND_DISPLAY:-${WAYLAND_DISPLAY:-}}"
if [ -n "$display" ]; then
    export WAYLAND_DISPLAY="$display" GDK_BACKEND=wayland
elif [ -z "${DISPLAY:-}" ] && [ $# = 0 ]; then
    # Nothing can show a window, for example after a login that failed.
    set -- --cli
fi
exec gjs -m "$(dirname "$(readlink -f "$0")")/check.js" "$@"
