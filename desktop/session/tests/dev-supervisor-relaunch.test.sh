#!/usr/bin/env bash
# start_core from desktop/dev-supervisor.sh, cut out and run with a fake Core: the
# first start of a session tells the Core it is not a relaunch, even when the
# environment says otherwise, and the restart after a crash tells it that it is
# (WORKSPACE_CORE_RELAUNCH, which makes the Core skip the login intro).
#
#   bash desktop/session/tests/dev-supervisor-relaunch.test.sh
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
SUP="$HERE/../../dev-supervisor.sh"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

sed -n '/^start_core() {$/,/^}$/p' "$SUP" > "$T/start_core.sh"
grep -q 'CORE_PID=' "$T/start_core.sh" || fail "could not find start_core"
cat > "$T/core" <<'FAKE'
#!/bin/sh
echo "${WORKSPACE_CORE_RELAUNCH:-unset} $1" > "$OUT"
FAKE
chmod +x "$T/core"

# $1 = backend, $2.. = start_core's arguments. Prints what the fake Core saw.
run() {
    local backend=$1; shift
    rm -f "$T/out"
    WORKSPACE_CORE_RELAUNCH=1 OUT="$T/out" BACKEND="$backend" CORE_BIN="$T/core" \
        HOST_WAYLAND_DISPLAY=host HOST_DISPLAY=:0 \
        bash -c '. "$1" || exit; shift; start_core "$@"; wait' _ "$T/start_core.sh" "$@" >/dev/null
    for _ in $(seq 1 50); do [ -s "$T/out" ] && break; sleep 0.05; done
    cat "$T/out"
}

for backend in tty winit; do
    want_flag=--$backend
    [ "$(run "$backend")" = "0 $want_flag" ] \
        || fail "$backend: the first start passed a relaunch through: $(run "$backend")"
    [ "$(run "$backend" 1)" = "1 $want_flag" ] \
        || fail "$backend: a relaunch was not marked: $(run "$backend" 1)"
done

# The crash path is the one that says so.
grep -q '^        start_core 1$' "$SUP" || fail "the restart after a crash does not call start_core 1"
[ "$(grep -c '^start_core$' "$SUP")" = 1 ] || fail "the session's first start_core is not a plain first start"

echo "dev-supervisor-relaunch: all checks passed"
