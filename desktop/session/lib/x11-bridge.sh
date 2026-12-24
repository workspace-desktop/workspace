#!/usr/bin/env bash
# The X11 bridge's display :12, held by the user manager.
#
#   check      ExecStartPre of workspace-x11.socket: refuse to bind :12 when it is unsafe
#   publish    ExecStartPost of workspace-x11.socket: DISPLAY=:12 into the session env
#   unpublish  ExecStopPost of workspace-x11.socket: DISPLAY out of the session env
#   run        ExecStart of workspace-xwayland.service: satellite on the held sockets
#
# Why the user manager holds the sockets: X11 abstract sockets (@/tmp/.X11-unix/X12)
# are shared by every user in the network namespace, and libxcb tries them first. If
# another local user binds :12 before we do, Xwayland still starts on the sockets it
# can get, and this user's X11 clients connect to the other user's server. systemd
# binds both :12 sockets before DISPLAY is published and keeps them for the session.
# Satellite receives them with -listenfd (0.7 or newer) and binds nothing itself.
#
# The display number is fixed. It also appears in workspace-x11.socket (ListenStream=)
# and in workspace-systemd-session.sh; change all three together.
set -u
DISPLAY_NUM=12

log() { echo "[x11-bridge] $*" >&2; }

# The satellite binary the session wrapper resolved; PATH lookup is the fallback.
satellite() {
    local bin="${WORKSPACE_XWS_BIN:-}"
    [ -n "$bin" ] || bin="$(command -v xwayland-satellite 2>/dev/null)" || return 1
    [ -n "$bin" ] && [ -x "$bin" ] || return 1
    printf '%s\n' "$bin"
}

# Take DISPLAY out of the session environment again. The D-Bus activation
# environment has no unset; an empty DISPLAY makes X11 clients fail to open a
# display, the same as no DISPLAY.
unpublish() {
    systemctl --user unset-environment DISPLAY 2>/dev/null || true
    if command -v dbus-update-activation-environment >/dev/null 2>&1; then
        timeout 5 dbus-update-activation-environment "DISPLAY=" 2>/dev/null || true
    fi
}

# A failed check. systemd skips ExecStopPost when ExecStartPre fails, and a
# session wrapper from an older install has already published DISPLAY=:12, so
# take it back here.
refuse() {
    log "$*"
    unpublish
    exit 1
}

case "${1:-}" in
check)
    bin="$(satellite)" || refuse "xwayland-satellite is not installed; no X11 bridge"
    # /tmp/.X11-unix has to be the root-owned sticky directory every distro creates.
    # A missing one would be created by systemd as ours (and lock other users' X
    # servers out); one owned by another user lets that user replace our socket.
    dir=/tmp/.X11-unix
    if [ ! -d "$dir" ] || [ -L "$dir" ] || [ ! -k "$dir" ] \
        || [ "$(stat -c %u "$dir" 2>/dev/null)" != 0 ]; then
        refuse "$dir is missing or not a root-owned sticky directory; not binding :$DISPLAY_NUM"
    fi
    # Satellite starts Xwayland from PATH. Without it the bridge could only crash
    # and restart for the whole session.
    if ! command -v Xwayland >/dev/null 2>&1; then
        refuse "Xwayland is not installed; no X11 bridge"
    fi
    # Satellite 0.7 and newer exit 0 here without starting anything. Older releases
    # reject a second argument and exit with a panic, also without starting anything.
    # This runs before the compositor starts, so a probe that ignores SIGTERM is
    # killed 2 s later rather than holding up the login.
    if ! timeout --kill-after=2 5 "$bin" ":$DISPLAY_NUM" --test-listenfd-support </dev/null >/dev/null 2>&1; then
        refuse "$bin does not support -listenfd (needs xwayland-satellite 0.7 or newer); no X11 bridge"
    fi
    ;;
publish)
    systemctl --user set-environment "DISPLAY=:$DISPLAY_NUM" || exit 1
    if command -v dbus-update-activation-environment >/dev/null 2>&1; then
        timeout 5 dbus-update-activation-environment "DISPLAY=:$DISPLAY_NUM" 2>/dev/null || true
    fi
    ;;
unpublish)
    # The sockets are closed now, so :12 is free for anyone to bind. Processes that
    # start from here on must not be told to connect to it.
    unpublish
    ;;
run)
    # 127 stops the unit's restarts (RestartPreventExitStatus=) and recover-components.sh
    # retries: a bridge that is not installed cannot come up.
    bin="$(satellite)" || { log "xwayland-satellite is not installed"; exit 127; }
    # Never fall back to letting Xwayland bind :12 itself: that is the hijackable path.
    if [ "${LISTEN_PID:-}" != "$$" ] || [ "${LISTEN_FDS:-}" != 2 ]; then
        log "started without the two :$DISPLAY_NUM sockets from workspace-x11.socket; not starting"
        exit 1
    fi
    unset LISTEN_PID LISTEN_FDS LISTEN_FDNAMES
    # fd 3 is the abstract socket, fd 4 the path socket (ListenStream= order).
    exec "$bin" ":$DISPLAY_NUM" -listenfd 3 -listenfd 4
    ;;
*)
    echo "usage: $0 check|publish|unpublish|run" >&2
    exit 2
    ;;
esac
