#!/usr/bin/env bash
# Tests for desktop/session/lib/dev-app-pids.sh: the dev supervisor's record of
# launched apps. Starts only its own `sleep` processes and stops only those,
# by the pids it got back from starting them.
#   bash desktop/session/tests/dev-app-pids.test.sh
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
        dead "$1" && return 0
        sleep 0.1
    done
    return 1
}
dead() { # pid: true when it has exited, a zombie included (a PID 1 that does
    # not reap leaves killed children in state Z, and kill -0 still succeeds)
    local stat
    read -r stat 2>/dev/null <"/proc/$1/stat" || return 0
    stat=${stat##*) }
    [ "${stat%% *}" = Z ]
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

# A rebuild that cannot write keeps the .prune copy: it is then the only record
# of A and D. Root ignores file modes, so this needs a non-root user.
if [ "$(id -u)" -ne 0 ]; then
    PDIR="$TMP/prune-ro"
    mkdir "$PDIR"
    PFILE="$PDIR/dev-apps.p"
    cp "$FILE" "$PFILE"
    dev_app_pids_prune_begin "$PFILE"
    chmod 500 "$PDIR"
    dev_app_pids_prune_finish "$PFILE" && fail "a failed rebuild reported success"
    [ -e "$PFILE.prune" ] || fail "a failed rebuild deleted the .prune copy"
    chmod 700 "$PDIR"
    dev_app_pids_prune_finish "$PFILE" || fail "the retried rebuild failed"
    [ -e "$PFILE.prune" ] && fail "the retried rebuild left its copy behind"
    [ "$(sort "$PFILE" | tr '\n' ';')" = "$want" ] || fail "the retried rebuild lost entries"
    rm -rf "$PDIR"
fi

snap_has() { case "$DEV_APP_PIDS_SNAPSHOT" in *"$1 "*) return 0 ;; esac; return 1; }

# Stop: A and D get SIGTERM (as group leaders), B is left alone.
echo "$B $((sB + 1))" >>"$FILE"
dev_app_pids_term "$FILE"
gone_within "$A" 3 || fail "recorded app A still running after SIGTERM"
gone_within "$D" 3 || fail "recorded app D still running after SIGTERM"
! dead "$B" || fail "a pid with a mismatched start time was signalled"
snap_has "$B" && fail "a pid with a mismatched start time is in the snapshot"
dev_app_pids_kill
! dead "$B" || fail "SIGKILL reached a pid with a mismatched start time"
dev_app_pids_clear "$FILE"
[ -e "$FILE" ] || [ -e "$FILE.prune" ] && fail "clear left a file behind"

# Apps that ignore SIGTERM get SIGKILL after the grace period:
#  E leads its group and ignores SIGTERM, as does its child.
#  F's leader exits on SIGTERM, leaving a child that ignores it. The child is
#  no longer reachable through the leader, only through the snapshot.
#  H's leader ignores SIGTERM and forks a child during the grace period. The
#  child is not in the snapshot; the SIGKILL to H's group reaches it.
# The record sits in a directory made read-only before shutdown, as a full or
# unwritable runtime dir would be: nothing in the signal passes may need to
# write. The .prune copy is unreadable, which must not stop the main record.
RO="$TMP/ro"
mkdir "$RO"
RFILE="$RO/dev-apps.2"
dev_app_pids_init "$RFILE"
setsid bash -c 'trap "" TERM; sleep 60 & echo $! >"$1"; wait' _ "$TMP/e-child" & OURS="$OURS $!"; E=$!
setsid bash -c '(trap "" TERM; exec sleep 60) & echo $! >"$1"; wait' _ "$TMP/f-child" & OURS="$OURS $!"; F=$!
setsid bash -c 'trap "" TERM; sleep 1.5; sleep 60 & echo $! >"$1"; wait' _ "$TMP/h-child" & OURS="$OURS $!"; H=$!
start_own; G=$LAST
for _ in $(seq 1 30); do [ -s "$TMP/e-child" ] && [ -s "$TMP/f-child" ] && break; sleep 0.1; done
EC=$(cat "$TMP/e-child"); FC=$(cat "$TMP/f-child"); OURS="$OURS $EC $FC"
echo "$E $(dev_app_start_time "$E")" >>"$RFILE"
echo "$F $(dev_app_start_time "$F")" >>"$RFILE"
echo "$H $(dev_app_start_time "$H")" >>"$RFILE"
echo "$G $(dev_app_start_time "$G")" >"$RFILE.prune"
chmod 000 "$RFILE.prune"
chmod 500 "$RO"
# Root ignores file modes, so the unwritable and unreadable cases cannot be set up
# as root. Those two checks are skipped then; the signal checks still run.
AS_ROOT=; [ "$(id -u)" -eq 0 ] && AS_ROOT=1 && echo "SKIP: permission cases need a non-root user" >&2
[ -n "$AS_ROOT" ] || { ( umask 077 && : >"$RO/probe" ) 2>/dev/null && fail "test setup: $RO is still writable"; }
dev_app_pids_term "$RFILE"
gone_within "$F" 3 || fail "F's leader got no SIGTERM with an unwritable runtime dir"
sleep 0.5
! dead "$E" || fail "E should still be running after SIGTERM (it ignores it)"
! dead "$EC" || fail "E's child should still be running after SIGTERM"
! dead "$FC" || fail "F's child should still be running after SIGTERM"
[ -n "$AS_ROOT" ] || ! dead "$G" || fail "G, recorded only in the unreadable copy, was signalled"
for _ in $(seq 1 30); do [ -s "$TMP/h-child" ] && break; sleep 0.1; done
HC=$(cat "$TMP/h-child" 2>/dev/null); OURS="$OURS $HC"
[ -n "$HC" ] || fail "test setup: H did not fork its child"
snap_has "$HC" && fail "test setup: H's child was forked before the snapshot"
dev_app_pids_kill
gone_within "$H" 3 || fail "H survived SIGKILL"
[ -z "$HC" ] || gone_within "$HC" 3 || fail "H's child, forked during the grace period, survived SIGKILL"
gone_within "$E" 3 || fail "E survived SIGKILL"
gone_within "$EC" 3 || fail "E's child survived SIGKILL"
gone_within "$FC" 3 || fail "F's child survived SIGKILL once its leader was gone"
[ -z "$DEV_APP_PIDS_SNAPSHOT" ] || fail "the snapshot was not emptied after SIGKILL"
dev_app_pids_clear "$RFILE"   # cannot delete in a read-only dir; must not fail
chmod 700 "$RO"
chmod 600 "$RFILE.prune"
dev_app_pids_clear "$RFILE"

# Stopping with no record file is a no-op.
dev_app_pids_term "$TMP/missing"
[ -z "$DEV_APP_PIDS_SNAPSHOT" ] || fail "a missing record produced a snapshot"
dev_app_pids_kill
dev_app_pids_clear "$TMP/missing"

# The supervisor runs this on every way out, signals included: the trap must
# cover the signals a closing parent session sends, and cleanup must call the
# SIGTERM and SIGKILL steps.
SUP="$HERE/../../dev-supervisor.sh"
grep -q '^trap cleanup INT TERM HUP QUIT EXIT$' "$SUP" || fail "dev-supervisor.sh lost its signal trap"
grep -q 'dev_app_pids_term "\$APP_PIDS_FILE"' "$SUP" || fail "cleanup does not SIGTERM recorded apps"
grep -q '^        dev_app_pids_kill$' "$SUP" || fail "cleanup does not SIGKILL recorded apps"

if [ "$FAILS" -gt 0 ]; then
    echo "$FAILS dev-app-pids check(s) failed" >&2
    exit 1
fi
echo "all dev-app-pids checks passed"
