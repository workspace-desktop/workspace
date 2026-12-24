#!/usr/bin/env bash
# Pull up the screenshot UI inside the running Core.
#
# Connects to the Core's Wayland socket (default wayland-1 — override by exporting
# WAYLAND_DISPLAY first) and sets the GTK4 + layer-shell env the shell needs.
# Bind this to a key in your environment, or just run it.
set -euo pipefail

# Target the Core's socket (default wayland-1) via a DEDICATED var, so the ambient
# WAYLAND_DISPLAY (the host's, e.g. wayland-0, in a host terminal) doesn't shadow it
# and send the screenshot UI to the host instead of the Core.
export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:-wayland-1}"
export GDK_BACKEND=wayland
export GSK_RENDERER=gl
# PREPEND the layer-shell lib (soname only — the dynamic linker resolves it from the
# standard paths, which differ by distro), preserving any existing LD_PRELOAD.
export LD_PRELOAD="libgtk4-layer-shell.so.0${LD_PRELOAD:+:${LD_PRELOAD}}"
# The tool stays resident all session and frees a full-screen frozen frame on every
# close, about 14 MB at 1440p. glibc's dynamic mmap threshold otherwise keeps that
# freed block in the heap. With a fixed threshold, blocks of 1 MB and more are
# mappings of their own, and freeing one returns it to the kernel. Appended to any
# tunables already set; a setting of the threshold that is already there wins.
case ":${GLIBC_TUNABLES:-}:" in
    *:glibc.malloc.mmap_threshold=*) ;;
    *) export GLIBC_TUNABLES="${GLIBC_TUNABLES:+${GLIBC_TUNABLES}:}glibc.malloc.mmap_threshold=1048576" ;;
esac

exec gjs -m "$(dirname "$(readlink -f "$0")")/shot.js" "$@"
