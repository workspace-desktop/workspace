#!/usr/bin/env bash
# Launch workspace-portal, the shell's xdg-desktop-portal backend.
#
# Headless: it owns a session-bus name and brokers portal requests over the private control
# fd the Core passes it (fd 3) — no Wayland/GTK. The Core spawns it (so it inherits that fd);
# don't run it standalone. Inherits the ambient DBUS_SESSION_BUS_ADDRESS + WORKSPACE_CONTROL_FD.
set -euo pipefail

exec gjs -m "$(dirname "$(readlink -f "$0")")/portal.js" "$@"
