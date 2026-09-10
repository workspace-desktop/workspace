#!/usr/bin/env bash
# recover-components.sh against a fake systemctl: only the unit sitting in
# start-limit-hit is reset and started; a failed-for-another-reason unit, a
# healthy one, and a start-limited unit whose command cannot run (exit 127 —
# the optional Xwayland bridge on a machine without it) are left alone.
#
#   bash m0/session/tests/recover-components.test.sh
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
mkdir -p "$T/bin"
cat > "$T/bin/systemctl" <<'FAKE'
#!/usr/bin/env bash
# `show -p Result --value <unit>` answers from RESULTS; everything else is recorded.
echo "$*" >> "$CALLS"
if [ "$1" = --user ] && [ "$2" = is-active ]; then
    exit 0 # the compositor is up
fi
if [ "$1" = --user ] && [ "$2" = show ]; then
    unit="${@: -1}"
    case "$4:$unit" in
        Result:workspace-bar.service) echo start-limit-hit ;;
        Result:workspace-wallpaper.service) echo exit-code ;;
        Result:workspace-xwayland.service) echo start-limit-hit ;;
        Result:*) echo success ;;
        ExecMainStatus:workspace-xwayland.service) echo 127 ;;
        ExecMainStatus:*) echo 1 ;;
    esac
fi
exit 0
FAKE
chmod +x "$T/bin/systemctl"
export CALLS="$T/calls"; : > "$CALLS"
PATH="$T/bin:$PATH" bash "$HERE/../lib/recover-components.sh" > "$T/out"

fail=0
check() { if grep -q -- "$2" "$3"; then echo "ok   $1"; else echo "FAIL $1: expected '$2' in $3:"; cat "$3"; fail=1; fi; }
nocheck() { if grep -q -- "$2" "$3"; then echo "FAIL $1: found '$2' in $3:"; cat "$3"; fail=1; else echo "ok   $1"; fi; }
check   "the start-limited bar is reset"      "--user reset-failed workspace-bar.service" "$CALLS"
check   "the start-limited bar is started"    "--user start workspace-bar.service" "$CALLS"
check   "and it is said"                      "workspace-bar.service hit its start limit" "$T/out"
nocheck "a unit failed for another reason is left alone" "start workspace-wallpaper.service" "$CALLS"
nocheck "a healthy unit is left alone"        "start workspace-notifications.service" "$CALLS"
nocheck "reset-failed only for the limited one" "reset-failed workspace-wallpaper" "$CALLS"
nocheck "a command that cannot run is not retried" "start workspace-xwayland.service" "$CALLS"
nocheck "nor reset"                           "reset-failed workspace-xwayland" "$CALLS"
nocheck "a healthy unit is not reset either"  "reset-failed workspace-notifications" "$CALLS"
[ "$fail" = 0 ] && echo "recover-components.test.sh: all passed"
exit $fail
