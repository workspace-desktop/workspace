#!/usr/bin/env bash
#
# Session launcher invoked by GDM/SDDM via theshell.desktop. Sets up the session
# environment, then hands off to the supervisor (Core + bar + launcher).
#
# STATUS: the-core has only the nested --winit backend (no DRM/KMS), so it cannot yet
# drive a real login session. When launched by a display manager — where no host
# compositor exists — this fails fast with a clear pointer instead of an opaque winit
# error. See m0/RUNNING-AS-A-SESSION.md §3. Once the DRM/udev backend lands, drop the
# guard below and point the supervisor at that backend.

set -u

# Locate the repo's m0/ dir. $THESHELL_HOME overrides for an installed layout; otherwise
# resolve relative to this script (in-repo it lives in m0/session/).
THESHELL_HOME="${THESHELL_HOME:-$(cd "$(dirname "$0")/.." && pwd)}"

# Standard session env so child apps know they're in a Wayland session.
export XDG_SESSION_TYPE=wayland
export XDG_CURRENT_DESKTOP=Workspace
export GDK_BACKEND=wayland
export QT_QPA_PLATFORM=wayland

# A real login session has no host compositor to nest in. Until the-core has a DRM
# backend, refuse clearly rather than failing opaquely inside winit.
if [ -z "${WAYLAND_DISPLAY:-}" ] && [ -z "${DISPLAY:-}" ]; then
    echo "theshell-session: the-core has no DRM/KMS backend yet, so it cannot run as a" >&2
    echo "  standalone login session. Run it nested instead — see RUNNING-AS-A-SESSION.md." >&2
    exit 1
fi

# Nested (a host compositor is present): hand off to the supervisor.
exec "$THESHELL_HOME/dev-supervisor.sh"
