#!/usr/bin/env bash
# Tests desktop/workspace-grid/run-grid.sh environment defaults and argument forwarding.
#   bash desktop/workspace-grid/tests/run-grid.test.sh
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
SCRIPT="$HERE/../run-grid.sh"

FAILS=0
fail() { echo "FAIL: $*" >&2; FAILS=$((FAILS + 1)); }
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

BASH_BIN="$(command -v bash)"
mkdir -p "$TMP/bin"
for tool in dirname readlink; do
    ln -s "$(command -v "$tool")" "$TMP/bin/$tool"
done
printf '#!/bin/sh\necho "GSK=${GSK_RENDERER-unset} GMARK=${WORKSPACE_DEFAULT_GSK_RENDERER-unset} TUNABLES=${GLIBC_TUNABLES-unset} TMARK=${WORKSPACE_DEFAULT_GLIBC_TUNABLES-unset} ARGS=$*"\n' >"$TMP/bin/gjs"
chmod +x "$TMP/bin/gjs"

run() {
    local -a envs=()
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --) shift; break ;;
            *=*) envs+=("$1"); shift ;;
            *) break ;;
        esac
    done
    env -i PATH="$TMP/bin" "${envs[@]}" "$BASH_BIN" "$SCRIPT" "$@" 2>"$TMP/stderr"
}

GRID_JS="$(readlink -f "$HERE/../grid.js")"

# A grid the dock starts gets the same marked allocator default as one the Core starts.
DEFAULT_TUNABLES="glibc.malloc.mmap_threshold=1048576:glibc.malloc.arena_max=2"
got="$(run -- --show)"
want="GSK=gl GMARK=gl TUNABLES=$DEFAULT_TUNABLES TMARK=1 ARGS=-m $GRID_JS --show"
[ "$got" = "$want" ] || fail "defaults and --show mismatch: got '$got', want '$want'"

got="$(run GLIBC_TUNABLES= --)"
want="GSK=gl GMARK=gl TUNABLES=$DEFAULT_TUNABLES TMARK=1 ARGS=-m $GRID_JS"
[ "$got" = "$want" ] || fail "an empty GLIBC_TUNABLES did not get the default: got '$got', want '$want'"

got="$(run GSK_RENDERER=cairo GLIBC_TUNABLES=glibc.malloc.tcache_count=0 -- --show)"
want="GSK=cairo GMARK=unset TUNABLES=glibc.malloc.tcache_count=0 TMARK=unset ARGS=-m $GRID_JS --show"
[ "$got" = "$want" ] || fail "caller settings were not preserved: got '$got', want '$want'"

if [ "$FAILS" -gt 0 ]; then
    echo "$FAILS check(s) failed" >&2
    exit 1
fi
echo "run-grid.sh: all checks passed"
