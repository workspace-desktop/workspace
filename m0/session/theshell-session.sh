#!/usr/bin/env bash
#
# Session launcher invoked by GDM/SDDM via theshell.desktop. Sets up the session
# environment, picks the backend, then hands off to the supervisor (Core + bar +
# wallpaper).
#
# Backends (override with THESHELL_BACKEND=winit|tty):
#   winit — nested in a host compositor (development; what running this script from an
#           existing desktop's terminal gets you).
#   tty   — DRM/KMS on a bare TTY under libseat: a real login session selected in the
#           display manager. EXPERIMENTAL — see m0/RUNNING-AS-A-SESSION.md §3.

set -u

# Locate the repo's m0/ dir. $THESHELL_HOME overrides for an installed layout; otherwise
# resolve relative to this script (in-repo it lives in m0/session/).
THESHELL_HOME="${THESHELL_HOME:-$(cd "$(dirname "$0")/.." && pwd)}"

# Standard session env so child apps know they're in a Wayland session.
export XDG_SESSION_TYPE=wayland
export XDG_CURRENT_DESKTOP=Workspace
export GDK_BACKEND=wayland
export QT_QPA_PLATFORM=wayland

# Pick the backend from the environment: a display-manager login has no host compositor
# to nest in (TTY); a terminal inside an existing desktop does (winit).
if [ -z "${THESHELL_BACKEND:-}" ]; then
    if [ -n "${WAYLAND_DISPLAY:-}" ] || [ -n "${DISPLAY:-}" ]; then
        THESHELL_BACKEND=winit
    else
        THESHELL_BACKEND=tty
    fi
fi
export THESHELL_BACKEND

# A real session needs a D-Bus session bus (the Shell Bus, the portal, the polkit agent
# all live on it). Display managers normally provide one via dbus-user-session; if not,
# re-exec under dbus-run-session. The guard var makes sure this happens at most once.
# TTY-only on purpose: a nested session shares the HOST's bus (portal, notifications,
# and the dev tooling all live there) — wrapping it in a private bus would cut the
# components off from the host's services.
if [ "$THESHELL_BACKEND" = tty ] && [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ] \
    && [ -z "${THESHELL_DBUS_WRAPPED:-}" ] && command -v dbus-run-session >/dev/null 2>&1; then
    export THESHELL_DBUS_WRAPPED=1
    exec dbus-run-session -- "$0" "$@"
fi

exec "$THESHELL_HOME/dev-supervisor.sh"
