#!/usr/bin/env bash
# A fake systemctl reports the state of the shell components and the
# screencast backend. Check which units the recovery timer starts.
#
#   bash desktop/session/tests/recover-components.test.sh
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
mkdir -p "$T/bin"
cat > "$T/bin/systemctl" <<'FAKE'
#!/usr/bin/env bash
echo "$*" >> "$CALLS"
if [ "$1" = --user ] && [ "$2" = is-active ]; then
    case "$4" in
        workspace-compositor.service) exit "${CORE_RC:-0}" ;;
        xdg-desktop-portal.service) exit "${FRONT_RC:-0}" ;;
    esac
fi
if [ "$1" = --user ] && [ "$2" = show ]; then
    unit="${@: -1}"
    if [ "$unit" = xdg-desktop-portal-wlr.service ]; then
        echo "LoadState=${LOAD:-loaded}"
        echo "ActiveState=${BACKEND:-active}"
        echo "Result=${RESULT:-success}"
        exit 0
    fi
    case "$4:$unit" in
        Result:workspace-bar.service) echo start-limit-hit ;;
        Result:workspace-wallpaper.service) echo exit-code ;;
        Result:workspace-xwayland.service) echo start-limit-hit ;;
        ActiveState:workspace-widgets.path) echo "${WIDGETS:-active}" ;;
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
portal=xdg-desktop-portal-wlr.service
nocheck "a running share is left alone" "start.*$portal" "$CALLS"
recover() {
    : > "$CALLS"
    env PATH="$T/bin:$PATH" "$@" bash "$HERE/../lib/recover-components.sh" > "$T/out"
}
nocheck "a watching widgets unit is left alone" "workspace-widgets.path\$" <(grep -v show "$CALLS")
recover WIDGETS=failed
check "a widgets unit that gave up watches again" "--user start workspace-widgets.path" "$CALLS"
recover BACKEND=inactive
check "the backend starts again after a clean exit" "start --no-block $portal" "$CALLS"
nocheck "a clean exit keeps its restart budget" "reset-failed $portal" "$CALLS"
recover BACKEND=failed RESULT=start-limit-hit
check "a start-limited backend gets another try" "reset-failed $portal" "$CALLS"
check "the backend starts after the reset" "start --no-block $portal" "$CALLS"
recover BACKEND=failed RESULT=exit-code
nocheck "an unrelated backend failure keeps its restart policy" "start.*$portal" "$CALLS"
for condition in LOAD=not-found LOAD=masked BACKEND=activating BACKEND=deactivating FRONT_RC=3 CORE_RC=3; do
    recover BACKEND=inactive "$condition"
    nocheck "skip backend recovery with $condition" "start.*$portal" "$CALLS"
done
# Apps must not inherit the memory.pressure file of the unit that starts them. A restart
# removes it, and GLib in the app then uses a whole processor core.
for unit in $(grep -l '^Environment=WORKSPACE_APP_SLICE=1$' "$HERE"/../systemd/*.service); do
    check "$(basename "$unit") keeps its memory file to itself" '^MemoryPressureWatch=skip$' "$unit"
done
[ "$fail" = 0 ] && echo "recover-components.test.sh: all passed"
exit $fail
