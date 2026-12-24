#!/usr/bin/env bash
# The first-run wizard. The session script runs this once; you can also run it by hand.
#
#   ./run-setup.sh            show it if it has not been completed
#   ./run-setup.sh --force    show it again
#   ./run-setup.sh --dry-run  choose everything, write nothing
set -u
export GDK_BACKEND="${GDK_BACKEND:-wayland}"
export GSK_RENDERER="${GSK_RENDERER:-gl}"
# An ordinary window: drop the layer-shell preload the session exports for shell chrome.
if [ -n "${LD_PRELOAD:-}" ]; then
    LD_PRELOAD="$(printf '%s' "$LD_PRELOAD" | tr ' :' '\n\n' | grep -v 'libgtk4-layer-shell' | paste -sd: -)"
    if [ -n "$LD_PRELOAD" ]; then export LD_PRELOAD; else unset LD_PRELOAD; fi
fi
exec gjs -m "$(dirname "$(readlink -f "$0")")/setup.js" "$@"
