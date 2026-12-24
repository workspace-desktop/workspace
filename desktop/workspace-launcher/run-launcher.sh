#!/usr/bin/env bash
# Pull up the launcher inside the running Core.
#
# Connects to the Core's Wayland socket (default wayland-1 — override by exporting
# WAYLAND_DISPLAY first) and sets the GTK4 + layer-shell env the shell needs.
# Bind this to a key in your environment, or just run it.
set -euo pipefail

# Target the Core's socket (default wayland-1) via a DEDICATED var, so the ambient
# WAYLAND_DISPLAY (the host's, e.g. wayland-0, in a host terminal) doesn't shadow it
# and send the launcher to the host instead of the Core.
export WAYLAND_DISPLAY="${CORE_WAYLAND_DISPLAY:-wayland-1}"
export GDK_BACKEND=wayland
# A plain text list with no animations. Cairo skips Mesa GL startup and keeps
# resident memory low. A renderer already set wins: the nested dev session
# exports GSK_RENDERER=gl for every client, so the launcher uses GL there. The
# marker tells apps.js the value is ours, so launched apps do not inherit it.
# GLIBC_TUNABLES comes from workspace-core (DEFAULT_GJS_GLIBC_TUNABLES in state.rs).
if [ -z "${GSK_RENDERER:-}" ]; then
    export GSK_RENDERER=cairo
    export WORKSPACE_DEFAULT_GSK_RENDERER=cairo
fi
# Prepend the layer-shell soname so the dynamic linker resolves it from the
# distro's standard paths while preserving any existing LD_PRELOAD.
export LD_PRELOAD="libgtk4-layer-shell.so.0${LD_PRELOAD:+:${LD_PRELOAD}}"

# Super+Space signals this process with SIGUSR1 (hide) or SIGUSR2 (show). Until
# launcher.js installs its handlers, the default action would kill it, so a press
# right after the spawn must be ignored instead. The handlers replace this, and
# apps the launcher opens later start with the default action again.
trap '' USR1 USR2

exec gjs -m "$(dirname "$(readlink -f "$0")")/launcher.js" "$@"
