#!/usr/bin/env bash
# Entry point for the systemd-managed Workspace session (the wayland-sessions
# .desktop Exec points here). Sets up the session environment, hands it to the
# user systemd + D-Bus, then starts workspace-session.target and blocks until it
# stops (so the display manager keeps the session alive until logout).
set -u

export XDG_SESSION_TYPE=wayland
export XDG_CURRENT_DESKTOP=Workspace
export XDG_SESSION_DESKTOP=Workspace
# Blender draws its own title bar only on GNOME and reads this name first. Without it
# its windows have no buttons, because Workspace draws no title bars. Older Electron
# versions set the variable for themselves. A few Electron apps copy it back before they
# start other programs, and those then behave as on GNOME (xdg-open uses gio).
export ORIGINAL_XDG_CURRENT_DESKTOP=Workspace:GNOME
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
export WORKSPACE_APP_SLICE=1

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
#
# The end and every crash of the compositor get a line too, with the same boot and
# process ID. The hardware check reads them. A start without an end says that the
# computer stopped, or that something killed the session.
_boot="$(tr -d - 2>/dev/null < /proc/sys/kernel/random/boot_id)" || _boot=""
_log_session() { # $1 = start, crash or end, the rest = facts as name=value
    local what="$1"
    shift
    (umask 077 && printf '=== workspace session %s: %s boot=%s pid=%s%s ===\n' "$what" \
        "$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo unknown)" "${_boot:0:8}" "$$" "${*:+ $*}" \
        >> "$_log") 2>/dev/null || true
}
_log_session start
for _f in "$_log" "$_log.1"; do
    # -f and not -L: chmod follows a symlink, and the log must never be one.
    [ -f "$_f" ] && [ ! -L "$_f" ] && chmod 0600 "$_f" 2>/dev/null
done
unset _sz _log_max _f

# X11 bridge, part 1. DISPLAY starts out unset everywhere: a GDM-inherited or
# stale value would point X11 clients at a server that is not ours. Part 2, just
# before the session target starts, sets it again once display :12 is reserved.
# The RESOLVED satellite path travels along (WORKSPACE_XWS_BIN) so the units check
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
systemctl --user unset-environment WORKSPACE_XWS_BIN 2>/dev/null || true
if _xws="$(command -v xwayland-satellite 2>/dev/null)" && [ -n "$_xws" ]; then
    export WORKSPACE_XWS_BIN="$_xws"
fi
unset _xws

# Snap apps. snapd puts their .desktop files and icons under /var/lib/snapd/desktop
# and adds that folder to XDG_DATA_DIRS from /etc/profile.d, which only login shells
# read. The session's units start with the user manager's environment instead, so
# without this the grid, the launcher and the overview search list no snap apps.
# The folder goes at the end of the list the units would get anyway, and only when
# snapd is installed. A value the manager shows quoted ($'...', '...' or "...",
# for one with spaces or odd bytes) is left alone.
_snap_desktop="${WORKSPACE_SNAP_DESKTOP_DIR:-/var/lib/snapd/desktop}"
_publish_data_dirs=0
if [ -d "$_snap_desktop" ]; then
    _dirs="$(systemctl --user show-environment 2>/dev/null | sed -n 's/^XDG_DATA_DIRS=//p')"
    case "$_dirs" in
        "\$'"* | "'"* | '"'*)
            # Quoted: the value can't be read back here, and replacing it would
            # drop what it holds (Flatpak's folders, for one). Nothing is changed.
            ;;
        *)
            [ -n "$_dirs" ] || _dirs="${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
            case ":$_dirs:" in
                *":$_snap_desktop:"* | *":$_snap_desktop/:"*) ;;
                *) _dirs="$_dirs:$_snap_desktop" ;;
            esac
            export XDG_DATA_DIRS="$_dirs"
            _publish_data_dirs=1
            ;;
    esac
fi
unset _snap_desktop _dirs

# Publish the session env to the user manager AND the D-Bus activation env, so
# every unit and D-Bus-activated service (portal, polkit agent) sees it.
vars="XDG_SESSION_TYPE XDG_CURRENT_DESKTOP XDG_SESSION_DESKTOP GDK_BACKEND QT_QPA_PLATFORM \
XDG_RUNTIME_DIR WAYLAND_DISPLAY WORKSPACE_APP_SLICE"
[ "$_publish_data_dirs" = 1 ] && vars="$vars XDG_DATA_DIRS"
unset _publish_data_dirs
# Where the shell's files are. Units in the home folder override a package's, so a
# home install wins whenever its units are there.
_lib="$HOME/.local/lib/workspace"
if [ ! -e "$HOME/.config/systemd/user/workspace-compositor.service" ] \
    && [ -x /usr/lib/workspace/workspace-core ]; then
    _lib=/usr/lib/workspace
fi
# shellcheck source=lib/cursor-env.sh
if [ -r "$_lib/cursor-env.sh" ]; then
    . "$_lib/cursor-env.sh"
fi
# The keyboard. A value the user set wins, from the login's environment or from
# environment.d, which only the user manager reads. The manager also keeps what an
# earlier login took from the system, and GDM hands all of that to this script.
# WORKSPACE_SYSTEM_KEYBOARD names those values, and they are looked up again. The logout
# leaves them alone: a login screen that restarts can start this session before the last
# one has ended, and its clean-up would take the keyboard away again.
_kb_vars="XKB_DEFAULT_LAYOUT XKB_DEFAULT_VARIANT XKB_DEFAULT_OPTIONS"
_kb_manager() { # $1 = name: its value in the user manager
    local value
    value="$(systemctl --user show-environment 2>/dev/null | sed -n "s/^$1=//p")"
    # A value with brackets is printed as $'us(intl)'.
    case "$value" in "\$'"*"'") value="${value#??}"; value="${value%?}" ;; esac
    printf '%s' "$value"
}
_kb_system=",$(_kb_manager WORKSPACE_SYSTEM_KEYBOARD),"
for _kb_n in $_kb_vars; do
    case "$_kb_system" in
        *",$_kb_n,"*)
            [ "${!_kb_n:-}" != "$(_kb_manager "$_kb_n")" ] || unset "$_kb_n"
            systemctl --user unset-environment "$_kb_n" 2>/dev/null || true ;;
    esac
    [ -n "${!_kb_n:-}" ] || export "$_kb_n=$(_kb_manager "$_kb_n")"
done
_kb_own="$(for _kb_n in $_kb_vars; do echo "$_kb_n=${!_kb_n}"; done)"
# An older install in the home folder does not have this file, a package next to it may.
for _kb_file in "$_lib/keyboard-env.sh" /usr/lib/workspace/keyboard-env.sh; do
    # shellcheck source=lib/keyboard-env.sh
    if [ -r "$_kb_file" ]; then
        . "$_kb_file"
        break
    fi
done
_kb_set=WORKSPACE_SYSTEM_KEYBOARD
_kb_system=""
for _kb_n in $_kb_vars; do
    if [ -n "${!_kb_n:-}" ]; then
        [ "${!_kb_n}" = "$(_kb_manager "$_kb_n")" ] || _kb_set="$_kb_set $_kb_n"
        grep -qxF "$_kb_n=${!_kb_n}" <<< "$_kb_own" || _kb_system="$_kb_system,$_kb_n"
    else
        unset "$_kb_n"
        systemctl --user unset-environment "$_kb_n" 2>/dev/null || true
    fi
done
export WORKSPACE_SYSTEM_KEYBOARD="${_kb_system#,}"
unset -f _kb_manager
unset _kb_vars _kb_n _kb_file _kb_own _kb_system
[ -n "${XCURSOR_THEME:-}" ] && vars="$vars XCURSOR_THEME"
[ -n "${XCURSOR_SIZE:-}" ] && vars="$vars XCURSOR_SIZE"
[ -n "${XCURSOR_PATH:-}" ] && vars="$vars XCURSOR_PATH"
# Qt platform theme. On a desktop Qt does not know, it picks its generic theme,
# which ignores the settings portal and stays light. The xdgdesktopportal theme
# reads dark or light, contrast and reduced motion from the portal (workspace-portal
# serves them) and opens the portal's file dialog. A theme the user chose
# (qt6ct, Kvantum) wins, from this environment or from the user manager's
# (environment.d), and then nothing is published. Logout takes ours out again.
_qt_theme_ours=0
if [ -z "${QT_QPA_PLATFORMTHEME:-}" ] \
    && ! systemctl --user show-environment 2>/dev/null | grep -q '^QT_QPA_PLATFORMTHEME='; then
    export QT_QPA_PLATFORMTHEME=xdgdesktopportal
    vars="$vars QT_QPA_PLATFORMTHEME"
    _qt_theme_ours=1
fi
# The resolved bridge path, only when the bridge is installed (above). DISPLAY is
# published separately, once the display is reserved (X11 bridge, part 2).
[ -n "${WORKSPACE_XWS_BIN:-}" ] && vars="$vars WORKSPACE_XWS_BIN"
# shellcheck disable=SC2086  # word-splitting $vars into args is intentional
systemctl --user import-environment $vars $_kb_set ORIGINAL_XDG_CURRENT_DESKTOP 2>/dev/null || true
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

# Whether this user has another graphical session, one that is not about to end.
other_desktop() {
    local id about
    for id in $(loginctl show-user "$(id -u)" -p Sessions --value 2>/dev/null); do
        [ "$id" != "${XDG_SESSION_ID:-}" ] || continue
        about="$(loginctl show-session "$id" -p Type -p Class -p State 2>/dev/null)"
        case "$about" in *Class=user*) ;; *) continue ;; esac
        case "$about" in *State=closing*) continue ;; esac
        case "$about" in *Type=wayland* | *Type=x11* | *Type=mir*) return 0 ;; esac
    done
    return 1
}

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
    systemctl --user unset-environment WORKSPACE_CORE_RELAUNCH 2>/dev/null || true
    # Only at the end of this session (not the clean-up of a previous one on the
    # way in, which runs after the publish above), and only the value this script
    # published: another desktop started later on the same user manager must not
    # inherit it.
    [ -n "${1:-}" ] || systemctl --user unset-environment ORIGINAL_XDG_CURRENT_DESKTOP 2>/dev/null || true
    # The login published it to D-Bus activation too, which has no unset: an
    # empty value is the same as none to Qt.
    if [ -z "${1:-}" ] && [ "$_qt_theme_ours" = 1 ]; then
        systemctl --user unset-environment QT_QPA_PLATFORMTHEME 2>/dev/null || true
        if command -v dbus-update-activation-environment >/dev/null 2>&1; then
            timeout 5 dbus-update-activation-environment QT_QPA_PLATFORMTHEME= 2>/dev/null || true
        fi
    fi
    systemctl --user stop workspace-session.target 2>/dev/null || true
    # On NixOS its unit needs graphical-session.target, which then outlives the session, and
    # the next one gets a portal that answers before our backend is there: no font setting.
    # Another desktop of the same user shares the portal and keeps it.
    if [ -e "${WORKSPACE_NIXOS_FILE:-/etc/NIXOS}" ] && ! other_desktop; then
        systemctl --user stop xdg-desktop-portal.service 2>/dev/null || true
    fi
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
    systemctl --user unset-environment WORKSPACE_LOGIN_SESSION 2>/dev/null || true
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
#
# The HUP comes right after the TERM, while the clean-up runs, so that ignores both.
_gave_up=""
trap 'rc=$?; trap "" INT TERM HUP; _log_session end "rc=$rc" $_gave_up; cleanup_units; exit $rc' EXIT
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
if [ -n "${WORKSPACE_XWS_BIN:-}" ]; then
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

# The login opens the password store (gnome-keyring), and the store ends after two
# minutes if nobody takes it over. GNOME does that with an autostart entry that only
# counts for GNOME. Without it, the first app that needs a saved password later than
# that asks for the login password again. Where systemd has a socket for the store, it
# stays on its own.
if [ -S "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/keyring/control" ] \
    && command -v gnome-keyring-daemon >/dev/null 2>&1 \
    && ! systemctl --user is-active --quiet gnome-keyring-daemon.socket 2>/dev/null; then
    timeout 10 gnome-keyring-daemon --start --components=secrets </dev/null >/dev/null 2>&1 &
fi

# The compositor runs in a user service outside the login scope. Give it
# this session's id for logind Lock signals after any previous session ends.
if [ -n "${XDG_SESSION_ID:-}" ]; then
    systemctl --user set-environment "WORKSPACE_LOGIN_SESSION=$XDG_SESSION_ID" 2>/dev/null || true
else
    systemctl --user unset-environment WORKSPACE_LOGIN_SESSION 2>/dev/null || true
fi

# Only a new login clears this marker. A connecting app can activate the
# socket before the wrapper sees a crash and sets WORKSPACE_CORE_RELAUNCH.
rm -f "${XDG_RUNTIME_DIR:-/run/user/$(id -u)}/workspace-compositor-started"

# A new user starts with the default look: config.default.json (the Workspace
# layout) and the Workspace theme. Only before the first run is done, and only
# while there is no config at all, an admin's /etc/xdg one included. The copy
# comes before the compositor starts because the compositor reads only the
# user config, not the in-tree default.
_marker="${XDG_STATE_HOME:-$HOME/.local/state}/workspace/first-run-done"
case "${XDG_CONFIG_HOME:-}" in
    /*) _cfg_dir="$XDG_CONFIG_HOME/workspace" ;;
    *) _cfg_dir="$HOME/.config/workspace" ;;
esac
_defaults="$_lib/config"
if [ ! -e "$_marker" ] && [ -z "${WORKSPACE_CONFIG:-}" ] && [ ! -e "$_cfg_dir/config.json" ] \
    && [ ! -e /etc/xdg/workspace/config.json ] && [ -r "$_defaults/config.default.json" ]; then
    if mkdir -p "$_cfg_dir" && cp "$_defaults/config.default.json" "$_cfg_dir/config.json"; then
        if [ -z "${WORKSPACE_THEME:-}" ] && [ ! -e "$_cfg_dir/theme.css" ] \
            && [ -r "$_defaults/themes/workspace.css" ]; then
            cp "$_defaults/themes/workspace.css" "$_cfg_dir/theme.css" \
                || echo "workspace: could not copy the default theme" >&2
        fi
    else
        echo "workspace: could not copy the default config to $_cfg_dir" >&2
    fi
fi
unset _marker _cfg_dir _defaults

# WORKSPACE_CORE_RELAUNCH=1 tells the compositor it replaces one that crashed, so
# it skips the login intro (desktop/workspace-core/src/intro.rs). Set it in the user
# manager, which the compositor's unit takes its environment from, with one
# retry. A replacement compositor must start locked.
mark_relaunch() { # $1 = 0 or 1, $2 = what a failure means
    systemctl --user set-environment "WORKSPACE_CORE_RELAUNCH=$1" 2>/dev/null && return 0
    sleep 0.2
    systemctl --user set-environment "WORKSPACE_CORE_RELAUNCH=$1" 2>/dev/null && return 0
    echo "workspace: could not set WORKSPACE_CORE_RELAUNCH=$1; $2" >&2
    return 1
}
# The user manager keeps its environment across logins, so a 1 a crashed
# session left behind must not reach this login's first start: it gets an
# explicit 0. Should that fail, clearing the value is the last resort.
mark_relaunch 0 "trying to clear it" \
    || systemctl --user unset-environment WORKSPACE_CORE_RELAUNCH 2>/dev/null \
    || echo "workspace: could not clear WORKSPACE_CORE_RELAUNCH; this session may start locked" >&2
systemctl --user start workspace-session.target || {
    echo "workspace: failed to start the session target" >&2
    exit 1
}

# Tell GDM that this login has its screen. GDM 50 otherwise waits 10 s. After an
# automatic login it then ends the boot splash by force, which switches to the first
# terminal, and GDM puts a login screen there, over this session. Older versions take
# arguments here and don't wait, and other login managers have no such name.
timeout 5 busctl --system --quiet call org.gnome.DisplayManager \
    /org/gnome/DisplayManager/Manager org.gnome.DisplayManager.Manager RegisterDisplay \
    >/dev/null 2>&1 &

# First run: show the setup wizard once, in the background.
#
# Backgrounded and display-gated on purpose. The session must come up whether or not the
# wizard runs, and the wizard needs a compositor to draw on, so it waits for the display
# socket rather than racing it. It writes its own marker when finished OR skipped, so
# this reappears only if that marker is deleted. If a session ended while the wizard
# showed a preview, it also starts to put the settings from before back.
_state="${XDG_STATE_HOME:-$HOME/.local/state}/workspace"
_setup="$_lib/workspace-setup/run-setup.sh"
if { [ ! -e "$_state/first-run-done" ] || [ -e "$_state/setup-undo.json" ]; } && [ -x "$_setup" ]; then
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
unset _state _setup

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
if [ -r "$_lib/snapshot.sh" ]; then
    . "$_lib/snapshot.sh"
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
        workspace-widgets.service workspace-widgets.path \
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
    _sd="${XDG_STATE_HOME:-$HOME/.local/state}/workspace"
    # Without an answer the user manager is gone, as in a shutdown, and that is no crash.
    if [ -n "$result" ]; then
        # The notifications daemon shows this note on the next start ("Workspace recovered
        # from a crash"). Written here, not from the unit's ExecStopPost, because
        # systemctl kill and SIGKILL bypass that.
        (umask 077 && mkdir -p "$_sd") 2>/dev/null \
            && printf 'result=%s\nstatus=%s\nwhen=%s\n' "$result" "$status" \
                "$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo unknown)" \
                2>/dev/null > "$_sd/last-crash" || true
        _log_session crash "result=$result" "status=$status"
    fi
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
        _rc=1
        [ -z "$_good" ] || { _rc=0; snapshot_restore "$_good" >&2 || _rc=$?; }
        # 2: some of the files went back, which may be enough.
        if [ "$_rc" != 1 ]; then
            _part=all
            [ "$_rc" = 0 ] || _part=some
            echo "workspace: crashed $crashes times; restored $_part files of the configuration from $(basename "$_good")" >&2
            printf 'restored=%s\nfiles=%s\nwhen=%s\n' "$(basename "$_good")" "$_part" \
                "$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo unknown)" \
                > "$_sd/last-restore" 2>/dev/null || true
        else
            echo "workspace: crashed $crashes times and could not restore a known-good configuration" >&2
        fi
    fi

    # Bound the restart storm: too many crashes in a row → give up so the
    # user lands back at the greeter instead of an invisible flapping session.
    if [ "$crashes" -ge 5 ]; then
        echo "workspace: compositor crashed $crashes times; ending the session" >&2
        _gave_up=gave_up=1
        break
    fi
    # The next start replaces a compositor that crashed: no intro over the
    # desktop the user was already using.
    mark_relaunch 1 "cannot restart safely, returning to login" || { [ -z "$result" ] || _gave_up=gave_up=1; break; }
    sleep 0.3
done
