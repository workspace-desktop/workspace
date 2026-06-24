#!/usr/bin/env bash
#
# Minimal M0 supervisor. Launches the Core, then keeps the-bar alive — restarting
# it if it dies, to demonstrate crash isolation (criterion 7). The real
# Supervisor (shell-specification.md §5) comes later.
#
# Usage:
#   THESHELL_WAYLAND_DISPLAY=wayland-1 ./dev-supervisor.sh
# where wayland-1 is the socket the Core advertises (check the Core's logs).

set -u
HERE="$(cd "$(dirname "$0")" && pwd)"

# 1. Build, then launch the Core (winit backend, nested inside your session).
# Run the binary directly rather than via `cargo run` so $! is the-core itself,
# not a wrapper subshell/cargo — otherwise the trap below would leave the-core
# running orphaned.
( cd "$HERE/the-core" && cargo build ) || { echo "[supervisor] build failed"; exit 1; }
"$HERE/the-core/target/debug/the-core" --winit &
CORE_PID=$!
echo "[supervisor] the-core started (pid $CORE_PID)"

# Tear the Core down when the supervisor exits (so Ctrl-C cleans up everything).
trap 'kill "$CORE_PID" 2>/dev/null' EXIT INT TERM

# 2. Point clients at the Core's Wayland socket.
export WAYLAND_DISPLAY="${THESHELL_WAYLAND_DISPLAY:-wayland-1}"
export GDK_BACKEND=wayland

# GTK4 client requirements when running nested under the Core:
#  - GSK_RENDERER=gl: GTK4's default Vulkan renderer crashes nested with
#    VK_ERROR_SURFACE_LOST_KHR; the GL (or cairo) renderer works.
#  - LD_PRELOAD of libgtk4-layer-shell: gtk4-layer-shell must be loaded before
#    libwayland-client, otherwise its GDK hook isn't installed and
#    LayerShell.is_supported() returns false (the bar then exits with FATAL).
#    Language bindings (GJS) can't control link order, so we preload it.
export GSK_RENDERER="${GSK_RENDERER:-gl}"
GTK4_LAYER_SHELL_LIB="$(
    for c in /usr/lib/libgtk4-layer-shell.so.0 /usr/lib*/libgtk4-layer-shell.so.0 \
             /usr/lib/x86_64-linux-gnu/libgtk4-layer-shell.so.0; do
        [ -e "$c" ] && { echo "$c"; break; }
    done
)"
if [ -n "$GTK4_LAYER_SHELL_LIB" ]; then
    export LD_PRELOAD="${GTK4_LAYER_SHELL_LIB}${LD_PRELOAD:+:$LD_PRELOAD}"
else
    echo "[supervisor] WARNING: libgtk4-layer-shell.so.0 not found; the bar may report"
    echo "             'compositor does not support wlr-layer-shell'. Install gtk4-layer-shell."
fi

sleep 2  # give the Core time to create its socket + claim the bus name

# 3. Keep the bar alive while the Core runs; restart it on exit/crash.
while kill -0 "$CORE_PID" 2>/dev/null; do
    echo "[supervisor] starting the-bar (WAYLAND_DISPLAY=$WAYLAND_DISPLAY)"
    gjs -m "$HERE/the-bar/bar.js"
    echo "[supervisor] the-bar exited ($?); restarting in 1s"
    sleep 1
done

echo "[supervisor] the-core gone; exiting"
