#!/usr/bin/env bash
#
# Supervisor for development. Builds + launches the Core, then keeps BOTH the Core and workspace-bar
# alive: restarts each on crash with capped exponential backoff and a crash-loop
# give-up. A bar that crash-loops is disabled WITHOUT taking the compositor down; a
# Core that crash-loops is unrecoverable and ends the session. Each component is started
# in its OWN process group (setsid), so on exit/interrupt the whole subtree — the
# component, the launcher the Core spawns, AND the apps the launcher spawns — is reaped
# by a SIGTERM→SIGKILL group kill, with no orphans.
#
# Usage:
#   ./dev-supervisor.sh                                    # nested (default w/ host session)
#   WORKSPACE_BACKEND=tty ./dev-supervisor.sh               # DRM login session
#   WORKSPACE_WAYLAND_DISPLAY=name ./dev-supervisor.sh      # override the socket name
#   WORKSPACE_VOICE_ALLOW_NESTED=1 ./dev-supervisor.sh     # allow voice on a trusted test host
# The host can synthesize the shortcut and consent. Leave this unset for normal use.
# Backend defaults to winit when a host display is present, tty otherwise.

set -u
# No job control, so a backgrounded `setsid foo &` does NOT fork — `$!` is the real
# child (and its new group leader), which the group-kill teardown relies on.
set +m
HERE="$(cd "$(dirname "$0")" && pwd)"
# A component that dies within MIN_UPTIME seconds counts as a "fast crash"; after
# MAX_FAST_CRASHES consecutive fast crashes we stop respawning it (no 1Hz spin loop).
MIN_UPTIME=5
MAX_FAST_CRASHES=5
BACKOFF_CAP=16
# Stage 2 liveness: the bar touches HB_FILE every 2s (faults.js watchdog). If it's
# alive but the heartbeat goes stale past WATCHDOG_TIMEOUT, the main loop is hung
# (a sync extension callback) — kill it so it restarts and the breadcrumb attributes
# the hang. A bar we gave up on is retried after BAR_DISABLE_DECAY (self-heal once
# the offending extension is quarantined or an edit fixes it).
WATCHDOG_TIMEOUT=6
BAR_STARTUP_GRACE=20   # give the bar this long to write its first heartbeat
BAR_DISABLE_DECAY=300
# Per-supervisor heartbeat path ($$ = this supervisor's pid), exported so ONLY the
# bar we spawn writes the file we watch (a second, unrelated bar can't spoof it).
HB_FILE="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/workspace/bar-heartbeat.$$"
export WORKSPACE_BAR_HEARTBEAT="$HB_FILE"
FAULTS_FILE="${XDG_STATE_HOME:-$HOME/.local/state}/workspace/bar/faults.json"

# The IDENTITIES of quarantined extensions in the bar's fault ledger, as one
# sorted space-joined line (awk, no jq dependency — faults.js writes pretty JSON,
# so each uuid key and its quarantined flag sit on their own lines in order).
# Identities, not a count: a clear + a fresh quarantine between two bar exits
# leaves the COUNT equal, which would hide the newly contained fault from the
# crash-budget reset (bot review). Empty output = none / no ledger.
quarantine_ids() {
    awk -F'"' '
        /^    "[^"]+": \{/ { cur=$2 }        # per-uuid record: 4-space "uuid": {
        /"quarantined": true/ { if (cur != "") print cur }
    ' "$FAULTS_FILE" 2>/dev/null | sort -u | tr '\n' ' '
}
# True if $2 (space-joined new ids) contains an id absent from $1 (old ids).
has_new_quarantine() {
    local old=" $1 " id
    for id in $2; do
        case "$old" in *" $id "*) ;; *) return 0 ;; esac
    done
    return 1
}
# True if the supervised bar is alive but its main loop is hung. A MISSING heartbeat
# is "still starting" (not hung) until BAR_STARTUP_GRACE elapses; once the file
# exists, staleness past WATCHDOG_TIMEOUT means hung.
bar_hung() {
    { [ -n "$BAR_PID" ] && kill -0 "$BAR_PID" 2>/dev/null; } || return 1
    local hb now up
    now="$(date +%s)"
    if [ ! -f "$HB_FILE" ]; then
        up=$(( now - BAR_START ))
        [ "$up" -ge "$BAR_STARTUP_GRACE" ]
        return
    fi
    hb="$(cat "$HB_FILE" 2>/dev/null)"
    case "$hb" in ''|*[!0-9]*) hb=0 ;; esac
    [ "$(( now - hb ))" -ge "$WATCHDOG_TIMEOUT" ]
}

# Build once up front (dev convenience). Restarts respawn the existing binary — they
# don't rebuild. A login session may have no toolchain in PATH: then we require a
# pre-built binary instead of failing.
if command -v cargo >/dev/null 2>&1; then
    ( cd "$HERE/workspace-core" && cargo build --release --locked ) || { echo "[supervisor] build failed"; exit 1; }
    ( cd "$HERE/workspace-storage" && cargo build --release --locked ) || exit 1
    ( cd "$HERE/workspace-usage" && cargo build --release --locked ) || exit 1
    ( cd "$HERE/workspace-picker" && cargo build --release --locked ) || exit 1
    if [ -f "$HERE/workspace-voice/Cargo.toml" ]; then
        ( cd "$HERE/workspace-voice" && cargo build --release --locked ) || exit 1
    fi
else
    echo "[supervisor] cargo not in PATH; using the pre-built binary"
fi
# Select the binary AFTER building: a fresh checkout has no release artifact yet,
# and selecting beforehand would retain a missing or stale debug path. Honor the
# explicit binary override and resolve relative Cargo targets within the crate.
CORE_BIN="${WORKSPACE_CORE_BIN:-}"
if [ -z "$CORE_BIN" ]; then
    _tdir="${CARGO_TARGET_DIR:-$HERE/workspace-core/target}"
    case "$_tdir" in /*) ;; *) _tdir="$HERE/workspace-core/$_tdir" ;; esac
    # Release preferred (debug builds turn smithay debug_asserts into
    # session-killing panics on client input); debug kept as a fallback for
    # bootstrap flows that only built debug.
    if [ -x "$_tdir/release/workspace-core" ]; then CORE_BIN="$_tdir/release/workspace-core"
    else CORE_BIN="$_tdir/debug/workspace-core"; fi
fi

[ -x "$CORE_BIN" ] || {
    # Fall back to the VM-bootstrap target dir: vm-bootstrap.sh builds into
    # ~/.cache/workspace-target so a host-shared repo isn't clobbered, but its
    # CARGO_TARGET_DIR doesn't survive into a later login session's environment.
    if [ -x "${HOME:-/root}/.cache/workspace-target/release/workspace-core" ]; then
        CORE_BIN="$HOME/.cache/workspace-target/release/workspace-core"
    elif [ -x "${HOME:-/root}/.cache/workspace-target/debug/workspace-core" ]; then
        CORE_BIN="$HOME/.cache/workspace-target/debug/workspace-core"
    fi
}
[ -x "$CORE_BIN" ] || { echo "[supervisor] missing/!executable: $CORE_BIN"; exit 1; }

_storage_target="${CARGO_TARGET_DIR:-$HERE/workspace-storage/target}"
case "$_storage_target" in /*) ;; *) _storage_target="$HERE/workspace-storage/$_storage_target" ;; esac
export WORKSPACE_STORAGE_BIN="$_storage_target/release/workspace-storage"
_usage_target="${CARGO_TARGET_DIR:-$HERE/workspace-usage/target}"
case "$_usage_target" in /*) ;; *) _usage_target="$HERE/workspace-usage/$_usage_target" ;; esac
export WORKSPACE_USAGE_BIN="$_usage_target/release/workspace-usage"
_picker_target="${CARGO_TARGET_DIR:-$HERE/workspace-picker/target}"
case "$_picker_target" in /*) ;; *) _picker_target="$HERE/workspace-picker/$_picker_target" ;; esac
export WORKSPACE_PICKER_BIN="$_picker_target/release/workspace-picker"

if [ -z "${WORKSPACE_VOICE_BIN:-}" ]; then
    _voice_target="${CARGO_TARGET_DIR:-$HERE/workspace-voice/target}"
    case "$_voice_target" in /*) ;; *) _voice_target="$HERE/workspace-voice/$_voice_target" ;; esac
    # An empty override prevents fallback to a stale binary beside the Core.
    export WORKSPACE_VOICE_BIN=
    if [ -f "$HERE/workspace-voice/Cargo.toml" ]; then
        export WORKSPACE_VOICE_BIN="$_voice_target/release/workspace-voice"
    fi
fi

# Capture the HOST display BEFORE overriding WAYLAND_DISPLAY: workspace-core --winit nests in
# the host compositor, so it needs the HOST's display (e.g. wayland-0). The export below
# points the bar/launcher at workspace-core's OWN socket — handing that to winit would make
# workspace-core try to nest in itself and never open a window.
HOST_WAYLAND_DISPLAY="${WAYLAND_DISPLAY:-}"
HOST_DISPLAY="${DISPLAY:-}"

# Backend: explicit WORKSPACE_BACKEND wins; else nest when a host compositor exists.
BACKEND="${WORKSPACE_BACKEND:-}"
if [ -z "$BACKEND" ]; then
    if [ -n "$HOST_WAYLAND_DISPLAY" ] || [ -n "$HOST_DISPLAY" ]; then
        BACKEND=winit
    else
        BACKEND=tty
    fi
fi
echo "[supervisor] backend: $BACKEND"

# shellcheck source=session/lib/cursor-env.sh
. "$HERE/session/lib/cursor-env.sh"

# On a real TTY session, log to a FILE, not stdout: under GDM stdout is a pipe to the
# session worker, and if that pipe ever fills/stops being read, any log write — e.g.
# the teardown messages — blocks the supervisor mid-cleanup and the session never
# ends. (Nested keeps the terminal.) Children inherit the fd, so the Core's tracing
# lands here too.
if [ "$BACKEND" = tty ]; then
    # No /tmp fallback when HOME is unset: another user can plant symlinks there,
    # and mkdir and chmod would follow them. An empty LOG_DIR fails the checks
    # below, so the output is discarded with one warning.
    _state_base="${XDG_STATE_HOME:-${HOME:+$HOME/.local/state}}"
    LOG_DIR="${_state_base:+$_state_base/workspace}"
    LOG_FILE="$LOG_DIR/session.log"
    unset _state_base
    # Private: the log records app names, window titles and file paths. Log to the
    # file only once the directory is 0700 and the log 0600, also when an older run
    # created them world-readable. If either chmod fails, or the log is a symlink, a
    # hard link or not a regular file, write nothing to it: one warning goes to the
    # journal and the output is discarded. Never keep GDM's pipe either: if it fills,
    # a log write blocks the supervisor mid-cleanup and the session never ends. A
    # FIFO would block the same way, on open. umask only in subshells: the session's
    # apps inherit ours.
    _log_ok=0
    if [ -n "$LOG_DIR" ] && (umask 077 && mkdir -p "$LOG_DIR") 2>/dev/null && chmod 0700 "$LOG_DIR" 2>/dev/null \
        && [ ! -L "$LOG_FILE" ] && { [ ! -e "$LOG_FILE" ] || [ -f "$LOG_FILE" ]; } \
        && [ "$(stat -c %h "$LOG_FILE" 2>/dev/null || echo 1)" = 1 ]; then
        # Bound growth: the log appends across session restarts, and verbose Core
        # tracing would otherwise grow it without limit. Keep one 10MB generation.
        if [ "$(stat -c %s "$LOG_FILE" 2>/dev/null || echo 0)" -gt 10485760 ]; then
            # -T: never into a directory at the .1 path. Truncate instead, so the
            # 10MB bound holds either way.
            mv -fT "$LOG_FILE" "$LOG_FILE.1" 2>/dev/null || : >"$LOG_FILE" 2>/dev/null || true
        fi
        # Creating the file also proves it is writable.
        if (umask 077 && : >>"$LOG_FILE") 2>/dev/null && chmod 0600 "$LOG_FILE" 2>/dev/null; then
            _log_ok=1
            if [ -f "$LOG_FILE.1" ] && [ ! -L "$LOG_FILE.1" ]; then
                chmod 0600 "$LOG_FILE.1" 2>/dev/null || true
            fi
        fi
    fi
    if [ "$_log_ok" = 1 ]; then
        exec >>"$LOG_FILE" 2>&1
        echo "[supervisor] logging to $LOG_FILE"
    else
        if command -v logger >/dev/null 2>&1; then
            timeout 2 logger -t workspace-supervisor \
                "cannot keep $LOG_FILE private (0700 directory, 0600 regular file); session output is discarded" \
                2>/dev/null || true
        fi
        exec >/dev/null 2>&1
    fi
    unset _log_ok
fi

# Point clients at the Core's Wayland socket, and tell the Core to bind THAT name
# (WORKSPACE_BIND_SOCKET) instead of auto-picking the first free wayland-N. The default
# differs by backend:
#   tty   → wayland-0: the standard name — snapd's wayland interface only bind-mounts
#           /run/user/<uid>/wayland-0 into snap sandboxes, so a non-standard name makes
#           EVERY snap (Firefox!) fail with EACCES. On a bare TTY it's free (the
#           greeter runs under the gdm uid's own runtime dir).
#   winit → workspace-0: nested shares the host's runtime dir, where wayland-0 is the
#           host's own socket and wayland-1 may be taken too; a project-specific name
#           never collides.
# A stale leftover socket from a crashed session is replaced by libwayland's
# flock-based bind, so restarts re-bind the same name and clients keep working.
if [ -z "${WORKSPACE_WAYLAND_DISPLAY:-}" ]; then
    if [ "$BACKEND" = tty ]; then
        WAYLAND_DISPLAY=wayland-0
    else
        WAYLAND_DISPLAY=workspace-0
    fi
else
    WAYLAND_DISPLAY="$WORKSPACE_WAYLAND_DISPLAY"
fi
export WAYLAND_DISPLAY
export WORKSPACE_BIND_SOCKET="$WAYLAND_DISPLAY"
export GDK_BACKEND=wayland
# Session identity, defaulting when run from a dev terminal (the session script sets
# these for real logins) so the D-Bus env propagation below exports meaningful values.
export XDG_SESSION_TYPE="${XDG_SESSION_TYPE:-wayland}"
export XDG_CURRENT_DESKTOP="${XDG_CURRENT_DESKTOP:-Workspace}"
export QT_QPA_PLATFORM="${QT_QPA_PLATFORM:-wayland}"
# The shell root, so components/extensions can locate sibling tools (e.g. the gear opening
# workspace-wallpaper/settings.js) without hardcoding the repo layout.
export WORKSPACE_ROOT="$HERE"
# Nobody can report a compositor panic without a stack, so every session runs
# with backtraces on.
export RUST_BACKTRACE=1

# GTK4 client requirements when running nested under the Core:
#  - GSK_RENDERER=gl: GTK4's default Vulkan renderer crashes nested with
#    VK_ERROR_SURFACE_LOST_KHR; the GL (or cairo) renderer works. Every client
#    inherits it, so components whose real-session starter defaults to Cairo
#    (the launcher, the wallpaper, the toasts) run with GL here. Export
#    GSK_RENDERER=cairo before starting the supervisor to try Cairo nested.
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

# Point the bar at a config. HONOR a pre-set WORKSPACE_CONFIG (the documented #1 override);
# otherwise seed the XDG default from the in-tree default on first run and use that, so the
# in-place editor's writes persist. The bar always boots (built-in fallback), so a copy
# failure is non-fatal.
if [ -z "${WORKSPACE_CONFIG:-}" ]; then
    CFG_DIR="${XDG_CONFIG_HOME:-${HOME:-/tmp}/.config}/workspace"
    CFG="$CFG_DIR/config.json"
    if [ ! -e "$CFG" ] && [ -e "$HERE/config/config.default.json" ]; then
        if mkdir -p "$CFG_DIR" 2>/dev/null && cp "$HERE/config/config.default.json" "$CFG" 2>/dev/null; then
            echo "[supervisor] seeded $CFG from the default config"
            # A new config gets the default theme too, unless a theme is already there.
            if [ -z "${WORKSPACE_THEME:-}" ] && [ ! -e "$CFG_DIR/theme.css" ] \
                && cp "$HERE/config/themes/workspace.css" "$CFG_DIR/theme.css" 2>/dev/null; then
                echo "[supervisor] seeded $CFG_DIR/theme.css with the Workspace theme"
            fi
        else
            echo "[supervisor] WARNING: could not seed $CFG (the bar will use its built-in default)"
        fi
    fi
    [ -e "$CFG" ] && export WORKSPACE_CONFIG="$CFG"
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
NOTIF_PID=""
RUNTIME_DIR="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}"

# Apps the shell launches here get a session of their own (setsid, as there is no
# app.slice), so a bar or wallpaper restart leaves them running but the group kills
# below would miss them at shutdown. The launch helper records each one as
# "<pid> <starttime>" in this per-supervisor file; cleanup stops the ones whose
# start time still matches. Without the helper script the variable stays unset and
# nothing is recorded.
APP_PIDS_FILE=""
if . "$HERE/session/lib/dev-app-pids.sh" 2>/dev/null \
    && mkdir -p "$RUNTIME_DIR/workspace" 2>/dev/null \
    && dev_app_pids_init "$RUNTIME_DIR/workspace/dev-apps.$$"; then
    APP_PIDS_FILE="$RUNTIME_DIR/workspace/dev-apps.$$"
    export WORKSPACE_APP_PIDS_FILE="$APP_PIDS_FILE"
else
    echo "[supervisor] WARNING: cannot track launched apps; they may outlive the session"
fi
APP_PIDS_PRUNE_AT=0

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
    reap "$NOTIF_PID" TERM
    reap "$WIDGETS_PID" TERM
    # Autostart apps too: each is its own setsid group — tray agents and
    # daemons would otherwise outlive the session (they don't die with the
    # Wayland socket).
    for ap in $AUTOSTART_PIDS; do reap "$ap" TERM; done
    # Apps launched from the shell (recorded, see dev-app-pids.sh): SIGTERM now,
    # SIGKILL below for any that ignored it through the grace period.
    [ -n "$APP_PIDS_FILE" ] && dev_app_pids_term "$APP_PIDS_FILE"
    sleep 2
    reap "$CORE_PID" KILL
    reap "$BAR_PID" KILL
    reap "$WALL_PID" KILL
    reap "$NOTIF_PID" KILL
    reap "$WIDGETS_PID" KILL
    for ap in $AUTOSTART_PIDS; do reap "$ap" KILL; done
    if [ -n "$APP_PIDS_FILE" ]; then
        dev_app_pids_kill
        dev_app_pids_clear "$APP_PIDS_FILE"
    fi
    # Hand the console back to the greeter: with the compositor gone the session VT is
    # a dead graphics-mode screen, and GDM doesn't reliably switch away from it. The
    # greeter lives on tty1; a failure here (no chvt, no greeter) is harmless.
    [ "$BACKEND" = tty ] && command -v chvt >/dev/null 2>&1 && chvt 1 2>/dev/null || true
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
        if busctl --user status org.workspacedesktop.Core >/dev/null 2>&1 \
           && [ -S "$RUNTIME_DIR/$WAYLAND_DISPLAY" ]; then
            return 0
        fi
        sleep 0.2
    done
    return 1
}

# One-shot (with retry): publish the session environment to D-Bus-activated services
# and the systemd user manager, so apps NOT spawned by this supervisor (portal
# frontends, dbus-activated apps) can still find the Core's display. TTY ONLY: nested
# runs share the HOST's activation environment, and exporting our private socket into
# it would misdirect every later D-Bus-activated host app to a dead display after the
# dev session ends. The guard is set only on success so a transient D-Bus failure is
# retried at the next component (re)start.
ENV_PROPAGATED=0
propagate_session_env() {
    [ "$BACKEND" = tty ] || return 0
    [ "$ENV_PROPAGATED" = 0 ] || return 0
    local vars="WAYLAND_DISPLAY XDG_CURRENT_DESKTOP XDG_SESSION_TYPE GDK_BACKEND QT_QPA_PLATFORM"
    [ -n "${XCURSOR_THEME:-}" ] && vars="$vars XCURSOR_THEME"
    [ -n "${XCURSOR_SIZE:-}" ] && vars="$vars XCURSOR_SIZE"
    [ -n "${XCURSOR_PATH:-}" ] && vars="$vars XCURSOR_PATH"
    if command -v dbus-update-activation-environment >/dev/null 2>&1; then
        # --systemd also imports into the systemd user manager; fall back to plain
        # D-Bus-only on non-systemd systems, and never fail the session over this.
        if dbus-update-activation-environment --systemd $vars 2>/dev/null \
            || dbus-update-activation-environment $vars 2>/dev/null; then
            ENV_PROPAGATED=1
        else
            echo "[supervisor] WARNING: could not publish session env to D-Bus (will retry)"
        fi
    elif command -v systemctl >/dev/null 2>&1; then
        if systemctl --user import-environment $vars 2>/dev/null; then
            ENV_PROPAGATED=1
        else
            echo "[supervisor] WARNING: could not import session env into systemd --user (will retry)"
        fi
    else
        ENV_PROPAGATED=1 # neither tool exists; nothing to retry with
    fi
}

CORE_START=0
BAR_START=0
CORE_RESTART_AT=0
# setsid puts each component in its own session/process group (its pid leads it), so the
# launcher it spawns + that launcher's apps are all in the same group and die together
# on the group-kill teardown. (Detaching from the controlling terminal is fine: the
# windows live in the Core's Wayland session, not the terminal; Ctrl-C still reaches the
# supervisor, which orchestrates the teardown.)
# $1 = 1 when this start replaces a Core that crashed: WORKSPACE_CORE_RELAUNCH=1
# makes it skip the login intro (desktop/workspace-core/src/intro.rs). Only the Core gets
# it; the first start of the session clears any value inherited from outside.
start_core() {
    local relaunch="${1:-0}"
    if [ "$BACKEND" = tty ]; then
        # DRM/KMS on a bare TTY under libseat. No host display to nest in — and we must
        # NOT pass one, so the Core never mistakes our own socket for a host.
        setsid env -u WAYLAND_DISPLAY -u DISPLAY WORKSPACE_CORE_RELAUNCH="$relaunch" "$CORE_BIN" --tty &
    else
        # Run with the HOST display (captured above), so --winit nests in the host compositor
        # rather than the bar/launcher's WAYLAND_DISPLAY (which points at workspace-core's own socket).
        WAYLAND_DISPLAY="$HOST_WAYLAND_DISPLAY" DISPLAY="$HOST_DISPLAY" WORKSPACE_CORE_RELAUNCH="$relaunch" \
            setsid "$CORE_BIN" --winit &
    fi
    CORE_PID=$!
    CORE_START=$(date +%s)
    CORE_RESTART_AT=$CORE_START
    echo "[supervisor] workspace-core started (pid $CORE_PID)"
}
start_bar() {
    core_ready || echo "[supervisor] Core not ready in time; starting workspace-bar anyway"
    propagate_session_env
    setsid gjs -m "$HERE/workspace-bar/bar.js" &
    BAR_PID=$!
    BAR_START=$(date +%s)
    echo "[supervisor] workspace-bar started (pid $BAR_PID)"
}
start_wallpaper() {
    core_ready || echo "[supervisor] Core not ready in time; starting workspace-wallpaper anyway"
    setsid gjs -m "$HERE/workspace-wallpaper/wallpaper.js" &
    WALL_PID=$!
    WALL_START=$(date +%s)
    echo "[supervisor] workspace-wallpaper started (pid $WALL_PID)"
}
start_notifications() {
    core_ready || echo "[supervisor] Core not ready in time; starting workspace-notifications anyway"
    setsid gjs -m "$HERE/workspace-notifications/notifications.js" &
    NOTIF_PID=$!
    NOTIF_START=$(date +%s)
    echo "[supervisor] workspace-notifications started (pid $NOTIF_PID)"
}
# The widgets run only while there is one on the desktop, as workspace-widgets.path
# does it under systemd.
WIDGETS_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/workspace/widgets/desktop"
widgets_wanted() {
    local f
    for f in "$WIDGETS_DIR"/*; do [ -e "$f" ] && return 0; done
    return 1
}
start_widgets() {
    setsid gjs -m "$HERE/workspace-widgets/widgets.js" &
    WIDGETS_PID=$!
    WIDGETS_START=$(date +%s)
    echo "[supervisor] workspace-widgets started (pid $WIDGETS_PID)"
}

# True when the ';'-separated desktop list in $1 (an OnlyShowIn or NotShowIn value)
# names one of the ':'-separated desktops in XDG_CURRENT_DESKTOP. Whole names only,
# as the desktop entry spec says: "GNOME" does not match "GNOME-Flashback".
listed_desktop() {
    local want have wants haves
    IFS=';' read -ra wants <<<"$1"
    IFS=':' read -ra haves <<<"${XDG_CURRENT_DESKTOP:-}"
    for want in "${wants[@]}"; do
        [ -n "$want" ] || continue
        for have in "${haves[@]}"; do
            [ "$want" = "$have" ] && return 0
        done
    done
    return 1
}

# XDG autostart (~/.config/autostart/*.desktop) — what the Settings "Startup
# Apps" page manages. Launched once after the desktop is up, unsupervised
# (user apps, not shell components): Hidden=true skipped, OnlyShowIn honored
# against XDG_CURRENT_DESKTOP, NotShowIn honored, Exec field codes (%u %f …)
# stripped. Parsing is grep-simple on purpose — a malformed entry is skipped,
# never fatal.
AUTOSTART_PIDS=""
launch_autostart() {
    local dir="${XDG_CONFIG_HOME:-$HOME/.config}/autostart" f name exec_line only not
    # Test/nested sessions set this so smoke tests don't launch the user's apps.
    [ -n "${WORKSPACE_NO_AUTOSTART:-}" ] && return 0
    [ -d "$dir" ] || return 0
    for f in "$dir"/*.desktop; do
        [ -e "$f" ] || continue
        grep -qi '^Hidden=true' "$f" && continue
        grep -qi '^X-GNOME-Autostart-enabled=false' "$f" && continue
        only=$(grep -m1 '^OnlyShowIn=' "$f" | cut -d= -f2-)
        if [ -n "$only" ] && ! listed_desktop "$only"; then
            continue
        fi
        not=$(grep -m1 '^NotShowIn=' "$f" | cut -d= -f2-)
        if [ -n "$not" ] && listed_desktop "$not"; then
            continue
        fi
        name=$(grep -m1 '^Name=' "$f" | cut -d= -f2-)
        echo "[supervisor] autostart: ${name:-$f}"
        if command -v gio >/dev/null 2>&1; then
            # gio launch parses Exec per the desktop-entry spec (quoting, field
            # codes, Terminal=) — never `sh -c` on a raw Exec string, which both
            # mis-executes legitimately quoted values and evaluates shell
            # metacharacters from the file.
            setsid gio launch "$f" &
        else
            # Fallback without gio: exec the parsed argv, no shell evaluation.
            exec_line=$(grep -m1 '^Exec=' "$f" | cut -d= -f2- | sed 's/ *%[a-zA-Z]//g')
            [ -n "$exec_line" ] || continue
            setsid sh -c 'exec "$@"' _ $exec_line &
        fi
        AUTOSTART_PIDS="$AUTOSTART_PIDS $!"
    done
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
BAR_DISABLED_AT=0            # when we gave up on the bar (for the decay retry)
BAR_HANG=0                  # set when we killed the bar for a stale heartbeat
BAR_QUARANTINED="$(quarantine_ids)"  # quarantined-ext IDENTITIES as of the last (re)start
WALL_FAST=0
WALL_DISABLED=0
NOTIF_FAST=0
NOTIF_DISABLED=0
WIDGETS_PID=""
WIDGETS_FAST=0
WIDGETS_DISABLED=0
start_core
start_bar
start_wallpaper
start_notifications
launch_autostart

# Single supervision loop: poll both children so the trap always sees the live PIDs
# (backgrounding the loops would hide the PIDs from the trap in a subshell copy).
while true; do
    sleep 0.5

    # Keep the launched-app record short: once a minute, drop apps that have
    # exited. Two steps a loop iteration apart, see dev-app-pids.sh.
    if [ -n "$APP_PIDS_FILE" ]; then
        dev_app_pids_prune_finish "$APP_PIDS_FILE"
        now_s=${EPOCHSECONDS:-$(date +%s)}
        if [ $(( now_s - APP_PIDS_PRUNE_AT )) -ge 60 ]; then
            APP_PIDS_PRUNE_AT=$now_s
            dev_app_pids_prune_begin "$APP_PIDS_FILE"
        fi
    fi

    # --- workspace-core (foreground of the session: its give-up is fatal) ---
    if ! kill -0 "$CORE_PID" 2>/dev/null; then
        wait "$CORE_PID" 2>/dev/null
        rc=$?
        up=$(( $(date +%s) - CORE_START ))
        echo "[supervisor] workspace-core exited (rc=$rc) after ${up}s"
        # rc=42 = a clean client-requested shutdown (org.workspacedesktop.Core1.Quit): end the whole
        # session (tear down bar/wallpaper/apps) instead of respawning the compositor.
        if [ "$rc" -eq 42 ]; then
            echo "[supervisor] shutdown requested (Core1.Quit); ending session"
            cleanup 0
        fi
        if [ "$up" -lt "$MIN_UPTIME" ]; then CORE_FAST=$((CORE_FAST + 1)); else CORE_FAST=0; fi
        # LOCKOUT GUARD: before declaring the session unrecoverable, try ONCE
        # with the display profile in safe mode (scales forced to 100%) — a
        # bad persisted scale must never keep the user out of their session.
        if [ "$CORE_FAST" -ge "$MAX_FAST_CRASHES" ] && [ "${WORKSPACE_SAFE_DISPLAYS:-}" != "1" ]; then
            echo "[supervisor] workspace-core crash-looped ${CORE_FAST}×; retrying with WORKSPACE_SAFE_DISPLAYS=1 (scales -> 100%)"
            export WORKSPACE_SAFE_DISPLAYS=1
            CORE_FAST=0
        elif [ "$CORE_FAST" -ge "$MAX_FAST_CRASHES" ]; then
            echo "[supervisor] workspace-core crash-looped ${CORE_FAST}× within ${MIN_UPTIME}s (even in safe-displays mode); session unrecoverable"
            cleanup 1
        fi
        # Reap the OLD Core's group before restarting: its launcher/apps are now
        # orphaned (reparented to init) and the new start_core reassigns CORE_PID, so
        # this is the last chance to kill the old subtree by its (still-valid) group id.
        reap "$CORE_PID" TERM
        b="$(backoff_for "$CORE_FAST")"
        echo "[supervisor] restarting workspace-core in ${b}s"
        sleep "$b"
        start_core 1
        continue # re-evaluate the bar against the fresh Core next iteration
    fi

    # --- workspace-bar (its give-up disables the bar only; the session lives on) ---
    # A DISABLED bar is retried after a cool-down: whatever killed it (a crashing
    # extension) is likely quarantined now, or the user fixed a bad edit.
    if [ "$BAR_DISABLED" = 1 ] && [ "$BAR_DISABLED_AT" -gt 0 ] \
        && [ $(( $(date +%s) - BAR_DISABLED_AT )) -ge "$BAR_DISABLE_DECAY" ]; then
        echo "[supervisor] re-enabling workspace-bar after ${BAR_DISABLE_DECAY}s cool-down"
        BAR_DISABLED=0
        BAR_DISABLED_AT=0
        BAR_FAST=0
        # BAR_PID was cleared when we disabled it, so there's nothing stale to reap;
        # guard anyway in case that ever changes (never signal an empty/zero pid).
        [ -n "$BAR_PID" ] && reap "$BAR_PID" KILL 2>/dev/null || true
        start_bar
    fi
    # A HUNG bar (alive but heartbeat stale) is unresponsive — kill it so it restarts
    # and the breadcrumb attributes the hang. bar_hung honours a startup grace, so a
    # slow-booting bar that hasn't written its first heartbeat isn't mistaken for hung.
    if [ "$BAR_DISABLED" = 0 ] && [ "$BAR_HANG" = 0 ] && bar_hung; then
        echo "[supervisor] workspace-bar heartbeat stale ≥${WATCHDOG_TIMEOUT}s (main loop hung); killing to restart"
        BAR_HANG=1
        reap "$BAR_PID" KILL   # the next iteration's kill -0 sees it dead → restart+attribute
    fi
    if [ "$BAR_DISABLED" = 0 ] && ! kill -0 "$BAR_PID" 2>/dev/null; then
        wait "$BAR_PID" 2>/dev/null
        rc=$?
        up=$(( $(date +%s) - BAR_START ))
        echo "[supervisor] workspace-bar exited (rc=$rc) after ${up}s"
        # A bar exit caused by the Core going down is NOT the bar's fault: if the Core
        # was (re)started within the last MIN_UPTIME seconds, the bar most likely just
        # lost its Wayland connection — don't burn its fast-crash budget for that. Nor is
        # a CLEAN exit (rc=0) a crash — the bar quits rc=0 to reload its config, so rapid
        # config edits must not trip the crash-loop guard and disable the bar.
        now=$(date +%s)
        if [ "$BAR_HANG" = 1 ]; then
            BAR_FAST=$((BAR_FAST + 1))  # a hang counts as a crash regardless of uptime
        elif [ "$rc" -eq 0 ]; then
            BAR_FAST=0
        elif [ "$up" -lt "$MIN_UPTIME" ] && [ $(( now - CORE_RESTART_AT )) -ge "$MIN_UPTIME" ]; then
            BAR_FAST=$((BAR_FAST + 1))
        else
            BAR_FAST=0
        fi
        BAR_HANG=0
        # If the bar quarantined a faulty extension since it last started, the fault
        # is now contained — give it a fresh crash budget so one bad extension doesn't
        # burn the bar's give-up allowance.
        qc="$(quarantine_ids)"
        if has_new_quarantine "$BAR_QUARANTINED" "$qc"; then
            echo "[supervisor] workspace-bar quarantined a faulty extension; resetting its crash budget"
            BAR_FAST=0
        fi
        BAR_QUARANTINED="$qc"
        reap "$BAR_PID" TERM  # reap any orphaned in-group children before respawning (S12)
        if [ "$BAR_FAST" -ge "$MAX_FAST_CRASHES" ]; then
            echo "[supervisor] workspace-bar crash-looped ${BAR_FAST}× within ${MIN_UPTIME}s; disabling it (retry in ${BAR_DISABLE_DECAY}s)"
            BAR_DISABLED=1
            BAR_DISABLED_AT=$(date +%s)
            BAR_PID=""  # reaped already; clear so a later reap can't hit a recycled PID
        else
            # A clean reload (rc=0) restarts immediately; only real crashes back off.
            if [ "$rc" -eq 0 ]; then b=0; else b="$(backoff_for "$BAR_FAST")"; fi
            echo "[supervisor] restarting workspace-bar in ${b}s"
            sleep "$b"
            start_bar
        fi
    fi

    # --- workspace-wallpaper (non-critical: giving up just leaves the desktop bare) ---
    if [ "$WALL_DISABLED" = 0 ] && ! kill -0 "$WALL_PID" 2>/dev/null; then
        wait "$WALL_PID" 2>/dev/null
        rc=$?
        up=$(( $(date +%s) - WALL_START ))
        echo "[supervisor] workspace-wallpaper exited (rc=$rc) after ${up}s"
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
            echo "[supervisor] workspace-wallpaper crash-looped ${WALL_FAST}× within ${MIN_UPTIME}s; disabling it (session continues)"
            WALL_DISABLED=1
        else
            # A clean reload (rc=0) restarts immediately; only real crashes back off.
            if [ "$rc" -eq 0 ]; then b=0; else b="$(backoff_for "$WALL_FAST")"; fi
            echo "[supervisor] restarting workspace-wallpaper in ${b}s"
            sleep "$b"
            start_wallpaper
        fi
    fi

    # --- workspace-notifications (non-critical: giving up just loses toasts) ---
    if [ "$NOTIF_DISABLED" = 0 ] && ! kill -0 "$NOTIF_PID" 2>/dev/null; then
        wait "$NOTIF_PID" 2>/dev/null
        rc=$?
        up=$(( $(date +%s) - NOTIF_START ))
        echo "[supervisor] workspace-notifications exited (rc=$rc) after ${up}s"
        now=$(date +%s)
        if [ "$rc" -eq 0 ]; then
            # rc=0 = the fd.o name is owned elsewhere (nested under a host
            # desktop): that is a PERMANENT condition, don't respawn-spin.
            echo "[supervisor] workspace-notifications yielded the fd.o name; not respawning"
            NOTIF_DISABLED=1
            NOTIF_PID="" # cleanup() must never TERM a reused pid
        elif [ "$up" -lt "$MIN_UPTIME" ] && [ $(( now - CORE_RESTART_AT )) -ge "$MIN_UPTIME" ]; then
            NOTIF_FAST=$((NOTIF_FAST + 1))
        else
            NOTIF_FAST=0
        fi
        if [ "$NOTIF_DISABLED" = 0 ]; then
            if [ "$NOTIF_FAST" -ge "$MAX_FAST_CRASHES" ]; then
                echo "[supervisor] workspace-notifications crash-looped ${NOTIF_FAST}×; disabling it (session continues)"
                NOTIF_DISABLED=1
                NOTIF_PID="" # already reaped — cleanup() must never TERM a reused pid
            else
                b="$(backoff_for "$NOTIF_FAST")"
                echo "[supervisor] restarting workspace-notifications in ${b}s"
                sleep "$b"
                start_notifications
            fi
        fi
    fi

    # --- workspace-widgets (non-critical: giving up just leaves the desktop without them) ---
    if [ -n "$WIDGETS_PID" ] && ! kill -0 "$WIDGETS_PID" 2>/dev/null; then
        wait "$WIDGETS_PID" 2>/dev/null
        rc=$?
        WIDGETS_PID="" # cleanup() must never TERM a reused pid
        now=$(date +%s)
        echo "[supervisor] workspace-widgets exited (rc=$rc) after $(( now - WIDGETS_START ))s"
        if [ "$rc" -ne 0 ] && [ $(( now - WIDGETS_START )) -lt "$MIN_UPTIME" ] && [ $(( now - CORE_RESTART_AT )) -ge "$MIN_UPTIME" ]; then
            WIDGETS_FAST=$((WIDGETS_FAST + 1))
            if [ "$WIDGETS_FAST" -ge "$MAX_FAST_CRASHES" ]; then
                echo "[supervisor] workspace-widgets crash-looped ${WIDGETS_FAST}×; disabling it (session continues)"
                WIDGETS_DISABLED=1
            else
                sleep "$(backoff_for "$WIDGETS_FAST")"
            fi
        else
            WIDGETS_FAST=0
        fi
    fi
    if [ -z "$WIDGETS_PID" ] && [ "$WIDGETS_DISABLED" = 0 ] && widgets_wanted; then
        start_widgets
    fi
done
