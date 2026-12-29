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
# take: makes a restore point and prints its name.
take() {
    ls "$XDG_STATE_HOME/workspace/snapshots" 2>/dev/null | sort > "$T/points"
    bash "$HERE/workspace-restore.sh" --snapshot > /dev/null
    ls "$XDG_STATE_HOME/workspace/snapshots" | sort | comm -13 "$T/points" -
}

printf 'config 1' > "$DOTS/config.json"
ln -s ../../dotfiles/config.json "$LIVE/config.json"
ln -s ../../dotfiles/theme.css "$LIVE/theme.css"
point="$(take)"

printf 'config 2' > "$DOTS/config.json"
chmod 600 "$DOTS/config.json"
printf 'theme 2' > "$DOTS/theme.css"
restore "$point" || fail "the restore failed: $(cat "$T/log")"
[ -L "$LIVE/config.json" ] && [ "$(cat "$DOTS/config.json")" = 'config 1' ] || fail "the config did not go through its link"
[ "$(stat -c %a "$DOTS/config.json")" = 600 ] || fail "the config lost its mode"
[ -L "$LIVE/theme.css" ] && [ ! -e "$DOTS/theme.css" ] || fail "the theme behind the link stayed, or the link went"

# A loop, and more links than the kernel follows.
ln -sfn config.json "$LIVE/config.json"
rc=0; restore "$point" || rc=$?
[ "$rc" = 2 ] && grep -q 'only some' "$T/log" || fail "a refused file counted as restored ($rc): $(cat "$T/log")"
[ -L "$LIVE/config.json" ] || fail "a loop was replaced with a file"
last="$DOTS/config.json"
for i in $(seq 1 40); do ln -s "$last" "$DOTS/l$i"; last="$DOTS/l$i"; done
printf 'config 3' > "$DOTS/config.json"
ln -sfn "$last" "$LIVE/config.json"
restore "$point" || true
[ "$(cat "$DOTS/config.json")" = 'config 3' ] && [ -L "$LIVE/config.json" ] || fail "a file that the desktop cannot reach was written"

rm -f "$DOTS/config.json"
restore "$point" || true
[ ! -e "$DOTS/config.json" ] && [ -L "$LIVE/config.json" ] || fail "a file was made that the desktop cannot reach"
# The last one ends in a line break, and names another file than the same without it.
for to in later/../new none/ $'new\n'; do
    ln -sfn "../../dotfiles/$to" "$LIVE/config.json"
    restore "$point" || true
    [ ! -e "$DOTS/new" ] && [ ! -e "$DOTS/none" ] && [ -L "$LIVE/config.json" ] || fail "a link to $to was followed"
done
# A folder that nobody may go through. Root may.
if [ "$(id -u)" != 0 ]; then
    mkdir -m 600 "$DOTS/closed"
    ln -sfn ../../dotfiles/closed/../new "$LIVE/config.json"
    restore "$point" || true
    [ ! -e "$DOTS/new" ] || fail "a way through a closed folder was followed"
    # What is in there is not absent, so a restore does not take it away later.
    printf '{}' > "$LIVE/displays.json"
    chmod 700 "$DOTS/closed"
    printf 'config 5' > "$DOTS/closed/config.json"
    chmod 600 "$DOTS/closed"
    ln -sfn ../../dotfiles/closed/config.json "$LIVE/config.json"
    shut="$(take)"
    chmod 700 "$DOTS/closed"
    restore "$shut" || fail "the restore failed: $(cat "$T/log")"
    [ "$(cat "$DOTS/closed/config.json")" = 'config 5' ] || fail "a file in a closed folder counted as absent"
    rm -f "$LIVE/displays.json"
fi
ln -sfn ../../dotfiles/deep/er/config.json "$LIVE/config.json"
restore "$point" || fail "the restore failed: $(cat "$T/log")"
[ -L "$LIVE/config.json" ] && [ "$(cat "$LIVE/config.json")" = 'config 1' ] || fail "the missing file behind the link was not made"
printf 'mine' > "$DOTS/deep/er/config.json.restore-tmp"
restore "$point" || fail "the restore failed: $(cat "$T/log")"
[ "$(cat "$DOTS/deep/er/config.json.restore-tmp")" = 'mine' ] || fail "a file of somebody else was removed"
rm -f "$DOTS/deep/er/config.json.restore-tmp"

# What is behind a loop may be a file, so a point taken then does not call it absent.
printf 'theme 2' > "$DOTS/theme.css"
ln -sfn theme.css "$LIVE/theme.css"
looped="$(take)"
ln -sfn ../../dotfiles/theme.css "$LIVE/theme.css"
[ -n "$looped" ] && restore "$looped" || fail "the restore failed: $(cat "$T/log")"
[ "$(cat "$LIVE/theme.css")" = 'theme 2' ] || fail "a file was removed that the point did not know"

# A chmod that cannot copy the mode, and a point that could not be saved first.
mkdir "$T/bin"
printf '#!/bin/sh\nexit 1\n' > "$T/bin/chmod"
chmod 755 "$T/bin/chmod"
printf 'config 4' > "$DOTS/deep/er/config.json"
PATH="$T/bin:$PATH" restore "$point" || true
[ "$(cat "$LIVE/config.json")" = 'config 4' ] && [ "$(ls "$DOTS/deep/er")" = config.json ] || fail "a file was written without the mode it had"
printf 'theme 3' > "$DOTS/theme.css"
rm "$T/bin/chmod"
printf '#!/bin/sh\ncase "$*" in *pre-restore*) exit 1 ;; esac\nexec %s "$@"\n' "$(command -v mkdir)" > "$T/bin/mkdir"
chmod 755 "$T/bin/mkdir"
PATH="$T/bin:$PATH" restore "$point" || true
[ "$(cat "$LIVE/theme.css")" = 'theme 3' ] || fail "a file was removed without a copy"
[ "$(cat "$LIVE/config.json")" = 'config 4' ] || fail "a linked file was replaced without a copy"

echo "snapshot: all checks passed"
