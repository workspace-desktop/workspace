#!/usr/bin/env bash
# Pull up the launcher inside the running Core.
#
# Connects to the Core's Wayland socket (default wayland-1 — override by exporting
# WAYLAND_DISPLAY first) and sets the GTK4 + layer-shell env the shell needs.
# Bind this to a key in your environment, or just run it.
set -euo pipefail

export WAYLAND_DISPLAY="${WAYLAND_DISPLAY:-wayland-1}"
export GDK_BACKEND=wayland
export GSK_RENDERER=gl
# Soname only — let the dynamic linker resolve it from the standard library paths
# (the path differs by distro, e.g. /usr/lib vs /usr/lib/x86_64-linux-gnu).
export LD_PRELOAD="${LD_PRELOAD:-libgtk4-layer-shell.so.0}"

exec gjs -m "$(dirname "$(readlink -f "$0")")/launcher.js" "$@"
