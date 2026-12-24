#!/usr/bin/env bash
set -eu
export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:?}"
export GJS_DISABLE_JIT=1
exec gjs -m "$(dirname "$(readlink -f "$0")")/open-thread.js"
