#!/usr/bin/env bash
# Snapshots of the shell's configuration, and the way back to one.
#
# Workspace keeps its entire arrangement in four small files. Every one of them can be
# edited from the UI, from a profile, from a preset, or by hand — and a bad enough edit
# takes the desktop with it: a config that empties the bars removes the power menu, and
# a compositor that will not start removes everything.
#
# There are already guards against particular versions of that (a display arrangement
# that blanks every monitor is refused, an unparseable config is kept aside, an empty bar
# rebuilds itself a bounded number of times). This is the general one: a copy of the
# whole set from when things worked, and one command to go back to it.
#
# Sourced by the session wrapper and by workspace-restore.

SNAP_CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/workspace"
# Where each file actually LIVES. $WORKSPACE_CONFIG and $WORKSPACE_THEME redirect the
# config and the theme, and every other component honours them — a snapshot that read
# and wrote the XDG paths regardless would quietly protect a file the session is not
# using, and "restored" without touching the broken one.
snap_target() {
    case "$1" in
        config.json)     printf '%s\n' "${WORKSPACE_CONFIG:-$SNAP_CONFIG_DIR/config.json}" ;;
        theme.css)       printf '%s\n' "${WORKSPACE_THEME:-$SNAP_CONFIG_DIR/theme.css}" ;;
        displays.json)   printf '%s\n' "${WORKSPACE_DISPLAYS:-$SNAP_CONFIG_DIR/displays.json}" ;;
        workspaces.json) printf '%s\n' "${WORKSPACE_WORKSPACES:-$SNAP_CONFIG_DIR/workspaces.json}" ;;
        *)               printf '%s\n' "$SNAP_CONFIG_DIR/$1" ;;
    esac
}
# Where a restore writes: the end of the links, so a linked dotfile (stow, chezmoi) stays
# a link. The file does not have to exist yet. Fails when the links lead nowhere, and then
# nothing may be written: a loop, more than the 40 links that the kernel follows, or a
# folder on the way that is none or is closed. resolvePath() in workspace-theme/config-path.js
# is the same. It also fails for a line break in a path, which $(...) would cut off at the end.
snap_dest() {
    local rest cur name n to nl
    nl='
'
    rest="$(snap_target "$1")"
    case "$rest" in /*) ;; *) rest="$PWD/$rest" ;; esac
    cur=/
    n=0
    while [ -n "$rest" ]; do
        case "$rest" in *"$nl"*) return 1 ;; */) rest="$rest." ;; esac
        name="${rest%%/*}"
        rest="${rest#"$name"}"
        rest="${rest#/}"
        if [ ! -d "$cur" ] || [ ! -x "$cur" ]; then
            # A folder that is missing can still be made, but . and .. need one.
            case "$name" in .|..) return 1 ;; esac
            [ ! -e "$cur" ] || return 1
        fi
        case "$name" in
            ''|.) ;;
            ..) cur="$(dirname "$cur")" ;;
            *)
                if [ -L "${cur%/}/$name" ]; then
                    n=$((n + 1))
                    [ "$n" -le 40 ] || return 1
                    to="$(readlink "${cur%/}/$name" && echo .)" || return 1
                    to="${to%??}"
                    case "$to" in /*) cur=/ ;; esac
                    case "$to" in */) to="$to." ;; esac
                    rest="$to${rest:+/$rest}"
                else
                    cur="${cur%/}/$name"
                fi
                ;;
        esac
    done
    printf '%s\n' "$cur"
}
SNAP_ROOT="${XDG_STATE_HOME:-$HOME/.local/state}/workspace/snapshots"
# The four files that ARE the arrangement. Anything else under the config dir is either
# derived or belongs to something that can rebuild it.
#
# Emitted one per line and read back line-wise rather than held in a space-separated
# string. `for f in $VAR` splits on whitespace in bash and does NOT in zsh, where the
# whole list arrives as a single filename — so a snapshot taken by a zsh-invoked script
# copied nothing, reported success, and would have been restored over a working config.
snap_files() {
    printf '%s\n' config.json displays.json theme.css workspaces.json
}
# Keep this many. Enough to step back past a bad afternoon, small enough that nobody
# has to think about the disk: these are a few KB each.
SNAP_KEEP=10

# snapshot_take <reason>  — reason is a bare word, e.g. "good" or "pre-profile".
snapshot_take() {
    # EVERY variable is local. snapshot_restore holds the source directory in `dir` and
    # calls this function first, to keep a copy of what it is about to replace — without
    # `local` that call reassigns the caller's `dir`, and the restore then copies the
    # snapshot it just took of the BROKEN state back over itself and reports success.
    local reason dir copied f src protect name n
    reason="${1:-manual}"
    # A directory prune must never remove: the restore path takes a snapshot of what it
    # is about to replace, and that eleventh snapshot would otherwise prune the oldest —
    # which is exactly the one being restored when you reach back that far. The command
    # then failed AND had deleted the point you asked for.
    protect="${2:-}"
    case "$reason" in *[!a-zA-Z0-9_-]*) reason=manual ;; esac
    # umask 077: the state directory is private (see the session wrapper), and this
    # may be the call that creates it.
    (umask 077 && mkdir -p "$SNAP_ROOT") 2>/dev/null || return 1
    # A second point with the same reason in the same second gets a folder of its own.
    name="$SNAP_ROOT/$(date -u +%Y%m%d-%H%M%S)-$reason"
    dir="$name"
    n=1
    until (umask 077 && mkdir "$dir") 2>/dev/null; do
        n=$((n + 1))
        [ -e "$dir" ] && [ "$n" -le 100 ] || return 1
        dir="$name-$n"
    done
    copied=0
    while IFS= read -r f; do
        src="$(snap_target "$f")"
        if [ -f "$src" ]; then
            cp -p "$src" "$dir/$f" 2>/dev/null && copied=$((copied + 1))
        elif [ ! -e "$src" ] && snap_dest "$f" >/dev/null; then
            # A file that did not exist is part of the arrangement too (a stock
            # theme is no theme.css): a restore takes a created one away again.
            # Behind links that lead nowhere there may be a file, so that is not one.
            printf '%s\n' "$f" >> "$dir/.absent" 2>/dev/null || true
        fi
    done <<EOF
$(snap_files)
EOF
    # A snapshot of nothing is not a restore point; it is a trap that would wipe the
    # config it claims to protect.
    if [ "$copied" = 0 ]; then
        rm -f "$dir/.absent" 2>/dev/null
        rmdir "$dir" 2>/dev/null
        return 1
    fi
    printf '%s\n' "$reason" > "$dir/.reason" 2>/dev/null || true
    snapshot_prune "$protect"
    printf '%s\n' "$dir"
}

# Drop the oldest beyond SNAP_KEEP. Names sort chronologically, so `ls` is the order.
snapshot_prune() {
    local old protect n
    protect="${1:-}"
    [ -d "$SNAP_ROOT" ] || return 0
    n=$(ls -1 "$SNAP_ROOT" 2>/dev/null | wc -l)
    # shellcheck disable=SC2012  # names are ours and contain no newlines
    # Oldest first, until the count is within the limit, and never the protected one.
    # Skipping it WITHOUT going on to the next candidate left the history one over the
    # limit — and the next prune then deleted the second-oldest, losing a newer point to
    # protect an older one. The loop runs in this shell (here-doc, not a pipe) so `n`
    # actually counts down.
    while IFS= read -r old; do
        [ "$n" -le "$SNAP_KEEP" ] && break
        [ -n "$old" ] || continue
        if [ -n "$protect" ] && [ "$SNAP_ROOT/$old" = "$protect" ]; then
            continue
        fi
        rm -rf "$SNAP_ROOT/$old" && n=$((n - 1))
    done <<EOF
$(ls -1 "$SNAP_ROOT" 2>/dev/null | sort)
EOF
    return 0
}

# snapshot_latest [reason] — newest snapshot, optionally of one reason. Empty if none.
snapshot_latest() {
    local want d
    want="${1:-}"
    [ -d "$SNAP_ROOT" ] || return 0
    # shellcheck disable=SC2012
    # Read line-wise, not `for d in $(ls)`: that splits on whitespace in bash and not
    # in zsh, where the whole listing arrives as a single word and nothing is ever found.
    while IFS= read -r d; do
        [ -n "$d" ] || continue
        [ -d "$SNAP_ROOT/$d" ] || continue
        if [ -z "$want" ] || [ "$(cat "$SNAP_ROOT/$d/.reason" 2>/dev/null)" = "$want" ]; then
            printf '%s\n' "$SNAP_ROOT/$d"
            return 0
        fi
    done <<EOF
$(ls -1 "$SNAP_ROOT" 2>/dev/null | sort -r)
EOF
    return 0
}

# snapshot_restore <dir> — put a snapshot back, keeping a copy of what it replaced.
# Ends with 1 when nothing went back, and with 2 when only some of the files did.
snapshot_restore() {
    local dir restored refused f dest kept tmp
    dir="$1"
    [ -d "$dir" ] || return 1
    # The state being replaced is itself worth keeping: restoring the wrong snapshot
    # should not be the thing there is no way back from.
    kept="$(snapshot_take "pre-restore" "$dir" 2>/dev/null)" || kept=""
    restored=0
    refused=0
    while IFS= read -r f; do
        # Counted as refused until it is back.
        refused=$((refused + 1))
        if [ -f "$dir/$f" ]; then
            dest="$(snap_dest "$f")" || { echo "the links at $(snap_target "$f") lead nowhere; not restored" >&2; continue; }
            # Behind a link is a file of the user's own, which may be the only copy.
            if [ "$dest" != "$(snap_target "$f")" ] && [ -e "$dest" ]; then
                [ -n "$kept" ] && cmp -s "$dest" "$kept/$f" || { echo "$dest could not be saved first; not restored" >&2; continue; }
            fi
            mkdir -p "$(dirname "$dest")" 2>/dev/null || true
            # mktemp takes a free name, and closes the file to others until it has the mode
            # of the one it replaces.
            tmp="$(mktemp "$dest.restore-XXXXXX" 2>/dev/null)" || tmp=
            if [ -z "$tmp" ]; then
                false
            elif [ -e "$dest" ]; then
                cp "$dir/$f" "$tmp" 2>/dev/null && chmod --reference="$dest" "$tmp" 2>/dev/null
            else
                cp -p "$dir/$f" "$tmp" 2>/dev/null
            fi && mv -fT "$tmp" "$dest" 2>/dev/null || {
                [ -z "$tmp" ] || rm -f "$tmp"
                echo "$dest could not be written; not restored" >&2
                continue
            }
            restored=$((restored + 1))
        elif [ -f "$dir/.absent" ] && grep -qx "$f" "$dir/.absent" 2>/dev/null; then
            # Absent when the point was taken: remove what was created since, once the
            # point taken just now has a copy of it.
            dest="$(snap_target "$f")"
            if [ -e "$dest" ]; then
                dest="$(snap_dest "$f")" || { echo "the links at $(snap_target "$f") lead nowhere; not removed" >&2; continue; }
                [ -n "$kept" ] && cmp -s "$dest" "$kept/$f" || { echo "$dest could not be saved first; not removed" >&2; continue; }
                rm -f "$dest" 2>/dev/null || { echo "$dest could not be removed" >&2; continue; }
            fi
            restored=$((restored + 1))
        fi
        refused=$((refused - 1))
    done <<EOF
$(snap_files)
EOF
    [ "$restored" -gt 0 ] || return 1
    [ "$refused" = 0 ] || return 2
}
