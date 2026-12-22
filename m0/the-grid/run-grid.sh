#!/usr/bin/env bash
# Pull up the app grid inside the running Core.
#
# Connects to the Core's Wayland socket (default wayland-1 — override by exporting
# WAYLAND_DISPLAY first) and sets the GTK4 + layer-shell env the shell needs.
# Bind this to a key in your environment, or just run it.
set -euo pipefail

# Target the Core's socket (default wayland-1) via a DEDICATED var, so the ambient
# WAYLAND_DISPLAY (the host's, e.g. wayland-0, in a host terminal) doesn't shadow it
# and send the app grid to the host instead of the Core.
export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:-wayland-1}"
export GDK_BACKEND=wayland
# The same defaults, and the same markers for apps.js, as session/lib/run-gjs.sh.
if [ -z "${GSK_RENDERER:-}" ]; then
    export GSK_RENDERER=gl
    export THESHELL_DEFAULT_GSK_RENDERER=gl
fi
if [ -z "${GLIBC_TUNABLES:-}" ]; then
    export GLIBC_TUNABLES="glibc.malloc.mmap_threshold=1048576:glibc.malloc.arena_max=2"
    export THESHELL_DEFAULT_GLIBC_TUNABLES=1
fi
# PREPEND the layer-shell lib (soname only — the dynamic linker resolves it from the
# standard paths, which differ by distro), preserving any existing LD_PRELOAD.
export LD_PRELOAD="libgtk4-layer-shell.so.0${LD_PRELOAD:+:${LD_PRELOAD}}"

exec gjs -m "$(dirname "$(readlink -f "$0")")/grid.js" "$@"
