#!/usr/bin/env bash
set -eu
export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:?}"
export GDK_BACKEND=wayland
export GSK_RENDERER=cairo
export GDK_DISABLE=gl,vulkan
export GJS_DISABLE_JIT=1
export LD_PRELOAD="libgtk4-layer-shell.so.0${LD_PRELOAD:+:${LD_PRELOAD}}"
if [ -L "$0" ]; then
    dir="$(dirname "$(readlink -f "$0")")"
else
    dir="${0%/*}"
fi
exec gjs -m "$dir/sheet.js"
