# Apps launched in a dev-supervisor session. Sourced by dev-supervisor.sh.
#
# Without app.slice the shell starts each app in a session of its own (setsid),
# so a bar or wallpaper restart leaves it running. That also takes it out of
# the process groups the supervisor kills at shutdown. The launch helper
# (desktop/workspace-launcher/apps.js) therefore appends "<pid> <starttime>" to the file
# named by WORKSPACE_APP_PIDS_FILE, and the supervisor stops those apps at
# shutdown. The start time (field 22 of /proc/<pid>/stat) tells a recorded app
# apart from an unrelated process that later got the same pid.

# "<starttime> <pgid>": fields 22 (start time in clock ticks since boot) and 5
# of /proc/<pid>/stat, or nothing when the process is gone. The command name
# (field 2) may hold spaces and parentheses, so the fields are read after its
# last ')'.
dev_app_ids() {
    local pid="$1" stat rest IFS=' '
    case "$pid" in '' | *[!0-9]*) return 1 ;; esac
    read -r stat 2>/dev/null <"/proc/$pid/stat" || return 1
    rest=${stat##*) }
    # shellcheck disable=SC2086 # split the fixed-format fields on purpose
    set -- $rest
    # $1 is field 3 (state), so field 5 is $3 and field 22 is $20.
    [ -n "${20:-}" ] && [ -n "${3:-}" ] || return 1
    printf '%s %s\n' "${20}" "$3"
}

# The start time alone.
dev_app_start_time() {
    local ids
    ids=$(dev_app_ids "$1") || return 1
    printf '%s\n' "${ids%% *}"
}

# True when the recorded pid is still the process that was recorded.
dev_app_alive() {
    local now
    now=$(dev_app_start_time "$1") || return 1
    [ "$now" = "$2" ]
}

# Create the record file, private to this user.
dev_app_pids_init() {
    local file="$1"
    ( umask 077 && : >"$file" ) 2>/dev/null
}

# Drop entries whose process is gone or whose pid now belongs to another
# process. The file is renamed first and its live entries appended back, so a
# launch recorded during the prune lands in the new file instead of being lost
# to an overwrite. A writer appends one short line per launch and closes the
# file, so by the time the next loop iteration reads the renamed copy nobody
# still holds it open.
dev_app_pids_prune_begin() {
    local file="$1"
    [ -s "$file" ] || return 0
    [ -e "$file.prune" ] && return 0
    mv -f "$file" "$file.prune" 2>/dev/null
}
# The .prune copy goes only once every live entry is back in the record: when
# the append fails (a full disk), it stays, and dev_app_pids_term still reads it.
dev_app_pids_prune_finish() {
    local file="$1" pid start
    [ -e "$file.prune" ] || return 0
    (
        umask 077
        while read -r pid start _; do
            if dev_app_alive "$pid" "$start"; then
                printf '%s %s\n' "$pid" "$start" || exit 1
            fi
        done <"$file.prune" >>"$file"
    ) 2>/dev/null && rm -f "$file.prune"
}

# Stopping is two calls around the supervisor's grace period, then cleanup:
#   dev_app_pids_term FILE   SIGTERM, and note who to SIGKILL later
#   dev_app_pids_kill        SIGKILL whatever of that is still there
#   dev_app_pids_clear FILE  remove the record
# The list between the two signal passes lives in DEV_APP_PIDS_SNAPSHOT, a
# shell variable, not a file: a full or unwritable runtime dir at shutdown must
# not cost a single signal. Every signal goes to a pid whose start time was
# checked first. Never a pattern, never an unverified pid.
DEV_APP_PIDS_SNAPSHOT=""
# The process groups the SIGTERM pass signalled, as " <pgid> <pgid> ".
DEV_APP_PIDS_LEADERS=" "

# SIGTERM every recorded app whose start time still matches. An app started
# through setsid leads its own process group, so the group gets the signal and
# a terminal's shell goes with it. The snapshot gets "<pid> <starttime>" for
# each verified app and each member of its group, taken before the SIGTERM: a
# member whose leader exits on SIGTERM while it ignores the signal is no longer
# reachable through the leader, but it is through the snapshot. A record file
# that cannot be read is skipped; the other one is still used.
dev_app_pids_term() {
    local file="$1" f pid start stat pgid leaders=" " d IFS=' ' nl='
'
    DEV_APP_PIDS_SNAPSHOT=""
    DEV_APP_PIDS_LEADERS=" "
    for f in "$file.prune" "$file"; do
        [ -r "$f" ] || continue
        while read -r pid start _; do
            dev_app_alive "$pid" "$start" || continue
            read -r stat 2>/dev/null <"/proc/$pid/stat" || continue
            # shellcheck disable=SC2086
            set -- ${stat##*) }
            pgid="${3:-}" # field 5
            if [ "$pgid" = "$pid" ]; then
                leaders="$leaders$pid "
            else
                # Not a group leader (no setsid on this system): only itself.
                DEV_APP_PIDS_SNAPSHOT="$DEV_APP_PIDS_SNAPSHOT$pid $start$nl"
                kill -TERM "$pid" 2>/dev/null
            fi
        done 2>/dev/null <"$f"
    done
    if [ "$leaders" != " " ]; then
        # Group members, from one pass over /proc. A group id cannot be handed
        # out again while its group still has a member, and each leader was
        # just verified, so these groups are the recorded apps' own.
        for d in /proc/[0-9]*; do
            read -r stat 2>/dev/null <"$d/stat" || continue
            # shellcheck disable=SC2086
            set -- ${stat##*) }
            case "$leaders" in
                *" ${3:-x} "*) DEV_APP_PIDS_SNAPSHOT="$DEV_APP_PIDS_SNAPSHOT${d#/proc/} ${20:-}$nl" ;;
            esac
        done
        for pid in $leaders; do kill -TERM -- "-$pid" 2>/dev/null; done
    fi
    DEV_APP_PIDS_LEADERS="$leaders"
    return 0
}

# SIGKILL every snapshot entry that is still the same process: an app that
# ignored SIGTERM through the grace period. When that entry is still in one of
# the groups the SIGTERM pass signalled, the whole group gets SIGKILL too, which
# reaches a process forked during the grace period. The group id is still that
# app's group: an id is not handed out again while its group has a member, and
# the entry just verified is one. A group whose snapshot entries have all
# exited is not signalled, as nothing then proves the id was not reused.
# Split on newlines in the shell itself: a here-document may need a temp file,
# and this has to work with no writable disk at all.
dev_app_pids_kill() {
    local entry pid start ids pgid killed=" " IFS='
'
    # shellcheck disable=SC2086 # split on newlines on purpose
    set -- $DEV_APP_PIDS_SNAPSHOT
    IFS=' '
    for entry in "$@"; do
        pid=${entry%% *}
        start=${entry#* }
        ids=$(dev_app_ids "$pid") || continue
        [ "${ids%% *}" = "$start" ] || continue
        pgid=${ids#* }
        case "$DEV_APP_PIDS_LEADERS" in
            *" $pgid "*)
                case "$killed" in
                    *" $pgid "*) ;;
                    *)
                        kill -KILL -- "-$pgid" 2>/dev/null
                        killed="$killed$pgid "
                        ;;
                esac
                ;;
        esac
        kill -KILL "$pid" 2>/dev/null
    done
    DEV_APP_PIDS_SNAPSHOT=""
    DEV_APP_PIDS_LEADERS=" "
    return 0
}

dev_app_pids_clear() {
    rm -f "$1" "$1.prune" 2>/dev/null
    return 0
}
