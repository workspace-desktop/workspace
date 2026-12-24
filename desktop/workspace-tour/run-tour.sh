#!/usr/bin/env bash
# Open the tour inside the running Core. CORE_WAYLAND_DISPLAY names the socket,
# else the session's own WAYLAND_DISPLAY is used.
set -euo pipefail

export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:-${WAYLAND_DISPLAY:-wayland-1}}"
export GDK_BACKEND=wayland
# The opening moves full screen pictures in 3D, so the tour needs the GPU. Shell
# programs may inherit GSK_RENDERER=cairo from the launcher: that value is not ours.
if [ -n "${WORKSPACE_DEFAULT_GSK_RENDERER:-}" ]; then
    unset GSK_RENDERER WORKSPACE_DEFAULT_GSK_RENDERER
fi
export GSK_RENDERER="${GSK_RENDERER:-gl}"
# GTK would load the Vulkan driver only to list its formats, which costs memory.
export GDK_DISABLE="${GDK_DISABLE:-vulkan}"
# Closed rooms and drawn pictures go back to the system, about 10 MB a visit. The
# marker is the one apps.js knows, so apps the tour opens do not inherit this.
if [ -z "${GLIBC_TUNABLES:-}" ]; then
    export GLIBC_TUNABLES="glibc.malloc.mmap_threshold=65536:glibc.malloc.trim_threshold=65536:glibc.malloc.arena_max=2"
    export WORKSPACE_DEFAULT_GLIBC_TUNABLES=1
fi
export LD_PRELOAD="libgtk4-layer-shell.so.0${LD_PRELOAD:+:${LD_PRELOAD}}"

exec gjs -m "$(dirname "$(readlink -f "$0")")/tour.js" "$@"
