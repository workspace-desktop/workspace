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
export QT_QPA_PLATFORM=wayland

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
XKB_DEFAULT_LAYOUT XKB_DEFAULT_VARIANT XDG_RUNTIME_DIR WAYLAND_DISPLAY"
# shellcheck disable=SC2086
systemctl --user import-environment $vars 2>/dev/null || true
if command -v dbus-update-activation-environment >/dev/null 2>&1; then
    dbus-update-activation-environment --systemd $vars 2>/dev/null || true
fi

# Start the session and block until it exits (logout / Exit Workspace). --wait
# keeps this script — and thus the DM's session — alive for the target's life.
exec systemctl --user start --wait workspace-session.target
