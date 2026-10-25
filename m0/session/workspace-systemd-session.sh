#!/usr/bin/env bash
# Entry point for the systemd-managed Workspace session (the wayland-sessions
# .desktop Exec points here). Sets up the session environment, hands it to the
# user systemd + D-Bus, then starts workspace-session.target and blocks until it
# stops (so the display manager keeps the session alive until logout).
set -u

export XDG_SESSION_TYPE=wayland
export XDG_CURRENT_DESKTOP=Workspace
export XDG_SESSION_DESKTOP=Workspace
export GDK_BACKEND=wayland
# Fallback list, not a hard pin: a Qt app whose wayland platform plugin is
# missing (qt5-wayland is often not installed) qFatal-ABORTS on a pinned
# "wayland" — with xcb second it lands on the X11 bridge instead (app-compat
# sweep: baka-mplayer SIGABRT -> works).
export QT_QPA_PLATFORM="wayland;xcb"
# The wayland socket name, exported BEFORE import-environment so D-Bus-activated
# apps get the right display (systemd owns wayland-0 via the .socket unit).
export WAYLAND_DISPLAY=wayland-0
# App-survival opt-in: launches from the compositor/launcher/components go into
# app.slice so they outlive a compositor crash. Published below so every unit
# and the D-Bus-activated launcher inherits it (consumers require exactly "1").
export THESHELL_APP_SLICE=1

# The compositor/component units append their output to %S/workspace/session.log.
# On some systemd versions stdio setup runs BEFORE StateDirectory= creates the
# directory, and the spawn dies with status=209/STDOUT on a fresh machine.
# Guarantee it here, where nothing has raced yet.
#
# The directory is private (0700) and the log is 0600: the log records app names,
# window titles and file paths, and other local users have no business reading it.
# The units set StateDirectoryMode=0700 as well, because systemd resets the
# directory's mode to that value on every unit start. The chmod calls fix an
# older install that created both world-readable.
_state_dir="${XDG_STATE_HOME:-$HOME/.local/state}/workspace"
(umask 077 && mkdir -p "$_state_dir") 2>/dev/null || true
chmod 0700 "$_state_dir" 2>/dev/null || true

# Rotate session.log before anything opens it. Every unit appends to this one file
# with O_APPEND and nothing ever truncates it, so its size is bounded only by how
# much its noisiest writer chooses to say. That is not a theoretical bound: an app
# kept alive by app.slice across a compositor restart (OBS spinning on
# "/dev/video0: select timed out") grew it to 5.0 GB in a single evening. On a
# normal-sized root that fills the disk, and a full disk is a session that cannot
# start — the failure lands at the NEXT login, far from the app that caused it.
#
# Rotate rather than truncate so the log that explains a bad session survives into
# the session where it gets read. One generation is enough; keeping more just moves
# the same unbounded growth into .1, .2, .3.
_log="$_state_dir/session.log"
_log_max=$((256 * 1024 * 1024))
# Only a plain file with a single name may sit at either log path. A symlink would
# send the log, and every unit's StandardOutput=append:, wherever it points; a hard
# link would append to and chmod another file; a FIFO would block the append below
# until a reader appears, and the login with it. Remove the name before anything
# opens the path. A directory is left alone and the writes just fail.
for _f in "$_log" "$_log.1"; do
    if [ -L "$_f" ] || { [ -e "$_f" ] && [ ! -f "$_f" ] && [ ! -d "$_f" ]; } \
        || { [ -f "$_f" ] && [ "$(stat -c %h "$_f" 2>/dev/null || echo 1)" != 1 ]; }; then
        rm -f "$_f" 2>/dev/null || true
    fi
done
if _sz=$(stat -c %s "$_log" 2>/dev/null) && [ "$_sz" -gt "$_log_max" ] 2>/dev/null; then
    # -T: never move the log INTO a directory that sits at the .1 path.
    mv -fT "$_log" "$_log.1" 2>/dev/null || : > "$_log" 2>/dev/null || true
fi
# A start marker, so "did the session script even run?" is answerable from the log
# alone. A login that fails BEFORE this line failed outside Workspace (the display
# manager never handed off); one that fails after it is ours to explain.
# The umask makes a new log 0600. The units open it with O_APPEND later and keep
# whatever mode it already has.
(umask 077 && printf '=== workspace session start: %s ===\n' \
    "$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo unknown)" >> "$_log") 2>/dev/null || true
for _f in "$_log" "$_log.1"; do
    # -f and not -L: chmod follows a symlink, and the log must never be one.
    [ -f "$_f" ] && [ ! -L "$_f" ] && chmod 0600 "$_f" 2>/dev/null
done
unset _sz _log _log_max _f

# X11 bridge, part 1. DISPLAY starts out unset everywhere: a GDM-inherited or
# stale value would point X11 clients at a server that is not ours. Part 2, just
# before the session target starts, sets it again once display :12 is reserved.
# The RESOLVED satellite path travels along (THESHELL_XWS_BIN) so the units check
# and start exactly the binary found here.
#
# Take DISPLAY out of this shell, the user manager and the D-Bus activation
# environment. Used here, when reserving :12 fails, and when the session ends.
# D-Bus activation has no unset; an empty DISPLAY makes X11 clients fail to open
# a display, the same as no DISPLAY.
#
# $1 is the D-Bus timeout in seconds (default 5). Returns 1 when the D-Bus clear
# failed, and _display_cleared records whether D-Bus activation is known to hold
# no DISPLAY=:12. Part 2 and cleanup_units act on a failed clear.
_display_cleared=0
unpublish_display() {
    unset DISPLAY
    systemctl --user unset-environment DISPLAY 2>/dev/null || true
    if command -v dbus-update-activation-environment >/dev/null 2>&1 \
        && ! timeout "${1:-5}" dbus-update-activation-environment DISPLAY= 2>/dev/null; then
        _display_cleared=0
        return 1
    fi
    _display_cleared=1
}
unpublish_display
systemctl --user unset-environment THESHELL_XWS_BIN 2>/dev/null || true
if _xws="$(command -v xwayland-satellite 2>/dev/null)" && [ -n "$_xws" ]; then
    export THESHELL_XWS_BIN="$_xws"
fi
unset _xws

# Seed the keyboard layout from the system config (the-core reads XKB_DEFAULT_*),
# guarding each of layout/variant independently.
if { [ -z "${XKB_DEFAULT_LAYOUT:-}" ] || [ -z "${XKB_DEFAULT_VARIANT:-}" ]; } \
    && command -v localectl >/dev/null 2>&1; then
    _st="$(localectl status 2>/dev/null)"
    _l="$(printf '%s\n' "$_st" | sed -n 's/.*X11 Layout:\s*//p' | tr -d ' ')"
    _v="$(printf '%s\n' "$_st" | sed -n 's/.*X11 Variant:\s*//p' | tr -d ' ')"
    [ -z "${XKB_DEFAULT_LAYOUT:-}" ] && [ -n "$_l" ] && export XKB_DEFAULT_LAYOUT="$_l"
    [ -z "${XKB_DEFAULT_VARIANT:-}" ] && [ -n "$_v" ] && export XKB_DEFAULT_VARIANT="$_v"
    unset _st _l _v
fi

# Publish the session env to the user manager AND the D-Bus activation env, so
# every unit and D-Bus-activated service (portal, polkit agent) sees it.
vars="XDG_SESSION_TYPE XDG_CURRENT_DESKTOP XDG_SESSION_DESKTOP GDK_BACKEND QT_QPA_PLATFORM \
XKB_DEFAULT_LAYOUT XKB_DEFAULT_VARIANT XDG_RUNTIME_DIR WAYLAND_DISPLAY THESHELL_APP_SLICE"
# The resolved bridge path, only when the bridge is installed (above). DISPLAY is
# published separately, once the display is reserved (X11 bridge, part 2).
[ -n "${THESHELL_XWS_BIN:-}" ] && vars="$vars THESHELL_XWS_BIN"
# shellcheck disable=SC2086  # word-splitting $vars into args is intentional
systemctl --user import-environment $vars 2>/dev/null || true
if command -v dbus-update-activation-environment >/dev/null 2>&1; then
    # A bus that does not answer must not hang the login, but a bus that is only
    # slow should still get the new values: 20 s covers a loaded login, and a
    # failure is logged, because D-Bus-activated services (portals among them)
    # would then start with the previous session's display values.
    #
    # DISPLAY= goes along too. The 5 s clear in unpublish_display above may have
    # timed out on the same slow bus, and then a previous session's DISPLAY=:12
    # would survive here, pointing D-Bus-activated X11 clients at a display that is
    # not ours until part 2 reserves it. --systemd sets the empty value in the user
    # manager as well, so it is unset there again right after.
    # shellcheck disable=SC2086  # word-splitting $vars into args is intentional
    if timeout 20 dbus-update-activation-environment --systemd $vars DISPLAY= 2>/dev/null; then
        _display_cleared=1
    else
        echo "workspace-session: could not update the D-Bus activation environment;" \
             "D-Bus-activated services may not find this session's display" >&2
    fi
    systemctl --user unset-environment DISPLAY 2>/dev/null || true
fi

# Teardown must be armed BEFORE anything starts: the failed-start exit below is
# exactly the path that used to strand the socket (it bound wayland-0, the
# target's failed job never propagated a stop, and under linger it survived
# logout — squatting GNOME's display socket until a reboot).
# Exit after cleanup: on INT/TERM (the display manager ending the session) we
# must NOT fall back into the supervision loop and relaunch the compositor.
# Stop the session's units. With a non-empty first argument the display socket's
# filesystem node is LEFT ALONE — used on the way INTO a session, where systemd is
# about to bind it again and unlinking it would only risk stranding the new one
# (systemd unlinks a stale AF_UNIX node itself before binding).
cleanup_units() {
    # DISPLAY leaves D-Bus activation while :12 is still ours. Once the socket
    # closes, any local user can bind :12, and a DISPLAY=:12 left in D-Bus would
    # send the X11 apps D-Bus starts later to that user's server.
    unpublish_display
    systemctl --user stop workspace-session.target 2>/dev/null || true
    # Explicitly, not only via PartOf: a FAILED target start never propagates
    # stop to units that already started.
    systemctl --user stop workspace-wayland.socket workspace-compositor.service 2>/dev/null || true
    # The X11 display too: the wrapper starts this socket itself, before the target,
    # so a failed target start leaves it bound with DISPLAY=:12 published. Its
    # ExecStopPost unpublishes DISPLAY; the clear above already covers a socket
    # that stops without running it. Part 2 starts the socket again on the way in.
    systemctl --user stop workspace-x11.socket 2>/dev/null || true
    # The socket is PartOf the target, so a failed clear cannot hold it open. Try
    # once more and say so if D-Bus still did not answer.
    if [ "$_display_cleared" = 0 ] && ! unpublish_display; then
        echo "workspace: could not clear DISPLAY=:12 from the D-Bus activation" \
             "environment before releasing display :12; X11 apps that D-Bus starts" \
             "later may reach another user's display :12" >&2
    fi
    [ -n "${1:-}" ] && return 0
    # RemoveOnStop=no keeps the FILESYSTEM node after the unit stops (by design,
    # for compositor restarts). On the way OUT of the session, remove it — but only
    # once BOTH the socket unit that OWNS the path and the compositor that may hold
    # it are down, so a teardown race can't unlink a live display (bot review).
    if ! systemctl --user is-active --quiet workspace-wayland.socket 2>/dev/null \
        && ! systemctl --user is-active --quiet workspace-compositor.service 2>/dev/null; then
        rm -f "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/wayland-0" 2>/dev/null || true
    fi
}
# EXIT preserves the real status (a plain 'exit 0' in the trap converted the
# failed-start exit 1 into success, so GDM believed a dead session started —
# bot review). INT/TERM is the display manager's deliberate teardown: exit 0,
# which then flows through the EXIT trap's cleanup with rc=0.
#
# HUP is NOT optional. logind creates session scopes with SendSIGHUP=yes, so at
# logout it sends SIGTERM and then SIGHUP to every process in the scope. Without a
# HUP trap bash dies on that second signal WITHOUT running the TERM trap or the
# EXIT trap, so cleanup_units never ran — and because the units live in the user
# manager (which lingers past the session scope), the compositor, the wayland
# socket and every component survived the logout. The next login then found
# workspace-session.target already active, started nothing, and adopted the old
# VT-switched-away compositor: a desktop that could never draw again.
trap 'rc=$?; cleanup_units; exit $rc' EXIT
trap 'exit 0' INT TERM HUP

# Never inherit a previous session. The trap above is the first line of defence,
# but it cannot cover every way a session can end (SIGKILL, a crashed script, a
# killed user manager), and the failure mode is the worst one we have: a login
# that silently attaches to a dead compositor. Starting from a clean slate costs
# nothing when there is nothing to clean.
if systemctl --user is-active --quiet workspace-session.target 2>/dev/null \
    || systemctl --user is-active --quiet workspace-compositor.service 2>/dev/null; then
    echo "workspace: a previous session was still up; tearing it down first" >&2
    cleanup_units keep-socket-node
    # A teardown that did NOT converge means the units are wedged, and starting on
    # top of them would silently re-adopt the previous session — the very failure
    # this guard exists to prevent. A login the display manager reports as failed is
    # the better outcome: the user lands back at the greeter with a message.
    if systemctl --user is-active --quiet workspace-compositor.service 2>/dev/null; then
        systemctl --user kill --signal=KILL workspace-compositor.service 2>/dev/null || true
        sleep 1
    fi
    if systemctl --user is-active --quiet workspace-compositor.service 2>/dev/null; then
        echo "workspace: could not tear down the previous session; refusing to start" >&2
        exit 1
    fi
fi

# Bring the session scaffolding up (socket, autostart target).
# Clear any FAILED state the desktop portals are carrying into this session.
#
# The portal backends are D-Bus activated and carry systemd's default restart limit. If
# anything asks for a portal while no compositor is up — which is exactly what a
# logout/login transition looks like, and OBS holding a screencast session makes it
# certain — the backend fails "wayland: failed to connect to display", burns all its
# restart attempts in under a second, and lands in start-limit-hit. systemd then refuses
# to activate it for the REST OF THE SESSION, so the capability is silently gone: OBS
# offers no screen-capture source at all and nothing ever explains why.
#
# Observed exactly that: xdg-desktop-portal-wlr failed 3x at 21:39:22, four minutes
# before the compositor started, and screencast stayed dead until the unit was manually
# reset. A fresh login must not inherit the previous session's exhausted restart budget,
# for the same reason it must not inherit its units. reset-failed only clears the
# counter — a backend that still cannot start will fail again and say so.
for _p in xdg-desktop-portal-wlr xdg-desktop-portal xdg-desktop-portal-gtk \
          xdg-desktop-portal-gnome; do
    systemctl --user reset-failed "$_p.service" 2>/dev/null || true
done
unset _p

# X11 bridge, part 2: reserve display :12, then publish DISPLAY.
#
# X11 abstract sockets (@/tmp/.X11-unix/X12) belong to the network namespace, not
# to a user, and libxcb tries the abstract socket first. Exporting DISPLAY=:12
# before we hold that socket let any other local user bind it first and receive
# this user's X11 clients, keystrokes included. Xwayland does not refuse the
# display in that case: it binds what it can and runs on.
#
# So the user manager binds both :12 sockets (workspace-x11.socket) and keeps them
# for the whole session. xwayland-satellite gets them with -listenfd and never
# binds anything itself. DISPLAY goes into the environment only after the socket
# unit is active, and it must happen HERE, before the session target starts: the
# compositor and every component copy their environment at start, and the apps
# they launch inherit it. If the socket cannot be bound (taken by another user, an
# unsafe /tmp/.X11-unix, a satellite without -listenfd), DISPLAY stays unset and
# X11-only apps fail to open a display rather than connect to a stranger's server.
# An X11 client that connects before satellite is ready waits in the socket's
# backlog instead of failing.
#
# The reservation goes ahead even when part 1 could not clear DISPLAY from D-Bus
# activation: a previous session's DISPLAY=:12 left there is harmless while :12 is
# ours. Without :12 it is not, so that case retries the clear and logs a failure.
# The session still starts; refusing it would lock the user out over a D-Bus fault.
_x11_reserved=0
if [ -n "${THESHELL_XWS_BIN:-}" ]; then
    systemctl --user reset-failed workspace-x11.socket 2>/dev/null || true
    # The socket's ExecStartPost publishes DISPLAY=:12, so after a failed start
    # the D-Bus value is unknown again.
    _display_cleared=0
    if systemctl --user start workspace-x11.socket 2>/dev/null \
        && systemctl --user is-active --quiet workspace-x11.socket 2>/dev/null; then
        _x11_reserved=1
        export DISPLAY=:12
        systemctl --user import-environment DISPLAY 2>/dev/null || true
        # 20 s like the bulk update above, which left an empty DISPLAY there: a
        # publish that times out leaves D-Bus-activated X11 clients without :12.
        if command -v dbus-update-activation-environment >/dev/null 2>&1; then
            if ! timeout 20 dbus-update-activation-environment DISPLAY 2>/dev/null; then
                echo "workspace: could not give DISPLAY=:12 to D-Bus activation;" \
                     "D-Bus-activated X11 apps will not find a display" >&2
            fi
        fi
    else
        echo "workspace: could not reserve X11 display :12; X11-only apps will not start (see workspace-x11.socket)" >&2
    fi
fi
if [ "$_x11_reserved" = 0 ] && [ "$_display_cleared" = 0 ] && ! unpublish_display 20; then
    echo "workspace: display :12 is not ours and DISPLAY could not be cleared from the" \
         "D-Bus activation environment; X11 apps that D-Bus starts may reach another" \
         "user's display :12. Log out and back in to retry." >&2
fi
unset _x11_reserved

systemctl --user start workspace-session.target || {
    echo "workspace: failed to start the session target" >&2
    exit 1
}

# First run: show the setup wizard once, in the background.
#
# Backgrounded and display-gated on purpose. The session must come up whether or not the
# wizard runs, and the wizard needs a compositor to draw on, so it waits for the display
# socket rather than racing it. It writes its own marker when finished OR skipped, so
# this reappears only if that marker is deleted.
_marker="${XDG_STATE_HOME:-$HOME/.local/state}/workspace/first-run-done"
_setup="$HOME/.local/lib/workspace/the-setup/run-setup.sh"
if [ ! -e "$_marker" ] && [ -x "$_setup" ]; then
    (
        _sock="${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/${WAYLAND_DISPLAY:-wayland-0}"
        for _ in $(seq 1 60); do
            [ -S "$_sock" ] && break
            sleep 0.5
        done
        # Output goes to the session log, not /dev/null: a wizard that cannot start
        # would otherwise fail invisibly AND retry at every login, with nothing
        # anywhere to say why.
        [ -S "$_sock" ] && "$_setup" || true
    ) &
fi
unset _marker _setup

# Compositor supervision loop. `start --wait` returns each time the compositor
# stops; we then decide:
#   - clean "Exit Workspace" (result success / status 42) → break → log out;
#   - any crash → relaunch it. The session target, the wayland socket, and every
#     app.slice scope stay alive across the relaunch, so systemd does not kill app
#     processes along with the compositor. That does not keep their windows: a
#     Wayland client loses its connection when the compositor dies, and most apps
#     exit then, taking unsaved work with them.
# Configuration snapshots, and the way back to one. Sourced rather than run so the
# crash loop below can take and restore them directly.
# shellcheck source=lib/snapshot.sh
if [ -r "$HOME/.local/lib/workspace/snapshot.sh" ]; then
    . "$HOME/.local/lib/workspace/snapshot.sh"
fi

crashes=0
_snapped=0
while true; do
    # The components too: one that hit its start limit during the crash storm
    # (PartOf restarts them with the compositor) would otherwise stay failed —
    # `start` refuses a unit in start-limit-hit until reset-failed clears it.
    systemctl --user reset-failed workspace-compositor.service \
        workspace-bar.service workspace-wallpaper.service \
        workspace-notifications.service workspace-xwayland.service \
        workspace-x11.socket 2>/dev/null || true
    _started=$(date +%s)
    systemctl --user start --wait workspace-compositor.service || true
    _ran=$(( $(date +%s) - _started ))
    # A compositor that ran a good while before dying isn't part of a crash
    # storm — reset the counter so crashes hours apart don't accumulate.
    [ "$_ran" -ge 30 ] && crashes=0
    # A session that stayed up for two minutes is a working configuration, and this is
    # the only moment anything knows that. Snapshot it once per session: this is what
    # the rollback below has to go back TO.
    if [ "$_ran" -ge 120 ] && [ "$_snapped" = 0 ] && command -v snapshot_take >/dev/null 2>&1; then
        _snapped=1
        snapshot_take good >/dev/null 2>&1 || true
    fi
    result="$(systemctl --user show -p Result --value workspace-compositor.service 2>/dev/null)"
    status="$(systemctl --user show -p ExecMainStatus --value workspace-compositor.service 2>/dev/null)"
    if [ "$result" = success ] || [ "$status" = 42 ]; then
        break   # clean exit → end the session
    fi
    # Crash: drop the breadcrumb the notifications daemon shows on the next start
    # ("Workspace recovered from a crash"). Written HERE, not from the unit's
    # ExecStopPost, because systemctl-kill / SIGKILL bypasses ExecStopPost.
    _sd="${XDG_STATE_HOME:-$HOME/.local/state}/workspace"
    (umask 077 && mkdir -p "$_sd") 2>/dev/null && {
        printf 'result=%s
status=%s
when=%s
'             "$result" "$status" "$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo unknown)"             > "$_sd/last-crash" 2>/dev/null || true
    }
    crashes=$((crashes + 1))

    # THE WAY OUT. Three crashes in a row is not bad luck, and by far the likeliest
    # cause is the configuration: a bar arrangement that will not build, a theme that
    # will not parse, a display profile that leaves nothing to draw on. The session
    # cannot be fixed from inside itself once it will not start — the settings app and
    # the power menu are both on the desktop that is failing — so try the last
    # configuration that DID stay up before giving up on the user's behalf.
    #
    # Once per session. If rolling back does not help, the cause is not the config and
    # repeating it would only destroy the arrangement for nothing.
    if [ "$crashes" = 3 ] && [ "${_rolled_back:-0}" = 0 ] \
        && command -v snapshot_latest >/dev/null 2>&1; then
        _rolled_back=1
        _good="$(snapshot_latest good 2>/dev/null)"
        if [ -n "$_good" ] && snapshot_restore "$_good" >/dev/null 2>&1; then
            echo "workspace: crashed $crashes times; restored the configuration from $(basename "$_good")" >&2
            printf 'restored=%s\nwhen=%s\n' "$(basename "$_good")" \
                "$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo unknown)" \
                > "$_sd/last-restore" 2>/dev/null || true
        else
            echo "workspace: crashed $crashes times and have no known-good configuration to restore" >&2
        fi
    fi

    # Bound the restart storm: too many crashes in a row → give up so the
    # user lands back at the greeter instead of an invisible flapping session.
    if [ "$crashes" -ge 5 ]; then
        echo "workspace: compositor crashed $crashes times; ending the session" >&2
        break
    fi
    sleep 0.3
done
