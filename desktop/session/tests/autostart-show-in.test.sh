#!/usr/bin/env bash
# Tests the dev supervisor's autostart filter: OnlyShowIn and NotShowIn compare
# whole desktop names against every name in XDG_CURRENT_DESKTOP. Runs the real
# functions from dev-supervisor.sh with a fake `gio` that only records which
# entries it was asked to launch. Starts nothing else.
#   bash desktop/session/tests/autostart-show-in.test.sh
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
SUPERVISOR="$HERE/../../dev-supervisor.sh"

FAILS=0
fail() { echo "FAIL: $*" >&2; FAILS=$((FAILS + 1)); }
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# Pull the two functions out of the supervisor without running any of it.
eval "$(awk '/^(listed_desktop|launch_autostart)\(\) \{/,/^\}/' "$SUPERVISOR")"
declare -F listed_desktop >/dev/null || { echo "FAIL: listed_desktop not found" >&2; exit 1; }
declare -F launch_autostart >/dev/null || { echo "FAIL: launch_autostart not found" >&2; exit 1; }

mkdir -p "$TMP/bin" "$TMP/config/autostart"
cat >"$TMP/bin/gio" <<'EOF'
#!/bin/sh
[ "$1" = launch ] && basename "$2" .desktop >>"$LAUNCHED"
EOF
chmod +x "$TMP/bin/gio"
export PATH="$TMP/bin:$PATH" XDG_CONFIG_HOME="$TMP/config" LAUNCHED="$TMP/launched"
unset WORKSPACE_NO_AUTOSTART

entry() { # name, then extra lines
    local name="$1"; shift
    { printf '[Desktop Entry]\nType=Application\nName=%s\nExec=true\n' "$name"; printf '%s\n' "$@"; } \
        >"$TMP/config/autostart/$name.desktop"
}
entry plain
entry only-workspace 'OnlyShowIn=Workspace;'
entry only-gnome 'OnlyShowIn=GNOME;'
entry only-prefix 'OnlyShowIn=Work;'
entry only-longer 'OnlyShowIn=WorkspaceX;'
entry only-second 'OnlyShowIn=KDE;Workspace'
entry not-workspace 'NotShowIn=Workspace;'
entry not-prefix 'NotShowIn=Work;'
entry not-gnome 'NotShowIn=GNOME;'

run() { # XDG_CURRENT_DESKTOP value: prints the sorted launched names
    : >"$LAUNCHED"
    AUTOSTART_PIDS=""
    XDG_CURRENT_DESKTOP="$1" launch_autostart >/dev/null
    local p
    for p in $AUTOSTART_PIDS; do wait "$p"; done
    sort "$LAUNCHED" | tr '\n' ' '
}

got=$(run Workspace)
want="not-gnome not-prefix only-second only-workspace plain "
[ "$got" = "$want" ] || fail "Workspace: launched '$got', want '$want'"

# A desktop list in XDG_CURRENT_DESKTOP: any of its names counts.
got=$(run 'GNOME:Workspace')
want="not-prefix only-gnome only-second only-workspace plain "
[ "$got" = "$want" ] || fail "GNOME:Workspace: launched '$got', want '$want'"

# The substring match let "Work" and "WorkspaceX" through; whole names do not.
XDG_CURRENT_DESKTOP=Workspace listed_desktop 'Work;' && fail "'Work' matched 'Workspace'"
XDG_CURRENT_DESKTOP=Work listed_desktop 'Workspace;' && fail "'Workspace' matched 'Work'"
XDG_CURRENT_DESKTOP=Workspace listed_desktop ';;Workspace;' || fail "empty list items broke the match"
XDG_CURRENT_DESKTOP=Workspace listed_desktop '*' && fail "a glob in the list matched"

# No current desktop: OnlyShowIn entries stay hidden, NotShowIn ones start.
got=$(run '')
want="not-gnome not-prefix not-workspace plain "
[ "$got" = "$want" ] || fail "empty desktop: launched '$got', want '$want'"

if [ "$FAILS" -gt 0 ]; then
    echo "$FAILS failure(s)" >&2
    exit 1
fi
echo "autostart-show-in: all passed"
