#!/usr/bin/env bash
# Show a system-modal prompt (workspace-prompt) inside the running Core. The Core spawns this
# so workspace-prompt inherits the private control fd (it claims the modal role over it).
set -euo pipefail
export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:-wayland-1}"
export GDK_BACKEND=wayland
export GSK_RENDERER=gl
if [[ ${WORKSPACE_PROMPT_MODE:-} == memory ]]; then
    export GSK_RENDERER=cairo
fi
export LD_PRELOAD="libgtk4-layer-shell.so.0${LD_PRELOAD:+:${LD_PRELOAD}}"
exec gjs -m "$(dirname "$(readlink -f "$0")")/prompt.js" "$@"
