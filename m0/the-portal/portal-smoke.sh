#!/usr/bin/env bash
# End-to-end smoke for the-portal (S3 screenshot consent). Runs the Core (which spawns
# the-portal resident), then drives an app-style org.freedesktop.impl.portal.Screenshot
# request through the consent modal, checking both the allow and deny outcomes.
#
# NOTE: run on the REAL session bus, NOT under `dbus-run-session` — a bare bus has no
# a11y/settings services, so the spawned GTK consent dialog hangs at startup.
#
# The (real, claimed) modal is auto-decided via the-prompt's THESHELL_PROMPT_AUTO hook. That
# hook BYPASSES consent, so the Core strips it from the child unless the Core is launched with
# THESHELL_DEV_PROMPT_AUTO — which this smoke sets. In production neither is set.
set -u
M0="$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)"
CORE="$M0/the-core/target/debug/the-core"
export THESHELL_PROMPT="$M0/the-prompt/run-prompt.sh" THESHELL_PORTAL="$M0/the-portal/run-portal.sh"
export THESHELL_DEV_PROMPT_AUTO=1
LOG="$(mktemp -t portal-smoke.XXXXXX.log)"
CALL=(busctl --user call org.freedesktop.impl.portal.desktop.theshell /org/freedesktop/portal/desktop
      org.freedesktop.impl.portal.Screenshot Screenshot 'ossa{sv}' /org/x app.example "" 0)

run() { # $1 = THESHELL_PROMPT_AUTO value, $2 = label
    WAYLAND_DISPLAY=wayland-0 DISPLAY=:0 THESHELL_PROMPT_AUTO="$1" setsid "$CORE" --winit >"$LOG" 2>&1 &
    local cp=$!
    for _ in $(seq 1 60); do grep -q "the-core is up" "$LOG" && break; sleep 0.2; done
    sleep 1.5
    echo "[$2] $(timeout 16 "${CALL[@]}" 2>&1)"
    kill -KILL -- -"$cp" 2>/dev/null; sleep 0.3
}

run confirm "ALLOW  (expect: response 0 + file:// uri)"
run cancel  "DENY   (expect: response 1, no uri)"
rm -f "$LOG"
echo done
