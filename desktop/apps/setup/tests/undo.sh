#!/usr/bin/env bash
# The scenarios of `workspace-setup/tests/undo.test.sh`, against this program: a setup
# that ended in the middle of a preview. The next start puts the settings back, and
# leaves alone what somebody else changed since. `tests/session.rs` runs this.
#
#   bash tests/undo.sh <program> [old setup.js]
#
# With the old setup.js, whole runs of both are compared too.
set -euo pipefail

SETUP="$(realpath "$1")"
OLD="${2:-}"
# Never the real session bus: the setup would fade and rearrange that desktop.
export DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent
unset WAYLAND_DISPLAY DISPLAY
T="$(mktemp -d)"
trap 'chmod -R u+w "$T"; rm -rf "$T"' EXIT
export HOME="$T/home" XDG_CONFIG_HOME="$T/config" XDG_STATE_HOME="$T/state" XDG_DATA_HOME="$T/data"
export GSETTINGS_BACKEND=keyfile
unset WORKSPACE_THEME WORKSPACE_CONFIG WORKSPACE_APP_SLICE
CFG="$XDG_CONFIG_HOME/workspace/config.json"
THEME="$XDG_CONFIG_HOME/workspace/theme.css"
UNDO="$XDG_STATE_HOME/workspace/setup-undo.json"
STYLE=(org.gnome.desktop.interface color-scheme)
mkdir -p "$HOME" "$(dirname "$CFG")" "$(dirname "$UNDO")"

fail() { echo "undo: $1" >&2; cat "$T/log" >&2; exit 1; }
start() { "$SETUP" "$@" > "$T/log" 2>&1 || fail "the setup ended with an error"; }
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
    ! "$SETUP" --accent '#9141ac' > "$T/log" 2>&1 || fail "it did not say that going back failed"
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

# The same for one of this program.
preview
bash -c 'exec -a "/usr/lib/workspace/workspace-setup" sleep 60' & open=$!
for _ in $(seq 1 50); do grep -q 'workspace-setup' "/proc/$open/cmdline" && break; sleep 0.1; done
note "$open" '{"mine": "before"}' '{"mine": "preview"}'
start
[ "$(cat "$CFG")" = '{"mine": "preview"}' ] && [ -e "$UNDO" ] || fail "the preview of an open setup was undone"
kill "$open"; wait "$open" 2>/dev/null || true

# The computer restarted, and the new wizard has the number of the old one.
preview
( note "$BASHPID" '{"mine": "before"}' '{"mine": "preview"}'; exec "$SETUP" ) > "$T/log" 2>&1 || fail "the setup ended with an error"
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
WORKSPACE_CONFIG="$T/locked/config.json" "$SETUP" --non-interactive --preset garden > "$T/log" 2>&1 || true
[ "$(cat "$T/locked/config.json")" = '{}' ] || fail "the test could write the config after all"
[ "$(cat "$DOTS/theme.css")" = '/* mine */' ] || fail "the theme of a layout stayed without its config"
chmod 755 "$T/locked"

# Without the file behind the link, the answers go on top of what the desktop runs on.
rm -f "$DOTS/config.json"
start --non-interactive --accent '#9141ac'
[ -L "$CFG" ] && grep -q '9141ac' "$DOTS/config.json" && grep -q '"bars"' "$DOTS/config.json" || fail "the layout in use was lost"

# A loop stays as it is.
ln -sfn "$CFG" "$CFG"
"$SETUP" --non-interactive --accent '#9141ac' --preset garden > "$T/log" 2>&1 || true
[ -L "$CFG" ] || fail "a link that leads nowhere was replaced"
[ "$(cat "$DOTS/theme.css")" = '/* mine */' ] || fail "the theme changed, and the config could not"

# A dry run writes nothing at all, and nothing is there before the first write.
rm -rf "$T/dry"; mkdir -p "$T/dry"
( export HOME="$T/dry" XDG_CONFIG_HOME="$T/dry/config" XDG_STATE_HOME="$T/dry/state" XDG_DATA_HOME="$T/dry/data" XDG_CACHE_HOME="$T/dry/cache"
  "$SETUP" --dry-run --non-interactive --preset garden --theme dark --accent '#9141ac' ) > "$T/log" 2>&1 || fail "the dry run failed"
[ -z "$(find "$T/dry" -mindepth 1 ! -path "*/glib-2.0*" ! -name keyfile -print -quit)" ] || fail "a dry run wrote: $(find "$T/dry" -mindepth 1)"

# Without options it appears once: not with a config of one's own, and not again.
rm -f "$CFG" "$THEME" "$XDG_STATE_HOME/workspace/first-run-done"
printf '%s' '{"mine": true}' > "$CFG"
start
grep -q 'a config already exists' "$T/log" && [ -e "$XDG_STATE_HOME/workspace/first-run-done" ] || fail "an own config was not left alone"
start
grep -q 'already run' "$T/log" || fail "it would appear twice"

# Whole runs of the old version and this one end in the same files.
if [ -n "$OLD" ]; then
    one() { # FOLDER BASELINE-FILE-OR-NOTHING PROGRAM...
        local dir="$T/$1" base="$2"; shift 2
        rm -rf "$dir"; mkdir -p "$dir/config/workspace"
        [ -z "$base" ] || cp "$base" "$dir/config/workspace/config.json"
        ( export HOME="$dir" XDG_CONFIG_HOME="$dir/config" XDG_STATE_HOME="$dir/state" XDG_DATA_HOME="$dir/data" XDG_CACHE_HOME="$dir/cache"
          # A bus of its own: the old version needs one to switch the style.
          dbus-run-session --config-file="$BUS" -- "$@" ) > "$dir/log" 2>&1 || fail "$* failed: $(cat "$dir/log")"
    }
    printf '%s' '{"version": 1, "own": [1.0, 2.5, "ü"], "shell": {"accent": "#ed5b00"}, "layout": {"gap": 12}}' > "$T/rich.json"
    printf '%s' '{ broken' > "$T/broken.json"
    DEFAULT="$(dirname "$OLD")/../config/config.default.json"
    BUS="$(dirname "$OLD")/../workspace-core/src/agent/bus.conf"
    count=0
    extras=("" "--theme dark --accent #9141ac --wallpaper /w.jpg --only-primary" "--no-only-primary")
    for base in "" "$DEFAULT" "$T/rich.json" "$T/broken.json"; do
        for preset in "$(dirname "$OLD")"/../config/presets/*.json; do
            preset="$(basename "$preset" .json)"
            # Every layout from every start, and the options take turns. All their
            # combinations are compared in parity.rs, which is much faster.
            extra="${extras[$((count % 3))]}"
            # shellcheck disable=SC2086
            one old "$base" gjs -m "$OLD" --non-interactive --preset "$preset" $extra
            # shellcheck disable=SC2086
            one new "$base" "$SETUP" --non-interactive --preset "$preset" $extra
            for file in config/workspace/config.json config/workspace/theme.css config/workspace/config.json.bad; do
                if [ -e "$T/old/$file" ] || [ -e "$T/new/$file" ]; then
                    cmp "$T/old/$file" "$T/new/$file" || fail "$file differs: $preset $extra from '$base'"
                fi
            done
            count=$((count + 1))
        done
    done
    echo "same: $count whole runs end in the same files"
fi

echo "undo: all checks passed"
