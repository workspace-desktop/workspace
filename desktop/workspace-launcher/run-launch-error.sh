#!/usr/bin/env bash
# Show what an app that did not start printed. The Core runs this and writes the
# text to stdin as JSON. Exit code 10 means "Try again".
set -euo pipefail

export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:-${WAYLAND_DISPLAY:-wayland-1}}"
export GDK_BACKEND=wayland
export GSK_RENDERER=cairo
unset LD_PRELOAD

exec gjs -m "$(dirname "$(readlink -f "$0")")/launch-error.js" "$@"
