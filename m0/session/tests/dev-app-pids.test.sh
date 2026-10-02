#!/usr/bin/env bash
# Tests for m0/session/lib/dev-app-pids.sh: the dev supervisor's record of
# launched apps. Starts only its own `sleep` processes and stops only those,
# by the pids it got back from starting them.
#   bash m0/session/tests/dev-app-pids.test.sh
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
# shellcheck source=../lib/dev-app-pids.sh
. "$HERE/../lib/dev-app-pids.sh"

FAILS=0
fail() { echo "FAIL: $*" >&2; FAILS=$((FAILS + 1)); }
TMP="$(mktemp -d)"
OURS=""
finish() {
    for p in $OURS; do kill -KILL "$p" 2>/dev/null; done
    rm -rf "$TMP"
}
trap finish EXIT

# Start a sleep in a session of its own, as the launch helper does. With job
# control off, `setsid sleep &` does not fork again, so $! is the sleep.
set +m
start_own() { setsid sleep 60 & OURS="$OURS $!"; LAST=$!; }
start_plain() { sleep 60 & OURS="$OURS $!"; LAST=$!; }
gone_within() { # pid seconds: true once the pid has exited
    local i
    for i in $(seq 1 $(( $2 * 10 ))); do
        kill -0 "$1" 2>/dev/null || return 0
        sleep 0.1
    done
    return 1
}
py_start() { # field 22 the slow, independent way
    python3 -c "import sys; s=open('/proc/%s/stat' % sys.argv[1]).read(); print(s[s.rindex(')')+2:].split()[19])" "$1"
}

FILE="$TMP/dev-apps.1"
dev_app_pids_init "$FILE" || fail "init failed"
[ "$(stat -c %a "$FILE")" = 600 ] || fail "record file mode is $(stat -c %a "$FILE"), want 600"

# Start time parsing, including a command name with spaces and parentheses.
start_own; A=$LAST
sA=$(dev_app_start_time "$A") || fail "no start time for a live pid"
[ "$sA" = "$(py_start "$A")" ] || fail "start time $sA differs from python's $(py_start "$A")"
cp "$(command -v sleep)" "$TMP/x) (y z"
"$TMP/x) (y z" 60 & OURS="$OURS $!"; W=$!
sleep 0.2
[ "$(dev_app_start_time "$W")" = "$(py_start "$W")" ] || fail "odd command name parsed wrong"
dev_app_start_time "abc" >/dev/null && fail "non-numeric pid accepted"
dev_app_start_time "" >/dev/null && fail "empty pid accepted"

# A process that has exited.
sleep 0.1 & C=$!
sC=$(dev_app_start_time "$C")
wait "$C"
dev_app_alive "$C" "$sC" && fail "an exited pid counts as alive"
dev_app_alive "$A" "$sA" || fail "a live pid with its start time counts as dead"
dev_app_alive "$A" "$((sA + 1))" && fail "a wrong start time counts as alive"

# B is alive but recorded with a wrong start time: a reused pid. It must never
# be signalled.
start_plain; B=$LAST
sB=$(dev_app_start_time "$B")
{
    echo "$A $sA"
    echo "$B $((sB + 1))"
    echo "$C $sC"
    echo "garbage line"
    echo "12345"
    echo ""
} >>"$FILE"

# Prune in two steps; a launch recorded between them must survive.
dev_app_pids_prune_begin "$FILE"
[ -e "$FILE.prune" ] || fail "prune did not rename the record"
start_own; D=$LAST
sD=$(dev_app_start_time "$D")
# The launch helper creates a missing record file 0600, as this does.
( umask 077 && echo "$D $sD" >>"$FILE" )
dev_app_pids_prune_finish "$FILE"
[ -e "$FILE.prune" ] && fail "prune left its copy behind"
got=$(sort "$FILE" | tr '\n' ';')
want=$(printf '%s\n' "$A $sA" "$D $sD" | sort | tr '\n' ';')
[ "$got" = "$want" ] || fail "after prune got '$got', want '$want'"
[ "$(stat -c %a "$FILE")" = 600 ] || fail "pruned record file mode changed"

# Stop: A and D get SIGTERM (as group leaders), B is left alone.
echo "$B $((sB + 1))" >>"$FILE"
dev_app_pids_stop "$FILE"
gone_within "$A" 3 || fail "recorded app A still running after stop"
gone_within "$D" 3 || fail "recorded app D still running after stop"
kill -0 "$B" 2>/dev/null || fail "a pid with a mismatched start time was signalled"
[ -e "$FILE" ] && fail "stop left the record file"

# Stopping with no record file is a no-op.
dev_app_pids_stop "$TMP/missing" || true

if [ "$FAILS" -gt 0 ]; then
    echo "$FAILS dev-app-pids check(s) failed" >&2
    exit 1
fi
echo "all dev-app-pids checks passed"
