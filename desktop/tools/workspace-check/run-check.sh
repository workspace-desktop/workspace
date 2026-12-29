#!/usr/bin/env bash
# The hardware check: a window, or --cli and --json without one.
set -euo pipefail
export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:-${WAYLAND_DISPLAY:-wayland-1}}"
export GDK_BACKEND=wayland
export GSK_RENDERER="${GSK_RENDERER:-gl}"
exec gjs -m "$(dirname "$(readlink -f "$0")")/check.js" "$@"
