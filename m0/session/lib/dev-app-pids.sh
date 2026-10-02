# Apps launched in a dev-supervisor session. Sourced by dev-supervisor.sh.
#
# Without app.slice the shell starts each app in a session of its own (setsid),
# so a bar or wallpaper restart leaves it running. That also takes it out of
# the process groups the supervisor kills at shutdown. The launch helper
# (m0/the-launcher/apps.js) therefore appends "<pid> <starttime>" to the file
# named by THESHELL_APP_PIDS_FILE, and the supervisor stops those apps at
# shutdown. The start time (field 22 of /proc/<pid>/stat) tells a recorded app
# apart from an unrelated process that later got the same pid.

# Field 22 of /proc/<pid>/stat (start time in clock ticks since boot), or
# nothing when the process is gone. The command name (field 2) may hold spaces
# and parentheses, so the fields are read after its last ')'.
dev_app_start_time() {
    local pid="$1" stat rest
    case "$pid" in '' | *[!0-9]*) return 1 ;; esac
    read -r stat 2>/dev/null <"/proc/$pid/stat" || return 1
    rest=${stat##*) }
    # shellcheck disable=SC2086 # split the fixed-format fields on purpose
    set -- $rest
    # $1 is field 3 (state), so field 22 is $20.
    [ -n "${20:-}" ] || return 1
    printf '%s\n' "${20}"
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
dev_app_pids_prune_finish() {
    local file="$1" pid start
    [ -e "$file.prune" ] || return 0
    (
        umask 077
        while read -r pid start _; do
            dev_app_alive "$pid" "$start" && printf '%s %s\n' "$pid" "$start"
        done <"$file.prune" >>"$file"
    )
    rm -f "$file.prune"
}

# Stopping is two calls around the supervisor's grace period:
#   dev_app_pids_term FILE SNAPSHOT   SIGTERM, and note who to SIGKILL later
#   dev_app_pids_kill SNAPSHOT        SIGKILL whatever of that is still there
#   dev_app_pids_clear FILE SNAPSHOT  remove the files
# Every signal goes to a pid whose start time was checked first. Never a
# pattern, never an unverified pid.

# SIGTERM every recorded app whose start time still matches. An app started
# through setsid leads its own process group, so the group gets the signal and
# a terminal's shell goes with it. SNAPSHOT receives "<pid> <starttime>" for
# each verified app and each member of its group, taken before the SIGTERM:
# a member whose leader exits on SIGTERM while it ignores the signal is no
# longer reachable through the leader, but it is through the snapshot.
dev_app_pids_term() {
    local file="$1" snap="$2" f pid start stat pgid leaders=" " d
    ( umask 077 && : >"$snap" ) 2>/dev/null || return 0
    for f in "$file.prune" "$file"; do
        [ -e "$f" ] || continue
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
                printf '%s %s\n' "$pid" "$start" >>"$snap"
                kill -TERM "$pid" 2>/dev/null
            fi
        done <"$f"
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
                *" ${3:-x} "*) printf '%s %s\n' "${d#/proc/}" "${20:-}" >>"$snap" ;;
            esac
        done
        for pid in $leaders; do kill -TERM -- "-$pid" 2>/dev/null; done
    fi
    return 0
}

# SIGKILL every snapshot entry that is still the same process: an app that
# ignored SIGTERM through the grace period.
dev_app_pids_kill() {
    local snap="$1" pid start
    [ -e "$snap" ] || return 0
    while read -r pid start _; do
        dev_app_alive "$pid" "$start" && kill -KILL "$pid" 2>/dev/null
    done <"$snap"
    return 0
}

dev_app_pids_clear() {
    rm -f "$1" "$1.prune" "$2"
}
