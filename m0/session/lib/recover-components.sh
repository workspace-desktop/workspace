#!/usr/bin/env bash
# Give a shell component that hit its start limit another try.
#
# A component that crashes 6 times in 30 s — a theme the bar cannot parse, an
# extension that dies at startup faster than the fault ledger can quarantine
# it — hits its StartLimitBurst and systemd stops restarting it: for the rest of
# the session, silently, with nothing else ever issuing a start (only a
# compositor relaunch did). workspace-recover.timer runs this every 30 s while
# the session is up: any component sitting in start-limit-hit is reset and
# started once more. Flapping stays bounded — by this cadence, and by the
# components' own guards (the bar's ledger converges on the culprit extension).
set -u
for u in workspace-bar.service workspace-wallpaper.service \
         workspace-notifications.service workspace-xwayland.service; do
    result="$(systemctl --user show -p Result --value "$u" 2>/dev/null)"
    if [ "$result" = start-limit-hit ]; then
        echo "[recover] $u hit its start limit; giving it another try"
        systemctl --user reset-failed "$u" 2>/dev/null || true
        systemctl --user start "$u" 2>/dev/null || true
    fi
done
