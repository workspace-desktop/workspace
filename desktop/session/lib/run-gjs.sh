#!/usr/bin/env bash
# Launch a GJS shell component with gtk4-layer-shell preloaded BEFORE libwayland
# (required for LayerShell.is_supported()). Resolves the soname per-distro via
# ldconfig so it works on Ubuntu/Fedora/openSUSE/Arch without hardcoded paths.
set -u
soname="libgtk4-layer-shell.so.0"
if lib="$(ldconfig -p 2>/dev/null | awk -v s="$soname" '$1==s {print $NF; exit}')" \
    && [ -n "$lib" ]; then
    export LD_PRELOAD="${lib}${LD_PRELOAD:+:$LD_PRELOAD}"
else
    # Fall back to the soname; ld.so resolves it from the default search path.
    export LD_PRELOAD="${soname}${LD_PRELOAD:+:$LD_PRELOAD}"
fi
# GL by default. The wallpaper, the widgets and the notification toasts draw mostly still
# surfaces, so they use Cairo and hold no resident Mesa GL context. A renderer
# the user set wins. WORKSPACE_DEFAULT_GSK_RENDERER marks the value as ours, so
# apps these components open do not inherit it (apps.js sanitizeChildEnv) and
# pick their own renderer.
if [ -z "${GSK_RENDERER:-}" ]; then
    component="${1:-}"
    case "${component##*/}" in
        wallpaper.js | notifications.js | widgets.js)
            export GSK_RENDERER=cairo
            export WORKSPACE_DEFAULT_GSK_RENDERER=cairo
            ;;
        *)
            export GSK_RENDERER=gl
            export WORKSPACE_DEFAULT_GSK_RENDERER=gl
            ;;
    esac
fi
# Return large temporary image and Cairo buffers to the kernel rather than
# pinning them in glibc arenas across long-running GJS daemons. The same string
# is DEFAULT_GJS_GLIBC_TUNABLES in workspace-core's state.rs, which applies it to the
# helpers the compositor spawns; a test there keeps the two equal.
if [ -z "${GLIBC_TUNABLES:-}" ]; then
    export GLIBC_TUNABLES="glibc.malloc.mmap_threshold=1048576:glibc.malloc.arena_max=2"
    export WORKSPACE_DEFAULT_GLIBC_TUNABLES=1
fi
# Accessibility stays on, so screen readers can read the shell. Before its first
# window GTK asks the session bus for the accessibility bus address, synchronously,
# and waits up to 25 seconds for the answer. Ask first, with a short timeout; when
# nothing answers, run this component without accessibility instead of stalling it.
# Two seconds: the bar's systemd watchdog (WatchdogSec=6) counts from exec.
# A GTK_A11Y the caller set wins, and AT_SPI_BUS_ADDRESS means GTK will not ask.
# The note goes to stderr, which the units append to the session log.
a11y_off() {
    echo "run-gjs: the accessibility bus did not answer; ${1:-this component} starts without accessibility" >&2
    export GTK_A11Y=none
}
if [ -z "${GTK_A11Y+set}" ] && [ -z "${AT_SPI_BUS_ADDRESS:-}" ]; then
    if command -v gdbus >/dev/null 2>&1; then
        gdbus call --session --dest org.a11y.Bus --object-path /org/a11y/bus \
            --method org.a11y.Bus.GetAddress --timeout 2 >/dev/null 2>&1 \
            || a11y_off "${1:-}"
    elif command -v busctl >/dev/null 2>&1; then
        busctl --user --timeout=2 call org.a11y.Bus /org/a11y/bus org.a11y.Bus GetAddress \
            >/dev/null 2>&1 || a11y_off "${1:-}"
    fi
fi
exec gjs -m "$@"
