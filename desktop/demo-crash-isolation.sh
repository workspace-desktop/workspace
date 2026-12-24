#!/usr/bin/env bash
#
# Shows that the parts are separate programs: killing the bar
# leaves the compositor and a running app untouched, and a relaunched bar
# re-reads GetSnapshot and shows the correct (persisted) state.
#
# Run on a Wayland/X11 desktop session (needs the nested winit window):
#   ./demo-crash-isolation.sh
#
# It builds the Core, starts it, opens a test app, sets a non-default workspace,
# starts the bar, kills the bar, then checks isolation + late-join reconnect.

set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
SOCK="${WORKSPACE_WAYLAND_DISPLAY:-wayland-1}"
LAYER_LIB="$(for c in /usr/lib/libgtk4-layer-shell.so.0 \
                       /usr/lib/x86_64-linux-gnu/libgtk4-layer-shell.so.0; do
    [ -e "$c" ] && { echo "$c"; break; }; done)"
client_env=(WAYLAND_DISPLAY="$SOCK" GDK_BACKEND=wayland GSK_RENDERER=gl)
[ -n "$LAYER_LIB" ] && client_env+=(LD_PRELOAD="$LAYER_LIB")

CORE_PID=""; APP_PID=""
# Find a gjs PID by a marker in its command line (safe; never uses pkill -f).
gjs_pid() { for p in $(pgrep -x gjs 2>/dev/null); do
    tr '\0' ' ' < "/proc/$p/cmdline" 2>/dev/null | grep -q "$1" && { echo "$p"; return; }
done; }
cleanup() {
    [ -n "$APP_PID" ] && kill "$APP_PID" 2>/dev/null
    b=$(gjs_pid workspace-bar); [ -n "$b" ] && kill -9 "$b" 2>/dev/null
    [ -n "$CORE_PID" ] && kill "$CORE_PID" 2>/dev/null
}
trap cleanup EXIT INT TERM

echo "==> building the Core"
( cd "$HERE/workspace-core" && cargo build -q ) || exit 1

# Mutating bus methods (the `Activate` below) are authorized against the caller's
# /proc identity (desktop/workspace-core/src/authz.rs): shell components pass by default;
# this demo's busctl probes pass by opting busctl in as a dev caller. The Core
# reads this at startup, so export it BEFORE launching.
busctl_path="$(command -v busctl)" || { echo "FAIL: busctl is required for this demo" >&2; exit 1; }
export WORKSPACE_BUS_AUTHZ_EXTRA="$busctl_path"

echo "==> starting the Core (socket $SOCK)"
( cd "$HERE/workspace-core" && exec ./target/debug/workspace-core --winit ) >/tmp/workspace-core.log 2>&1 &
CORE_PID=$!
for _ in $(seq 1 50); do busctl --user status org.workspacedesktop.Core >/dev/null 2>&1 && break; sleep 0.2; done
busctl --user status org.workspacedesktop.Core >/dev/null 2>&1 || {
    echo "FAIL: the Core's bus name never appeared (see /tmp/workspace-core.log)"; exit 1; }

echo "==> opening a persistent test app"
cat >/tmp/workspace-test-app.js <<'JS'
import Gtk from 'gi://Gtk?version=4.0'; import system from 'system';
const app = new Gtk.Application({ application_id: 'org.workspacedesktop.TestApp' });
app.connect('activate', () => { const w = new Gtk.ApplicationWindow({ application: app });
  w.set_default_size(500,300); w.set_child(new Gtk.Label({label:'I survive the bar dying.'})); w.present(); });
app.run([system.programInvocationName, ...system.programArgs]);
JS
env "${client_env[@]}" gjs -m /tmp/workspace-test-app.js >/dev/null 2>&1 &
APP_PID=$!
sleep 1.5

echo "==> setting workspace to 2 (non-default state to recover on late-join)"
busctl --user call org.workspacedesktop.Core /org/workspacedesktop/Workspaces \
    org.workspacedesktop.Workspaces1 Activate u 2 >/dev/null
before=$(busctl --user call org.workspacedesktop.Core /org/workspacedesktop/Core org.workspacedesktop.Core1 GetSnapshot)
echo "    snapshot before: $before"

echo "==> starting the bar, then KILL -9 it"
env "${client_env[@]}" gjs -m "$HERE/workspace-bar/bar.js" >/dev/null 2>&1 &
sleep 2
bar_pid="$(gjs_pid workspace-bar)"
[ -n "$bar_pid" ] || { echo "FAIL: the bar did not start"; exit 1; }
kill -9 "$bar_pid"; sleep 1

ok=1
kill -0 "$CORE_PID" 2>/dev/null && echo "    [PASS] Core survived"        || { echo "    [FAIL] Core died"; ok=0; }
kill -0 "$APP_PID"  2>/dev/null && echo "    [PASS] test app survived"    || { echo "    [FAIL] app died";  ok=0; }

echo "==> relaunching the bar (late-join reconnect)"
env "${client_env[@]}" gjs -m "$HERE/workspace-bar/bar.js" >/dev/null 2>&1 &
sleep 2
after=$(busctl --user call org.workspacedesktop.Core /org/workspacedesktop/Core org.workspacedesktop.Core1 GetSnapshot)
echo "    snapshot after:  $after"
case "$after" in *'"active_workspace" u 2'*) echo "    [PASS] state persisted (active_workspace=2)";;
                 *) echo "    [FAIL] state not persisted"; ok=0;; esac

[ "$ok" = 1 ] && echo "==> crash isolation: PASS" || echo "==> crash isolation: FAIL"
exit $(( ok == 1 ? 0 : 1 ))
