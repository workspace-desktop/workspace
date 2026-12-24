#!/usr/bin/env bash
# The recording's stop control (rec-indicator.js). The Core starts it when a
# recording starts, with the control channel on fd 3, and the recording ends when it
# exits. Not for running by hand: without that fd it exits at once.
#
# It draws with cairo (GSK_RENDERER=cairo). With GL, this one small window took
# about 250 MB RSS in a nested session, with cairo about 70 MB. CORE_WAYLAND_DISPLAY
# names the Core's socket, as for run-shot.sh.
set -euo pipefail

export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:-wayland-1}"
export GDK_BACKEND=wayland
export GSK_RENDERER=cairo
# The layer-shell library must load before GTK (soname only; the dynamic linker finds
# it), in front of any LD_PRELOAD already set.
export LD_PRELOAD="libgtk4-layer-shell.so.0${LD_PRELOAD:+:${LD_PRELOAD}}"

exec gjs -m "$(dirname "$(readlink -f "$0")")/rec-indicator.js" "$@"
