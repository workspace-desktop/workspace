#!/usr/bin/env bash
#
# Session launcher invoked by GDM/SDDM via workspace-checkout.desktop. Sets up the session
# environment, picks the backend, then hands off to the supervisor (Core + bar +
# wallpaper).
#
# Backends (override with WORKSPACE_BACKEND=winit|tty):
#   winit — nested in a host compositor (development; what running this script from an
#           existing desktop's terminal gets you).
#   tty   — DRM/KMS on a bare TTY under libseat: a real login session selected in the
#           display manager. See desktop/RUNNING-AS-A-SESSION.md.

set -u

# Locate the repo's desktop/ dir. $WORKSPACE_HOME overrides for an installed layout; otherwise
# resolve relative to this script (in-repo it lives in desktop/session/).
WORKSPACE_HOME="${WORKSPACE_HOME:-$(cd "$(dirname "$0")/.." && pwd)}"

# Standard session env so child apps know they're in a Wayland session.
export XDG_SESSION_TYPE=wayland
export XDG_CURRENT_DESKTOP=Workspace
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
# Qt's generic theme ignores the settings portal and stays light; this one reads
# dark or light from it. A theme the user set (qt6ct, Kvantum) wins.
export QT_QPA_PLATFORMTHEME="${QT_QPA_PLATFORMTHEME:-xdgdesktopportal}"

# Keyboard layout: workspace-core reads XKB_DEFAULT_* (falling back to hardcoded "us").
# Seed them from the system configuration so the session types what the user expects
# on a bare TTY (where nothing else sets them). Layout and variant are guarded
# independently: an explicitly supplied value for either is never overwritten.
if { [ -z "${XKB_DEFAULT_LAYOUT:-}" ] || [ -z "${XKB_DEFAULT_VARIANT:-}" ]; } \
    && command -v localectl >/dev/null 2>&1; then
    _localectl_status="$(localectl status 2>/dev/null)"
    _xkb_layout="$(printf '%s\n' "$_localectl_status" | sed -n 's/.*X11 Layout:\s*//p' | tr -d ' ')"
    _xkb_variant="$(printf '%s\n' "$_localectl_status" | sed -n 's/.*X11 Variant:\s*//p' | tr -d ' ')"
    if [ -z "${XKB_DEFAULT_LAYOUT:-}" ] && [ -n "$_xkb_layout" ]; then
        export XKB_DEFAULT_LAYOUT="$_xkb_layout"
    fi
    if [ -z "${XKB_DEFAULT_VARIANT:-}" ] && [ -n "$_xkb_variant" ]; then
        export XKB_DEFAULT_VARIANT="$_xkb_variant"
    fi
    unset _localectl_status _xkb_layout _xkb_variant
fi

# Snap apps: their .desktop files and icons live under /var/lib/snapd/desktop. A
# login shell gets that folder into XDG_DATA_DIRS from /etc/profile.d; a display
# manager that starts this script without one does not. Added at the end, only
# when snapd is installed.
_snap_desktop="${WORKSPACE_SNAP_DESKTOP_DIR:-/var/lib/snapd/desktop}"
if [ -d "$_snap_desktop" ]; then
    _dirs="${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
    case ":$_dirs:" in
        *":$_snap_desktop:"* | *":$_snap_desktop/:"*) ;;
        *) export XDG_DATA_DIRS="$_dirs:$_snap_desktop" ;;
    esac
    unset _dirs
fi
unset _snap_desktop

# Pick the backend from the environment: a display-manager login has no host compositor
# to nest in (TTY); a terminal inside an existing desktop does (winit).
if [ -z "${WORKSPACE_BACKEND:-}" ]; then
    if [ -n "${WAYLAND_DISPLAY:-}" ] || [ -n "${DISPLAY:-}" ]; then
        WORKSPACE_BACKEND=winit
    else
        WORKSPACE_BACKEND=tty
    fi
fi
export WORKSPACE_BACKEND

# A real session needs a D-Bus session bus (the Shell Bus, the portal, the polkit agent
# all live on it). Display managers normally provide one via dbus-user-session; if not,
# re-exec under dbus-run-session. The guard var makes sure this happens at most once.
# TTY-only on purpose: a nested session shares the HOST's bus (portal, notifications,
# and the dev tooling all live there) — wrapping it in a private bus would cut the
# components off from the host's services.
if [ "$WORKSPACE_BACKEND" = tty ] && [ -z "${DBUS_SESSION_BUS_ADDRESS:-}" ] \
    && [ -z "${WORKSPACE_DBUS_WRAPPED:-}" ] && command -v dbus-run-session >/dev/null 2>&1; then
    export WORKSPACE_DBUS_WRAPPED=1
    exec dbus-run-session -- "$0" "$@"
fi

exec "$WORKSPACE_HOME/dev-supervisor.sh"
