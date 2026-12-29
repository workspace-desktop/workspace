#!/usr/bin/env bash
# workspace-restore writes linked dotfiles through their links and keeps the mode of
# the files. Links that lead nowhere are left alone.
#
#   bash desktop/session/tests/snapshot.test.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")/.." && pwd)"
T="$(mktemp -d)"
trap 'rm -rf "$T"' EXIT
export HOME="$T/home" XDG_CONFIG_HOME="$T/config" XDG_STATE_HOME="$T/state"
unset WORKSPACE_CONFIG WORKSPACE_THEME WORKSPACE_DISPLAYS WORKSPACE_WORKSPACES
LIVE="$XDG_CONFIG_HOME/workspace"
DOTS="$T/dotfiles"
mkdir -p "$HOME" "$LIVE" "$DOTS"

fail() { echo "snapshot: $1" >&2; exit 1; }
restore() { bash "$HERE/workspace-restore.sh" "$1" > "$T/log" 2>&1; }

printf 'config 1' > "$DOTS/config.json"
ln -s ../../dotfiles/config.json "$LIVE/config.json"
ln -s ../../dotfiles/theme.css "$LIVE/theme.css"
bash "$HERE/workspace-restore.sh" --snapshot > /dev/null
point="$(ls "$XDG_STATE_HOME/workspace/snapshots")"

printf 'config 2' > "$DOTS/config.json"
chmod 600 "$DOTS/config.json"
printf 'theme 2' > "$DOTS/theme.css"
restore "$point" || fail "the restore failed: $(cat "$T/log")"
[ -L "$LIVE/config.json" ] && [ "$(cat "$DOTS/config.json")" = 'config 1' ] || fail "the config did not go through its link"
[ "$(stat -c %a "$DOTS/config.json")" = 600 ] || fail "the config lost its mode"
[ -L "$LIVE/theme.css" ] && [ ! -e "$DOTS/theme.css" ] || fail "the theme behind the link stayed, or the link went"

# A loop, and more links than the kernel follows.
ln -sfn config.json "$LIVE/config.json"
restore "$point" || true
[ -L "$LIVE/config.json" ] || fail "a loop was replaced with a file"
last="$DOTS/config.json"
for i in $(seq 1 40); do ln -s "$last" "$DOTS/l$i"; last="$DOTS/l$i"; done
printf 'config 3' > "$DOTS/config.json"
ln -sfn "$last" "$LIVE/config.json"
restore "$point" || true
[ "$(cat "$DOTS/config.json")" = 'config 3' ] && [ -L "$LIVE/config.json" ] || fail "a file that the desktop cannot reach was written"

echo "snapshot: all checks passed"
