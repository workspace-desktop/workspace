#!/usr/bin/env bash
# A wizard that ended in the middle of a preview: the next start puts the settings
# back, and leaves alone what somebody else changed since.
#
#   dbus-run-session -- bash desktop/workspace-setup/tests/undo.test.sh
set -euo pipefail

HERE="$(cd "$(dirname "$0")/.." && pwd)"
T="$(mktemp -d)"
trap 'chmod -R u+w "$T"; rm -rf "$T"' EXIT
export HOME="$T/home" XDG_CONFIG_HOME="$T/config" XDG_STATE_HOME="$T/state" XDG_DATA_HOME="$T/data"
export GSETTINGS_BACKEND=keyfile
unset WORKSPACE_THEME WORKSPACE_CONFIG WORKSPACE_ROOT
CFG="$XDG_CONFIG_HOME/workspace/config.json"
THEME="$XDG_CONFIG_HOME/workspace/theme.css"
UNDO="$XDG_STATE_HOME/workspace/setup-undo.json"
STYLE=(org.gnome.desktop.interface color-scheme)
mkdir -p "$HOME" "$(dirname "$CFG")" "$(dirname "$UNDO")"

fail() { echo "undo: $1" >&2; cat "$T/log" >&2; exit 1; }
start() { gjs -m "$HERE/setup.js" "$@" > "$T/log" 2>&1 || fail "setup.js ended with an error"; }
b64() { printf '%s' "$1" | base64 -w0; }
# note PID CONFIG-BEFORE CONFIG-OURS: the note as keepUndo() in setup.js writes it.
note() {
    cat > "$UNDO" <<JSON
{"pid": $1,
 "config": {"existed": true, "before": "$(b64 "$2")", "ours": [null, "$(b64 "$3")"]},
 "theme": {"before": null, "ours": ["$(b64 '/* preview */')", null]},
 "style": {"value": "default", "own": false, "ours": "prefer-dark"}}
JSON
}
preview() { printf '%s' '{"mine": "preview"}' > "$CFG"; printf '%s' '/* preview */' > "$THEME"; gsettings set "${STYLE[@]}" prefer-dark; }

: > "$XDG_STATE_HOME/workspace/first-run-done"

# The desktop still shows the preview: everything goes back.
preview; note 1 '{"mine": "before"}' '{"mine": "preview"}'
start
[ "$(cat "$CFG")" = '{"mine": "before"}' ] || fail "the config was not put back"
[ ! -e "$THEME" ] || fail "the theme of the preview stayed"
[ "$(gsettings get "${STYLE[@]}")" = "'default'" ] || fail "the style was not put back"
[ ! -e "$UNDO" ] || fail "the note stayed"

# The folder cannot be written: the note stays, also when the wizard would open, and
# the next start puts everything back.
for marker in yes no; do
    [ "$marker" = yes ] || rm -f "$XDG_STATE_HOME/workspace/first-run-done"
    preview; note 1 '{"mine": "before"}' '{"mine": "preview"}'
    chmod 555 "$(dirname "$CFG")"
    start --accent '#9141ac'
    [ "$(cat "$CFG")" = '{"mine": "preview"}' ] || fail "the test could write the config after all"
    [ -e "$UNDO" ] || fail "the note is gone, and the preview is still there"
    chmod 755 "$(dirname "$CFG")"
    : > "$XDG_STATE_HOME/workspace/first-run-done"
    start
    [ "$(cat "$CFG")" = '{"mine": "before"}' ] || fail "the second try did not put the config back"
    [ ! -e "$THEME" ] || fail "the theme stayed after the second try"
    [ ! -e "$UNDO" ] || fail "the note stayed after the second try"
done

# Somebody changed the config after the preview: that is newer.
preview; note 1 '{"mine": "before"}' '{"mine": "preview"}'
printf '%s' '{"mine": "newer"}' > "$CFG"
start
[ "$(cat "$CFG")" = '{"mine": "newer"}' ] || fail "a newer config was replaced"
[ ! -e "$UNDO" ] || fail "the note stayed beside a newer config"

# It ended after the note and the theme, before the config was written.
preview; note 1 '{"mine": "before"}' '{"mine": "preview"}'
printf '%s' '{"mine": "before"}' > "$CFG"
start
[ "$(cat "$CFG")" = '{"mine": "before"}' ] || fail "the config changed"
[ ! -e "$THEME" ] || fail "the theme stayed when only the config was still to come"

# A wizard that is open now keeps its note.
preview
bash -c 'exec -a "gjs setup.js" sleep 60' & open=$!
trap 'kill "$open" 2>/dev/null || true; chmod -R u+w "$T"; rm -rf "$T"' EXIT
for _ in $(seq 1 50); do grep -q 'setup.js' "/proc/$open/cmdline" && break; sleep 0.1; done
note "$open" '{"mine": "before"}' '{"mine": "preview"}'
start
[ "$(cat "$CFG")" = '{"mine": "preview"}' ] || fail "the preview of an open wizard was undone"
[ -e "$UNDO" ] || fail "the note of an open wizard is gone"
kill "$open"; wait "$open" 2>/dev/null || true

# The computer restarted, and the new wizard has the number of the old one.
preview
( note "$BASHPID" '{"mine": "before"}' '{"mine": "preview"}'; exec gjs -m "$HERE/setup.js" ) > "$T/log" 2>&1 || fail "setup.js ended with an error"
[ "$(cat "$CFG")" = '{"mine": "before"}' ] || fail "the number of this process counted as an open wizard"
printf '%s' '{"mine": "preview"}' > "$CFG"

# A broken note is no note, and a run without a window needs none.
for broken in '{' '{"config": 1, "theme": 1}'; do
    echo "$broken" > "$UNDO"
    start
    [ "$(cat "$CFG")" = '{"mine": "preview"}' ] || fail "a broken note changed the config"
    [ ! -e "$UNDO" ] || fail "a broken note stayed"
done
start --non-interactive --accent '#9141ac'
grep -q '9141ac' "$CFG" || fail "the accent was not saved"
[ ! -e "$UNDO" ] || fail "a run without previews left a note"

# A config that does not parse is kept once, not once per write.
printf '%s' '{ broken' > "$CFG"
start --non-interactive --accent '#9141ac'
[ "$(cat "$CFG.bad")" = '{ broken' ] || fail "the broken config was not kept"
[ ! -e "$CFG.bad.1" ] || fail "the broken config was kept twice"

# Linked dotfiles (stow, chezmoi): the setup writes through the links, keeps the mode,
# and going back leaves the links. The file behind the theme did not exist before.
DOTS="$T/dotfiles"
mkdir -p "$DOTS"
rm -f "$CFG" "$THEME"
printf '%s' '{"mine": "preview"}' > "$DOTS/config.json"
chmod 600 "$DOTS/config.json"
printf '%s' '/* preview */' > "$DOTS/theme.css"
ln -s "$DOTS/config.json" "$CFG"
ln -s "$DOTS/theme.css" "$THEME"
note 1 '{"mine": "before"}' '{"mine": "preview"}'
start
[ -L "$CFG" ] && [ "$(cat "$DOTS/config.json")" = '{"mine": "before"}' ] || fail "the config did not go back through its link"
[ "$(stat -c %a "$DOTS/config.json")" = 600 ] || fail "the config lost its mode"
[ -L "$THEME" ] && [ ! -e "$DOTS/theme.css" ] || fail "the theme behind the link stayed, or the link went"
start --non-interactive --accent '#9141ac'
[ -L "$CFG" ] && grep -q '9141ac' "$DOTS/config.json" || fail "the accent did not go through the link"

# A link that points elsewhere since leads to a file of somebody else, also with the same text.
printf '%s' '{"mine": "preview"}' > "$DOTS/theirs.json"
printf '%s' '/* preview */' > "$DOTS/theirs.css"
ln -sfn "$DOTS/theirs.css" "$THEME"
for moved in theme both; do
    printf '%s' '{"mine": "preview"}' > "$DOTS/config.json"
    [ "$moved" = theme ] || ln -sfn "$DOTS/theirs.json" "$CFG"
    note 1 '{"mine": "before"}' '{"mine": "preview"}'
    sed -i "s|\"config\": {|&\"at\": \"$DOTS/config.json\", |; s|\"theme\": {|&\"at\": \"$DOTS/theme.css\", |" "$UNDO"
    start
    [ "$(cat "$DOTS/theirs.css")" = '/* preview */' ] && [ "$(cat "$DOTS/theirs.json")" = '{"mine": "preview"}' ] || fail "a file of somebody else was changed ($moved)"
done
[ "$(cat "$DOTS/config.json")" = '{"mine": "preview"}' ] || fail "a config that is not in use was changed"
rm -f "$DOTS/theirs.json" "$DOTS/theirs.css"
ln -sfn "$DOTS/config.json" "$CFG"
ln -sfn "$DOTS/theme.css" "$THEME"

# With $WORKSPACE_CONFIG the desktop reads that file, so the answers go there and nowhere else.
printf '%s' '{"own": true}' > "$T/own.json"
rm -f "$DOTS/config.json"
WORKSPACE_CONFIG="$T/own.json" start --non-interactive --accent '#9141ac'
grep -q '9141ac' "$T/own.json" && grep -q '"own"' "$T/own.json" && [ ! -e "$DOTS/config.json" ] || fail "the answers did not go to the config in use"

# A note of an older version is about the user's own config.json, whatever $WORKSPACE_CONFIG says.
printf '%s' '{"mine": "preview"}' > "$DOTS/config.json"
printf '%s' '/* preview */' > "$DOTS/theme.css"
cp "$T/own.json" "$T/own-before.json"
note 1 '{"mine": "before"}' '{"mine": "preview"}'
WORKSPACE_CONFIG="$T/own.json" start
[ "$(cat "$DOTS/config.json")" = '{"mine": "before"}' ] && [ ! -e "$DOTS/theme.css" ] || fail "the preview of an older version stayed"
cmp -s "$T/own.json" "$T/own-before.json" || fail "the old note changed the config of \$WORKSPACE_CONFIG"

# The theme of a layout goes back when its config cannot be written.
mkdir "$T/locked"
printf '%s' '{}' > "$T/locked/config.json"
chmod 555 "$T/locked"
printf '%s' '/* mine */' > "$DOTS/theme.css"
WORKSPACE_CONFIG="$T/locked/config.json" gjs -m "$HERE/setup.js" --non-interactive --preset garden > "$T/log" 2>&1 || true
[ "$(cat "$T/locked/config.json")" = '{}' ] || fail "the test could write the config after all"
[ "$(cat "$DOTS/theme.css")" = '/* mine */' ] || fail "the theme of a layout stayed without its config"
chmod 755 "$T/locked"

# Without the file behind the link, the answers go on top of what the desktop runs on.
rm -f "$DOTS/config.json"
start --non-interactive --accent '#9141ac'
[ -L "$CFG" ] && grep -q '9141ac' "$DOTS/config.json" && grep -q '"bars"' "$DOTS/config.json" || fail "the layout in use was lost"

# A loop stays as it is.
ln -sfn "$CFG" "$CFG"
gjs -m "$HERE/setup.js" --non-interactive --accent '#9141ac' --preset garden > "$T/log" 2>&1 || true
[ -L "$CFG" ] || fail "a link that leads nowhere was replaced"
[ "$(cat "$DOTS/theme.css")" = '/* mine */' ] || fail "the theme changed, and the config could not"

echo "undo: all checks passed"
