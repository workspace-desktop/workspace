#!/usr/bin/env bash
# Open a "New window" placeholder inside the running Core.
#
# Connects to the Core's Wayland socket (default wayland-1; export
# CORE_WAYLAND_DISPLAY to override) as an ordinary GTK4 window. No layer-shell:
# the placeholder is a normal toplevel the layout places like any app.
set -euo pipefail

export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:-${WAYLAND_DISPLAY:-wayland-1}}"
export GDK_BACKEND=wayland
export GSK_RENDERER="${GSK_RENDERER:-gl}"

exec gjs -m "$(dirname "$(readlink -f "$0")")/placeholder.js" "$@"
