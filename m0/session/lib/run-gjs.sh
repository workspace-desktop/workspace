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
export GSK_RENDERER="${GSK_RENDERER:-gl}"
export GTK_A11Y="${GTK_A11Y:-none}"
exec gjs -m "$@"
