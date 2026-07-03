#!/usr/bin/env bash
# Open Workspace Settings inside the running Core.
set -euo pipefail

export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:-wayland-1}"
export GDK_BACKEND=wayland
export GSK_RENDERER=gl

exec gjs -m "$(dirname "$(readlink -f "$0")")/settings.js" "$@"
