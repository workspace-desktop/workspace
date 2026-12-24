#!/usr/bin/env bash
# Tests the GLIBC_TUNABLES that desktop/workspace-shot/run-shot.sh hands the screenshot tool:
# the fixed mmap threshold is added, tunables the environment already has are kept
# in front of it, and a threshold that is already set is left alone. PATH holds only
# a fake gjs and the tools the wrapper needs, so nothing connects to a display.
#   bash desktop/workspace-shot/tests/run-shot.test.sh
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
SCRIPT="$HERE/../run-shot.sh"

FAILS=0
fail() { echo "FAIL: $*" >&2; FAILS=$((FAILS + 1)); }
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

BASH_BIN="$(command -v bash)"
mkdir -p "$TMP/bin"
for tool in dirname readlink; do
    ln -s "$(command -v "$tool")" "$TMP/bin/$tool"
done
# The fake gjs reports the tunables it was started with.
printf '#!/bin/sh\necho "GLIBC_TUNABLES=${GLIBC_TUNABLES-unset}"\n' >"$TMP/bin/gjs"
chmod +x "$TMP/bin/gjs"

run() { # extra env assignments...: prints what the fake gjs printed
    env -i PATH="$TMP/bin" "$@" "$BASH_BIN" "$SCRIPT" 2>"$TMP/stderr"
}

T=glibc.malloc.mmap_threshold=1048576
[ "$(run)" = "GLIBC_TUNABLES=$T" ] || fail "the threshold was not set: $(run)"
got="$(run GLIBC_TUNABLES=glibc.malloc.tcache_count=0)"
[ "$got" = "GLIBC_TUNABLES=glibc.malloc.tcache_count=0:$T" ] \
    || fail "tunables already set were not kept in front ($got)"
got="$(run GLIBC_TUNABLES=glibc.malloc.mmap_threshold=65536)"
[ "$got" = "GLIBC_TUNABLES=glibc.malloc.mmap_threshold=65536" ] \
    || fail "a threshold already set was replaced ($got)"
got="$(run GLIBC_TUNABLES=glibc.malloc.tcache_count=0:glibc.malloc.mmap_threshold=65536)"
[ "$got" = "GLIBC_TUNABLES=glibc.malloc.tcache_count=0:glibc.malloc.mmap_threshold=65536" ] \
    || fail "a threshold set after other tunables was replaced ($got)"

if [ "$FAILS" -gt 0 ]; then
    echo "$FAILS check(s) failed" >&2
    exit 1
fi
echo "run-shot.sh: all checks passed"
