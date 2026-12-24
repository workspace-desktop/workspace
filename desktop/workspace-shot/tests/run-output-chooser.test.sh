#!/usr/bin/env bash
# Tests desktop/workspace-shot/run-output-chooser.sh: gtk4-layer-shell is preloaded once and
# first, the caller's other preloads stay in order, and the wrapper never exits 127
# (xdpw reads 127 as "no chooser" and falls back to slurp). PATH holds only fakes and
# the few tools the wrapper needs, so no real gjs, bus or display is involved.
#   bash desktop/workspace-shot/tests/run-output-chooser.test.sh
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
SCRIPT="$HERE/../run-output-chooser.sh"

FAILS=0
fail() { echo "FAIL: $*" >&2; FAILS=$((FAILS + 1)); }
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

BASH_BIN="$(command -v bash)"
mkdir -p "$TMP/bin"
for tool in awk tr grep paste dirname readlink; do
    ln -s "$(command -v "$tool")" "$TMP/bin/$tool"
done
# ldconfig -p as the fake reports it: the library at $LIB_PATH, or nothing.
printf '#!/bin/sh\n[ -n "${LIB_PATH:-}" ] && printf "\\tlibgtk4-layer-shell.so.0 (libc6,x86-64) => %%s\\n" "$LIB_PATH"\nexit 0\n' \
    >"$TMP/bin/ldconfig"
# The fake gjs reports the preload it was started with.
printf '#!/bin/sh\necho "LD_PRELOAD=${LD_PRELOAD-unset}"\n' >"$TMP/bin/gjs"
chmod +x "$TMP/bin/ldconfig" "$TMP/bin/gjs"

run() { # extra env assignments...: prints what the fake gjs printed
    env -i PATH="$TMP/bin" "$@" "$BASH_BIN" "$SCRIPT" 2>"$TMP/stderr"
}

[ "$(run LIB_PATH=/opt/l/libgtk4-layer-shell.so.0)" = "LD_PRELOAD=/opt/l/libgtk4-layer-shell.so.0" ] \
    || fail "the library found by ldconfig was not preloaded"
[ "$(run)" = "LD_PRELOAD=libgtk4-layer-shell.so.0" ] \
    || fail "without ldconfig's answer the soname was not preloaded"
got="$(run LIB_PATH=/opt/l/libgtk4-layer-shell.so.0 \
    LD_PRELOAD="libgtk4-layer-shell.so.0:/x/libfoo.so /y/libbar.so")"
[ "$got" = "LD_PRELOAD=/opt/l/libgtk4-layer-shell.so.0:/x/libfoo.so:/y/libbar.so" ] \
    || fail "the session's copy was not replaced by one copy first ($got)"
got="$(run LIB_PATH=/opt/l/libgtk4-layer-shell.so.0 LD_PRELOAD="/x/libfoo.so:/usr/lib/libgtk4-layer-shell.so.0")"
[ "$got" = "LD_PRELOAD=/opt/l/libgtk4-layer-shell.so.0:/x/libfoo.so" ] \
    || fail "a copy later in the list was not dropped ($got)"

# gjs missing: declined (exit 0, nothing on stdout), never 127.
rm "$TMP/bin/gjs"
out="$(run)"; rc=$?
[ "$rc" -eq 0 ] && [ -z "$out" ] || fail "a missing gjs gave exit $rc and stdout '$out'"

# gjs there but impossible to start (its interpreter is gone): still declined.
printf '#!/nonexistent/interpreter\n' >"$TMP/bin/gjs"
chmod +x "$TMP/bin/gjs"
out="$(run)"; rc=$?
[ "$rc" -eq 0 ] && [ -z "$out" ] || fail "a gjs that cannot start gave exit $rc and stdout '$out'"

if [ "$FAILS" -gt 0 ]; then
    echo "$FAILS check(s) failed" >&2
    exit 1
fi
echo "run-output-chooser.sh: all checks passed"
