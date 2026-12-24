#!/usr/bin/env bash
# The TTY log section of desktop/dev-supervisor.sh, cut out and run on its own in a
# temporary state directory: it logs only into a private file and otherwise
# discards output with one journal warning. Nothing is launched.
#
#   bash desktop/session/tests/dev-supervisor-log.test.sh
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
SUP="$HERE/../../dev-supervisor.sh"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# From the TTY branch up to its closing fi.
sed -n '/^if \[ "\$BACKEND" = tty \]; then$/,/^fi$/p' "$SUP" > "$T/section.sh"
grep -q 'LOG_FILE=' "$T/section.sh" || fail "could not find the log section"
printf 'echo "after the redirect"\n' >> "$T/section.sh"

mkdir -p "$T/bin"
cat > "$T/bin/logger" <<'FAKE'
#!/bin/sh
echo "logger $*" >> "$CALLS"
FAKE
chmod +x "$T/bin/logger"
export CALLS="$T/calls"
state="$T/state"
dir="$state/workspace"
log="$dir/session.log"

run() { : > "$CALLS"; BACKEND=tty XDG_STATE_HOME="$state" PATH="$T/bin:$PATH" bash "$T/section.sh" > "$T/out" 2>&1; }

# A fresh state directory: private directory, private log, output in the log.
run
[ "$(stat -c %a "$dir")" = 700 ] || fail "new log dir is $(stat -c %a "$dir")"
[ "$(stat -c %a "$log")" = 600 ] || fail "new log is $(stat -c %a "$log")"
grep -q 'after the redirect' "$log" || fail "output did not reach the log"
[ ! -s "$T/out" ] || fail "output leaked to the caller: $(cat "$T/out")"

# An older run left both world-readable: repaired, then used.
chmod 0755 "$dir"; chmod 0644 "$log"; : > "$log.1"; chmod 0644 "$log.1"
run
[ "$(stat -c %a "$dir")" = 700 ] || fail "old log dir stayed $(stat -c %a "$dir")"
[ "$(stat -c %a "$log")" = 600 ] || fail "old log stayed $(stat -c %a "$log")"
[ "$(stat -c %a "$log.1")" = 600 ] || fail "old rotated log stayed $(stat -c %a "$log.1")"

# A symlinked log: not followed, not chmodded, nothing written, one warning.
rm "$log"; : > "$T/elsewhere"; chmod 0644 "$T/elsewhere"; ln -s "$T/elsewhere" "$log"
run
[ ! -s "$T/elsewhere" ] || fail "wrote through a symlinked log"
[ "$(stat -c %a "$T/elsewhere")" = 644 ] || fail "chmodded a symlink target"
[ ! -s "$T/out" ] || fail "output leaked to the caller with a symlinked log"
[ "$(grep -c '^logger -t workspace-supervisor' "$CALLS")" = 1 ] || fail "no single warning for a symlinked log"
rm "$log"

# A hard-linked log: neither appended to nor chmodded, one warning.
printf 'keep\n' > "$T/linked"; chmod 0644 "$T/linked"; ln "$T/linked" "$log"
run
[ "$(cat "$T/linked")" = keep ] || fail "wrote through a hard-linked log"
[ "$(stat -c %a "$T/linked")" = 644 ] || fail "chmodded a hard-linked log"
[ "$(grep -c '^logger -t workspace-supervisor' "$CALLS")" = 1 ] || fail "no single warning for a hard-linked log"
rm "$log"

# chmod fails: no file logging even though the file could be opened.
printf '#!/bin/sh\nexit 1\n' > "$T/bin/chmod"; chmod +x "$T/bin/chmod"
run
rm "$T/bin/chmod"
grep -q 'after the redirect' "$log" 2>/dev/null && fail "logged without proving the log private"
[ ! -s "$T/out" ] || fail "output leaked to the caller when chmod failed"
grep -q '^logger -t workspace-supervisor' "$CALLS" || fail "no warning when chmod failed"

# Neither HOME nor XDG_STATE_HOME: no log under /tmp, where another user could
# plant a symlink. Output is discarded with one warning.
tmp_existed=0; [ -e /tmp/.local/state/workspace ] && tmp_existed=1
: > "$CALLS"
env -u HOME -u XDG_STATE_HOME BACKEND=tty PATH="$T/bin:$PATH" bash "$T/section.sh" > "$T/out" 2>&1
[ ! -s "$T/out" ] || fail "output leaked to the caller without HOME"
[ "$(grep -c '^logger -t workspace-supervisor' "$CALLS")" = 1 ] || fail "no single warning without HOME"
if [ "$tmp_existed" = 0 ] && [ -e /tmp/.local/state/workspace ]; then
    fail "created a log directory under /tmp without HOME"
fi

echo "dev-supervisor-log: all checks passed"
