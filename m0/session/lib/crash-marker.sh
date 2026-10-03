#!/usr/bin/env bash
# ExecStopPost for workspace-compositor.service. Drops a crash breadcrumb ONLY
# when the compositor exited uncleanly (systemd sets $SERVICE_RESULT). A clean
# "Exit Workspace" (code 42 → SuccessExitStatus → result "success") writes
# nothing. The notifications daemon reads this on its next start to show the
# "Workspace recovered from a crash" notice, then deletes it.
set -u
state_dir="${XDG_STATE_HOME:-$HOME/.local/state}/workspace"
(umask 077 && mkdir -p "$state_dir") 2>/dev/null || exit 0
case "${SERVICE_RESULT:-success}" in
    success) exit 0 ;;  # clean stop — no marker
esac
# A crash. Record what happened + when, for the notice and its "Open logs".
{
    echo "result=${SERVICE_RESULT:-unknown}"
    echo "code=${EXIT_CODE:-?}"
    echo "status=${EXIT_STATUS:-?}"
    echo "when=$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo unknown)"
} > "$state_dir/last-crash" 2>/dev/null || true
exit 0
