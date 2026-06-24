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

# 1. Launch the Core (winit backend, nested inside your current session).
( cd "$HERE/the-core" && cargo run -- --winit ) &
CORE_PID=$!
echo "[supervisor] the-core started (pid $CORE_PID)"

# 2. Point clients at the Core's Wayland socket.
export WAYLAND_DISPLAY="${THESHELL_WAYLAND_DISPLAY:-wayland-1}"
export GDK_BACKEND=wayland
sleep 2  # give the Core time to create its socket + claim the bus name

# 3. Keep the bar alive while the Core runs; restart it on exit/crash.
while kill -0 "$CORE_PID" 2>/dev/null; do
    echo "[supervisor] starting the-bar (WAYLAND_DISPLAY=$WAYLAND_DISPLAY)"
    gjs -m "$HERE/the-bar/bar.js"
    echo "[supervisor] the-bar exited ($?); restarting in 1s"
    sleep 1
done

echo "[supervisor] the-core gone; exiting"
