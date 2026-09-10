#!/usr/bin/env bash
# Workspace Monitor — what the shell's processes cost, what they log, what the
# compositor says it is doing. A normal GTK4 window (no layer-shell): it tiles like
# any app, or shrinks to a floating square with the header button.
set -euo pipefail
export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:-${WAYLAND_DISPLAY:-wayland-1}}"
export GDK_BACKEND=wayland
export GSK_RENDERER="${GSK_RENDERER:-gl}"
exec gjs -m "$(dirname "$(readlink -f "$0")")/monitor.js" "$@"
