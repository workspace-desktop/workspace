#!/usr/bin/env bash
# authz.js end to end: a real gjs process running <root>/workspace-bar/bar.js is a
# shell caller; the same script at another path, a script that smuggles the
# allowlisted path later in argv, and a non-gjs caller are not.
#
# Runs under a PRIVATE session bus. Never against the user's: the harness owns
# a bus name and a stray call could reach a live daemon.
#
#   bash workspace-notifications/tests/authz.test.sh
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
if [ "${AUTHZ_TEST_INNER:-}" != 1 ]; then
    # GIO_USE_VFS=local: keep the private bus from activating gvfs for a stat.
    exec env AUTHZ_TEST_INNER=1 GIO_USE_VFS=local dbus-run-session -- bash "$0"
fi

ROOT="$(mktemp -d)"
trap 'kill $HARNESS 2>/dev/null || true; wait $HARNESS 2>/dev/null || true; rm -rf "$ROOT"' EXIT
mkdir -p "$ROOT/workspace-bar" "$ROOT/workspace-launcher" "$ROOT/workspace-search" "$ROOT/other" "$ROOT/via-link"
cp "$HERE/authz-caller.js" "$ROOT/workspace-bar/bar.js"
cp "$HERE/authz-caller.js" "$ROOT/other/evil.js"
cp "$HERE/authz-caller.js" "$ROOT/workspace-launcher/launcher.js"
cp "$HERE/authz-caller.js" "$ROOT/workspace-search/run-action.js"
cp "$HERE/authz-caller.js" "$ROOT/workspace-search/session.js"
ln -s "$ROOT/workspace-bar" "$ROOT/via-link/workspace-bar"

WORKSPACE_ROOT="$ROOT" gjs -m "$HERE/authz-harness.js" &
HARNESS=$!
gdbus wait --session --timeout 10 org.workspacedesktop.NotificationsAuthzTest

fail=0
check() { # <label> <expected-prefix> <actual>
    if [[ "$3" == "$2"* ]]; then echo "ok   $1 -> $3"; else echo "FAIL $1: expected $2*, got $3"; fail=1; fi
}
check "shell script by absolute path"      allowed "$(gjs -m "$ROOT/workspace-bar/bar.js")"
check "shell script by relative path"      allowed "$(cd "$ROOT/workspace-bar" && gjs -m bar.js)"
check "shell script through a symlinked root" allowed "$(gjs -m "$ROOT/via-link/workspace-bar/bar.js")"
check "the launcher"                       allowed "$(gjs -m "$ROOT/workspace-launcher/launcher.js")"
check "the overview's search action"       allowed "$(gjs -m "$ROOT/workspace-search/run-action.js")"
check "another file of the search"         denied  "$(gjs -m "$ROOT/workspace-search/session.js")"
check "same script at another path"        denied  "$(gjs -m "$ROOT/other/evil.js")"
check "allowlisted path smuggled after the real script" denied "$(gjs -m "$ROOT/other/evil.js" -m "$ROOT/workspace-bar/bar.js")"
# busctl prints the error NAME's short form, not our message.
check "non-gjs caller (busctl)" "Call failed: Access denied" \
    "$(busctl --user call org.workspacedesktop.NotificationsAuthzTest /test org.workspacedesktop.AuthzTest Probe 2>&1 || true)"
[ "$fail" = 0 ] && echo "authz.test.sh: all passed"
exit $fail
