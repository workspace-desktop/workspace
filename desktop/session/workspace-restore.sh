#!/usr/bin/env bash
# Put the shell's configuration back to a snapshot.
#
# The point of this being a script and not only a settings page: when the arrangement is
# bad enough that the session will not start, the settings page is on the desktop that is
# failing. This runs from a TTY.
#
#   workspace-restore              list the snapshots
#   workspace-restore latest       the most recent one
#   workspace-restore good         the most recent one from a session that stayed up
#   workspace-restore <name>       a specific one, by directory name
#   workspace-restore --snapshot   take one now, before trying something
set -eu

# A package has it in /usr/bin as a link.
HERE="$(cd "$(dirname "$(readlink -f "$0")")" && pwd)"
for cand in "$HERE/snapshot.sh" "$HERE/lib/snapshot.sh"; do
    if [ -r "$cand" ]; then . "$cand"; break; fi
done
if ! command -v snapshot_latest >/dev/null 2>&1; then
    echo "workspace-restore: cannot find snapshot.sh next to this script" >&2
    exit 1
fi

put_back() {
    local rc=0
    snapshot_restore "$1" || rc=$?
    case "$rc" in
        0) echo "restored $(basename "$1")" ;;
        2) echo "restored only some of the files of $(basename "$1")" >&2 ;;
        *) echo "restore failed" >&2; exit 1 ;;
    esac
    echo "Log out and back in for it to take effect."
    exit "$rc"
}

case "${1:-list}" in
    --snapshot|-s)
        d="$(snapshot_take manual)" || { echo "nothing to snapshot" >&2; exit 1; }
        echo "saved $(basename "$d")"
        ;;
    list)
        if [ ! -d "$SNAP_ROOT" ] || [ -z "$(ls -A "$SNAP_ROOT" 2>/dev/null)" ]; then
            echo "No snapshots yet."
            echo "One is taken automatically once a session has stayed up for two minutes."
            exit 0
        fi
        echo "Snapshots (newest last), in $SNAP_ROOT:"
        # shellcheck disable=SC2012  # names are ours and contain no newlines
        while IFS= read -r d; do
            [ -n "$d" ] || continue
            printf '  %-32s %s\n' "$d" "$(cat "$SNAP_ROOT/$d/.reason" 2>/dev/null || echo '?')"
        done <<EOF
$(ls -1 "$SNAP_ROOT" | sort)
EOF
        echo
        echo "Restore one with:  $(basename "$0") <name>   (or 'good' for the newest working one)"
        ;;
    latest|good|pre-restore|manual)
        want="$1"
        [ "$want" = latest ] && want=""
        target="$(snapshot_latest "$want")"
        [ -n "$target" ] || { echo "no snapshot matching '${1}'" >&2; exit 1; }
        put_back "$target"
        ;;
    *)
        target="$SNAP_ROOT/$1"
        [ -d "$target" ] || { echo "no such snapshot: $1" >&2; exit 1; }
        put_back "$target"
        ;;
esac
