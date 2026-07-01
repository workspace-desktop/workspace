#!/usr/bin/env bash
#
# M0 supervisor. Builds + launches the Core, then keeps BOTH the Core and the-bar
# alive: restarts each on crash with capped exponential backoff and a crash-loop
# give-up. A bar that crash-loops is disabled WITHOUT taking the compositor down; a
# Core that crash-loops is unrecoverable and ends the session. Each component is started
# in its OWN process group (setsid), so on exit/interrupt the whole subtree — the
# component, the launcher the Core spawns, AND the apps the launcher spawns — is reaped
# by a SIGTERM→SIGKILL group kill, with no orphans. The real Supervisor
# (shell-specification.md §5) is later.
#
# Usage:
#   THESHELL_WAYLAND_DISPLAY=wayland-1 ./dev-supervisor.sh
# where wayland-1 is the socket the Core advertises (check the Core's logs).

set -u
# No job control, so a backgrounded `setsid foo &` does NOT fork — `$!` is the real
# child (and its new group leader), which the group-kill teardown relies on.
set +m
HERE="$(cd "$(dirname "$0")" && pwd)"
# Locate the built binary. Honor an explicit override, then CARGO_TARGET_DIR (set when
# building a host-mounted shared folder into a VM-local target dir; see vm-bootstrap.sh),
# else the in-tree default. `cargo build` below already respects CARGO_TARGET_DIR.
CORE_BIN="${THESHELL_CORE_BIN:-${CARGO_TARGET_DIR:-$HERE/the-core/target}/debug/the-core}"

# A component that dies within MIN_UPTIME seconds counts as a "fast crash"; after
# MAX_FAST_CRASHES consecutive fast crashes we stop respawning it (no 1Hz spin loop).
MIN_UPTIME=5
MAX_FAST_CRASHES=5
BACKOFF_CAP=16

# Build once up front. Restarts respawn the existing binary — they don't rebuild.
( cd "$HERE/the-core" && cargo build ) || { echo "[supervisor] build failed"; exit 1; }
[ -x "$CORE_BIN" ] || { echo "[supervisor] missing/!executable: $CORE_BIN"; exit 1; }

# Capture the HOST display BEFORE overriding WAYLAND_DISPLAY: the-core --winit nests in
# the host compositor, so it needs the HOST's display (e.g. wayland-0). The export below
# points the bar/launcher at the-core's OWN socket — handing that to winit would make
# the-core try to nest in itself and never open a window.
HOST_WAYLAND_DISPLAY="${WAYLAND_DISPLAY:-}"
HOST_DISPLAY="${DISPLAY:-}"

# Point clients at the Core's Wayland socket.
export WAYLAND_DISPLAY="${THESHELL_WAYLAND_DISPLAY:-wayland-1}"
export GDK_BACKEND=wayland
# The shell root, so components/extensions can locate sibling tools (e.g. the gear opening
# the-wallpaper/settings.js) without hardcoding the repo layout.
export THESHELL_ROOT="$HERE"

# GTK4 client requirements when running nested under the Core:
#  - GSK_RENDERER=gl: GTK4's default Vulkan renderer crashes nested with
#    VK_ERROR_SURFACE_LOST_KHR; the GL (or cairo) renderer works.
#  - LD_PRELOAD of libgtk4-layer-shell: it must load before libwayland-client, else its
#    GDK hook isn't installed and LayerShell.is_supported() is false (bar exits FATAL).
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

# Point the bar at a config. HONOR a pre-set THESHELL_CONFIG (the documented #1 override);
# otherwise seed the XDG default from the in-tree default on first run and use that, so the
# in-place editor's writes persist. The bar always boots (built-in fallback), so a copy
# failure is non-fatal.
if [ -z "${THESHELL_CONFIG:-}" ]; then
    CFG_DIR="${XDG_CONFIG_HOME:-${HOME:-/tmp}/.config}/theshell"
    CFG="$CFG_DIR/config.json"
    if [ ! -e "$CFG" ] && [ -e "$HERE/config/config.default.json" ]; then
        mkdir -p "$CFG_DIR" 2>/dev/null && cp "$HERE/config/config.default.json" "$CFG" 2>/dev/null \
            && echo "[supervisor] seeded $CFG from the default config" \
            || echo "[supervisor] WARNING: could not seed $CFG (the bar will use its built-in default)"
    fi
    [ -e "$CFG" ] && export THESHELL_CONFIG="$CFG"
fi

HAVE_BUSCTL=0
command -v busctl >/dev/null 2>&1 && HAVE_BUSCTL=1

# --- teardown: reap each child's whole PROCESS GROUP, escalating TERM -> KILL. Each
# component runs under setsid (its own group, led by its pid), so `kill -SIG -- -PID`
# reaps the component, the launcher, and the launcher's apps together. We target the
# children's groups, never the supervisor's own group, so this is correct regardless of
# the supervisor's process-group leadership (e.g. launched by GDM) and the supervisor
# survives to run the KILL escalation. ------------------------------------------------
CORE_PID=""
BAR_PID=""
WALL_PID=""
RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"

reap() { # reap the whole process group led by PID (setsid made PID a group leader)
    local pid="${1:-}" sig="$2"
    [ -n "$pid" ] || return 0
    kill "-$sig" -- "-$pid" 2>/dev/null
    return 0
}
cleanup() {
    # Ignore (don't default) further signals so a second Ctrl-C / a terminal close
    # during the 2s grace window can't abort the KILL escalation; clear EXIT so it
    # can't re-enter.
    trap '' INT TERM HUP QUIT
    trap - EXIT
    echo "[supervisor] shutting down session"
    reap "$CORE_PID" TERM
    reap "$BAR_PID" TERM
    reap "$WALL_PID" TERM
    sleep 2
    reap "$CORE_PID" KILL
    reap "$BAR_PID" KILL
    reap "$WALL_PID" KILL
    exit "${1:-0}"
}
# Trap HUP/QUIT too, not just INT/TERM: because each component is setsid'd into its own
# session, a terminal close (SIGHUP) no longer reaches the children — only the
# supervisor — so WITHOUT trapping HUP the supervisor would die on terminal close and
# leave the whole session orphaned. Trapping it routes terminal-close through cleanup.
trap cleanup INT TERM HUP QUIT EXIT

# Wait (bounded) until the Core is actually accepting connections: its bus name is owned
# AND its Wayland socket exists. Both, because during a Core RESTART the dying Core's bus
# name can linger after its socket is gone (and vice-versa) — gating on one alone races.
core_ready() {
    if [ "$HAVE_BUSCTL" = 0 ]; then
        # No busctl to probe with: gate on the socket alone, then a brief settle.
        for _ in $(seq 1 50); do
            [ -S "$RUNTIME_DIR/$WAYLAND_DISPLAY" ] && { sleep 0.3; return 0; }
            sleep 0.2
        done
        return 1
    fi
    for _ in $(seq 1 50); do
        if busctl --user status org.theshell.Core >/dev/null 2>&1 \
           && [ -S "$RUNTIME_DIR/$WAYLAND_DISPLAY" ]; then
            return 0
        fi
        sleep 0.2
    done
    return 1
}

CORE_START=0
BAR_START=0
CORE_RESTART_AT=0
# setsid puts each component in its own session/process group (its pid leads it), so the
# launcher it spawns + that launcher's apps are all in the same group and die together
# on the group-kill teardown. (Detaching from the controlling terminal is fine: the
# windows live in the Core's Wayland session, not the terminal; Ctrl-C still reaches the
# supervisor, which orchestrates the teardown.)
start_core() {
    # Run with the HOST display (captured above), so --winit nests in the host compositor
    # rather than the bar/launcher's WAYLAND_DISPLAY (which points at the-core's own socket).
    WAYLAND_DISPLAY="$HOST_WAYLAND_DISPLAY" DISPLAY="$HOST_DISPLAY" setsid "$CORE_BIN" --winit &
    CORE_PID=$!
    CORE_START=$(date +%s)
    CORE_RESTART_AT=$CORE_START
    echo "[supervisor] the-core started (pid $CORE_PID)"
}
start_bar() {
    core_ready || echo "[supervisor] Core not ready in time; starting the-bar anyway"
    setsid gjs -m "$HERE/the-bar/bar.js" &
    BAR_PID=$!
    BAR_START=$(date +%s)
    echo "[supervisor] the-bar started (pid $BAR_PID)"
}
start_wallpaper() {
    core_ready || echo "[supervisor] Core not ready in time; starting the-wallpaper anyway"
    setsid gjs -m "$HERE/the-wallpaper/wallpaper.js" &
    WALL_PID=$!
    WALL_START=$(date +%s)
    echo "[supervisor] the-wallpaper started (pid $WALL_PID)"
}

# capped exponential backoff for the Nth consecutive fast crash (echoes the seconds).
backoff_for() {
    local fast="$1" b=1
    [ "$fast" -gt 0 ] && b=$(( 1 << (fast - 1) ))
    [ "$b" -gt "$BACKOFF_CAP" ] && b="$BACKOFF_CAP"
    echo "$b"
}

CORE_FAST=0
BAR_FAST=0
BAR_DISABLED=0
WALL_FAST=0
WALL_DISABLED=0
start_core
start_bar
start_wallpaper

# Single supervision loop: poll both children so the trap always sees the live PIDs
# (backgrounding the loops would hide the PIDs from the trap in a subshell copy).
while true; do
    sleep 0.5

    # --- the-core (foreground of the session: its give-up is fatal) ---
    if ! kill -0 "$CORE_PID" 2>/dev/null; then
        wait "$CORE_PID" 2>/dev/null
        rc=$?
        up=$(( $(date +%s) - CORE_START ))
        echo "[supervisor] the-core exited (rc=$rc) after ${up}s"
        # rc=42 = a clean client-requested shutdown (org.theshell.Core1.Quit): end the whole
        # session (tear down bar/wallpaper/apps) instead of respawning the compositor.
        if [ "$rc" -eq 42 ]; then
            echo "[supervisor] shutdown requested (Core1.Quit); ending session"
            cleanup 0
        fi
        if [ "$up" -lt "$MIN_UPTIME" ]; then CORE_FAST=$((CORE_FAST + 1)); else CORE_FAST=0; fi
        if [ "$CORE_FAST" -ge "$MAX_FAST_CRASHES" ]; then
            echo "[supervisor] the-core crash-looped ${CORE_FAST}× within ${MIN_UPTIME}s; session unrecoverable"
            cleanup 1
        fi
        # Reap the OLD Core's group before restarting: its launcher/apps are now
        # orphaned (reparented to init) and the new start_core reassigns CORE_PID, so
        # this is the last chance to kill the old subtree by its (still-valid) group id.
        reap "$CORE_PID" TERM
        b="$(backoff_for "$CORE_FAST")"
        echo "[supervisor] restarting the-core in ${b}s"
        sleep "$b"
        start_core
        continue # re-evaluate the bar against the fresh Core next iteration
    fi

    # --- the-bar (its give-up disables the bar only; the session lives on) ---
    if [ "$BAR_DISABLED" = 0 ] && ! kill -0 "$BAR_PID" 2>/dev/null; then
        wait "$BAR_PID" 2>/dev/null
        rc=$?
        up=$(( $(date +%s) - BAR_START ))
        echo "[supervisor] the-bar exited (rc=$rc) after ${up}s"
        # A bar exit caused by the Core going down is NOT the bar's fault: if the Core
        # was (re)started within the last MIN_UPTIME seconds, the bar most likely just
        # lost its Wayland connection — don't burn its fast-crash budget for that. Nor is
        # a CLEAN exit (rc=0) a crash — the bar quits rc=0 to reload its config, so rapid
        # config edits must not trip the crash-loop guard and disable the bar.
        now=$(date +%s)
        if [ "$rc" -eq 0 ]; then
            BAR_FAST=0
        elif [ "$up" -lt "$MIN_UPTIME" ] && [ $(( now - CORE_RESTART_AT )) -ge "$MIN_UPTIME" ]; then
            BAR_FAST=$((BAR_FAST + 1))
        else
            BAR_FAST=0
        fi
        if [ "$BAR_FAST" -ge "$MAX_FAST_CRASHES" ]; then
            echo "[supervisor] the-bar crash-looped ${BAR_FAST}× within ${MIN_UPTIME}s; disabling it (session continues)"
            BAR_DISABLED=1
        else
            # A clean reload (rc=0) restarts immediately; only real crashes back off.
            if [ "$rc" -eq 0 ]; then b=0; else b="$(backoff_for "$BAR_FAST")"; fi
            echo "[supervisor] restarting the-bar in ${b}s"
            sleep "$b"
            start_bar
        fi
    fi

    # --- the-wallpaper (non-critical: giving up just leaves the desktop bare) ---
    if [ "$WALL_DISABLED" = 0 ] && ! kill -0 "$WALL_PID" 2>/dev/null; then
        wait "$WALL_PID" 2>/dev/null
        rc=$?
        up=$(( $(date +%s) - WALL_START ))
        echo "[supervisor] the-wallpaper exited (rc=$rc) after ${up}s"
        # rc=0 = a clean config-reload restart; a Core-restart window = not its fault.
        now=$(date +%s)
        if [ "$rc" -eq 0 ]; then
            WALL_FAST=0
        elif [ "$up" -lt "$MIN_UPTIME" ] && [ $(( now - CORE_RESTART_AT )) -ge "$MIN_UPTIME" ]; then
            WALL_FAST=$((WALL_FAST + 1))
        else
            WALL_FAST=0
        fi
        if [ "$WALL_FAST" -ge "$MAX_FAST_CRASHES" ]; then
            echo "[supervisor] the-wallpaper crash-looped ${WALL_FAST}× within ${MIN_UPTIME}s; disabling it (session continues)"
            WALL_DISABLED=1
        else
            # A clean reload (rc=0) restarts immediately; only real crashes back off.
            if [ "$rc" -eq 0 ]; then b=0; else b="$(backoff_for "$WALL_FAST")"; fi
            echo "[supervisor] restarting the-wallpaper in ${b}s"
            sleep "$b"
            start_wallpaper
        fi
    fi
done
