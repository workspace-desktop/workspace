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
# Nothing to recover while the compositor is down (logout, a relaunch in
# progress): starting a component then would pull the compositor up through
# its Requires= from the wrong place.
systemctl --user is-active --quiet workspace-compositor.service 2>/dev/null || exit 0

# xdpw can exit cleanly when its Wayland connection closes. Restart=on-failure
# misses that case, and the desktop portal keeps reporting zero sources.
# Leave an absent or masked backend alone. Never restart a running share.
portal=xdg-desktop-portal-wlr.service
state="$(systemctl --user show -p LoadState -p ActiveState -p Result "$portal" 2>/dev/null)"
if [[ $state == *LoadState=loaded* ]] &&
   [[ $state == *ActiveState=inactive* || ( $state == *ActiveState=failed* && $state == *Result=start-limit-hit* ) ]] &&
   systemctl --user is-active --quiet xdg-desktop-portal.service 2>/dev/null; then
    if [[ $state == *Result=start-limit-hit* ]]; then
        systemctl --user reset-failed "$portal" 2>/dev/null || true
    fi
    systemctl --user start --no-block "$portal" || true
fi

for u in workspace-bar.service workspace-wallpaper.service \
         workspace-notifications.service workspace-widgets.service \
         workspace-xwayland.service; do
    result="$(systemctl --user show -p Result --value "$u" 2>/dev/null)"
    [ "$result" = start-limit-hit ] || continue
    # A command that could not be run at all (127: not found, 126: not
    # executable) will not run next time either: the Xwayland bridge is optional
    # and a Wayland-only machine has no xwayland-satellite — retrying it every
    # 30 s would be a burst of failed launches and log lines for the whole
    # session. Leave those alone; a crash (any other status) gets its retry.
    status="$(systemctl --user show -p ExecMainStatus --value "$u" 2>/dev/null)"
    if [ "$status" = 127 ] || [ "$status" = 126 ]; then
        continue
    fi
    echo "[recover] $u hit its start limit; giving it another try"
    systemctl --user reset-failed "$u" 2>/dev/null || true
    systemctl --user start "$u" 2>/dev/null || true
done
# The unit that waits for the first widget gives up together with the widgets.
if [ "$(systemctl --user show -p ActiveState --value workspace-widgets.path 2>/dev/null)" = failed ]; then
    echo "[recover] workspace-widgets.path gave up; it watches again"
    systemctl --user reset-failed workspace-widgets.path 2>/dev/null || true
    systemctl --user start workspace-widgets.path 2>/dev/null || true
fi
