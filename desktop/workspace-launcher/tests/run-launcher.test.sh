#!/usr/bin/env bash
# Tests desktop/workspace-launcher/run-launcher.sh: renderer default and marker, SIGUSR1
# ignored until launcher.js installs its handler, and argument forwarding.
#   bash desktop/workspace-launcher/tests/run-launcher.test.sh
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
SCRIPT="$HERE/../run-launcher.sh"

FAILS=0
fail() { echo "FAIL: $*" >&2; FAILS=$((FAILS + 1)); }
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

BASH_BIN="$(command -v bash)"
mkdir -p "$TMP/bin"
for tool in dirname readlink; do
    ln -s "$(command -v "$tool")" "$TMP/bin/$tool"
done
# The fake gjs reports its renderer, the marker, the tunables, whether SIGUSR1
# and SIGUSR2 are both ignored (SigIgn mask 0xa00) and its arguments.
cat >"$TMP/bin/gjs" <<'SH'
#!/bin/bash
ign=0
while read -r k v; do [ "$k" = "SigIgn:" ] && ign=$(( (16#$v & 0xa00) == 0xa00 )); done </proc/$$/status
echo "GSK=${GSK_RENDERER-unset} MARK=${WORKSPACE_DEFAULT_GSK_RENDERER-unset} TUNABLES=${GLIBC_TUNABLES-unset} SIGS_IGN=$ign ARGS=$*"
SH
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

LAUNCHER_JS="$(readlink -f "$HERE/../launcher.js")"

got="$(run -- --list)"
want="GSK=cairo MARK=cairo TUNABLES=unset SIGS_IGN=1 ARGS=-m $LAUNCHER_JS --list"
[ "$got" = "$want" ] || fail "defaults mismatch: got '$got', want '$want'"

got="$(run GSK_RENDERER=gl GLIBC_TUNABLES=glibc.malloc.tcache_count=0 -- --list)"
want="GSK=gl MARK=unset TUNABLES=glibc.malloc.tcache_count=0 SIGS_IGN=1 ARGS=-m $LAUNCHER_JS --list"
[ "$got" = "$want" ] || fail "caller settings were not preserved: got '$got', want '$want'"

got="$(run GSK_RENDERER= -- --list)"
want="GSK=cairo MARK=cairo TUNABLES=unset SIGS_IGN=1 ARGS=-m $LAUNCHER_JS --list"
[ "$got" = "$want" ] || fail "an empty renderer was not defaulted: got '$got', want '$want'"

if [ "$FAILS" -gt 0 ]; then
    echo "$FAILS check(s) failed" >&2
    exit 1
fi
echo "run-launcher.sh: all checks passed"
