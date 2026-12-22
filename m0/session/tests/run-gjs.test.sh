#!/usr/bin/env bash
# Tests m0/session/lib/run-gjs.sh: accessibility stays on unless the accessibility
# bus does not answer. PATH holds only fakes for gjs, ldconfig, gdbus and busctl,
# so no real bus is ever asked and nothing is started.
#   bash m0/session/tests/run-gjs.test.sh
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
SCRIPT="$HERE/../lib/run-gjs.sh"

FAILS=0
fail() { echo "FAIL: $*" >&2; FAILS=$((FAILS + 1)); }
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

BASH_BIN="$(command -v bash)"
mkdir -p "$TMP/bin"
printf '#!/bin/sh\nexit 0\n' >"$TMP/bin/ldconfig"
# The fake gjs reports what it would have run with.
printf '#!/bin/sh\necho "GTK_A11Y=${GTK_A11Y-unset}"\n' >"$TMP/bin/gjs"
# The bus fakes record the call, each argument in brackets, and answer with $PROBE_EXIT.
for tool in gdbus busctl; do
    printf '#!/bin/sh\n{ printf %%s %s; printf " [%%s]" "$@"; echo; } >>"$CALLS"\nexit "${PROBE_EXIT:-0}"\n' \
        "$tool" >"$TMP/bin/$tool"
done
chmod +x "$TMP/bin/"*
ln -s "$(command -v awk)" "$TMP/bin/awk"

run() { # extra env assignments...: prints the fake gjs line
    : >"$TMP/calls"
    env -i PATH="$TMP/bin" CALLS="$TMP/calls" "$@" "$BASH_BIN" "$SCRIPT" component.js 2>"$TMP/stderr"
}
calls() { awk '{ printf "%s ", $1 }' "$TMP/calls"; }
# The probe must give up after 2 seconds: without the flag, gdbus and busctl wait 25.
asked_with_timeout() { grep -qF -- "$1" "$TMP/calls"; }
NOTE="run-gjs: the accessibility bus did not answer; component.js starts without accessibility"
# Where gtk4-layer-shell is not installed, ld.so warns on stderr about the preload
# for every program the script starts. That line comes from the machine, not run-gjs.
stderr() { grep -v "^ERROR: ld.so: object '[^']*' from LD_PRELOAD cannot be preloaded" "$TMP/stderr"; }

[ "$(run PROBE_EXIT=0)" = "GTK_A11Y=unset" ] || fail "an answering bus did not leave accessibility on"
[ "$(calls)" = "gdbus " ] || fail "gdbus was not asked first (calls: $(calls))"
asked_with_timeout "[--timeout] [2]" || fail "gdbus was asked without --timeout 2 ($(cat "$TMP/calls"))"
[ -n "$(stderr)" ] && fail "an answering bus printed: $(stderr)"

[ "$(run PROBE_EXIT=1)" = "GTK_A11Y=none" ] || fail "a bus that does not answer left accessibility on"
[ "$(stderr)" = "$NOTE" ] || fail "no note that accessibility is off (stderr: $(stderr))"

[ "$(run PROBE_EXIT=1 GTK_A11Y=atspi)" = "GTK_A11Y=atspi" ] || fail "the caller's GTK_A11Y was replaced"
[ "$(calls)" = "" ] || fail "probed although GTK_A11Y was set (calls: $(calls))"
[ "$(run PROBE_EXIT=1 GTK_A11Y=)" = "GTK_A11Y=" ] || fail "an empty GTK_A11Y was replaced"

[ "$(run PROBE_EXIT=1 AT_SPI_BUS_ADDRESS=unix:path=/nowhere)" = "GTK_A11Y=unset" ] \
    || fail "probed although AT_SPI_BUS_ADDRESS was set"
[ "$(calls)" = "" ] || fail "probed although AT_SPI_BUS_ADDRESS was set (calls: $(calls))"

rm "$TMP/bin/gdbus"
[ "$(run PROBE_EXIT=1)" = "GTK_A11Y=none" ] || fail "busctl's failure was ignored"
[ "$(calls)" = "busctl " ] || fail "busctl was not the fallback (calls: $(calls))"
asked_with_timeout "[--timeout=2]" || fail "busctl was asked without --timeout=2 ($(cat "$TMP/calls"))"
[ "$(stderr)" = "$NOTE" ] || fail "no note after busctl failed (stderr: $(stderr))"

rm "$TMP/bin/busctl"
[ "$(run)" = "GTK_A11Y=unset" ] || fail "with no way to ask, accessibility was turned off"

# The renderer and malloc defaults, with the markers that tell apps.js that the
# values are the shell's own. GTK_A11Y is set, so the script asks nobody.
printf '#!/bin/sh\necho "$GSK_RENDERER $GLIBC_TUNABLES ${THESHELL_DEFAULT_GSK_RENDERER-unset} ${THESHELL_DEFAULT_GLIBC_TUNABLES-unset}"\n' >"$TMP/bin/gjs"
for tool in dirname readlink; do ln -sf "$(command -v "$tool")" "$TMP/bin/$tool"; done
defaults() { # script, extra env assignments...
    local script="$1"
    shift
    env -i PATH="$TMP/bin" CALLS="$TMP/calls" GTK_A11Y=none "$@" "$BASH_BIN" "$script" /x/module.js 2>/dev/null
}
OURS="gl glibc.malloc.mmap_threshold=1048576:glibc.malloc.arena_max=2 gl 1"
for script in "$SCRIPT" "$HERE/../../the-grid/run-grid.sh"; do
    got="$(defaults "$script")"
    [ "$got" = "$OURS" ] || fail "$script: defaults '$got', not '$OURS'"
    got="$(defaults "$script" GSK_RENDERER=vulkan GLIBC_TUNABLES=glibc.malloc.tcache_count=0)"
    [ "$got" = "vulkan glibc.malloc.tcache_count=0 unset unset" ] || fail "$script: the user's values became '$got'"
done
got="$(defaults "$HERE/../../the-launcher/run-launcher.sh")"
[ "$got" = "gl  gl unset" ] || fail "run-launcher.sh: '$got'"

if [ "$FAILS" -gt 0 ]; then
    echo "$FAILS failure(s)" >&2
    exit 1
fi
echo "run-gjs: all passed"
