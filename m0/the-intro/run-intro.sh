#!/usr/bin/env bash
# Preview the session intro animations without logging out.
#
#   ./run-intro.sh                  cycle all four
#   ./run-intro.sh --style sweep    one of: wordmark, letters, switcher, sweep
#   ./run-intro.sh --loop           keep repeating one style
#
# Space replays, Left and Right change style, Escape quits.
set -u
export GDK_BACKEND="${GDK_BACKEND:-wayland}"
export GSK_RENDERER="${GSK_RENDERER:-gl}"
# This is an ordinary window, so drop the layer-shell preload the session exports
# for the shell's own chrome.
if [ -n "${LD_PRELOAD:-}" ]; then
    LD_PRELOAD="$(printf '%s' "$LD_PRELOAD" | tr ' :' '\n\n' | grep -v 'libgtk4-layer-shell' | paste -sd: -)"
    if [ -n "$LD_PRELOAD" ]; then export LD_PRELOAD; else unset LD_PRELOAD; fi
fi
exec gjs -m "$(dirname "$(readlink -f "$0")")/intro.js" "$@"
