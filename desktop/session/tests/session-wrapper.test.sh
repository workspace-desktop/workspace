#!/usr/bin/env bash
# workspace-systemd-session.sh against a fake systemctl, in a temporary HOME:
#   - the state directory ends up 0700 and session.log 0600, also when an older
#     install left them 0755/0644;
#   - DISPLAY=:12 is published only when workspace-x11.socket came up, and is
#     scrubbed otherwise;
#   - with snapd installed, its desktop folder is appended to XDG_DATA_DIRS once;
#   - the display manager hears once that the session has its screen;
#   - a new user gets the default config and the Workspace theme, nobody else does;
#   - the password store that the login opened is taken over.
# Nothing reaches the real user manager.
#
#   bash desktop/session/tests/session-wrapper.test.sh
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
WRAPPER="$HERE/../workspace-systemd-session.sh"
T="$(mktemp -d)"
trap '[ -n "${KEEP:-}" ] || rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

# A PATH with only these tools, so whether xwayland-satellite is installed is ours
# to decide (the host may have one in /usr/bin).
mkdir -p "$T/bin"
for tool in bash env date stat mv mkdir chmod sed tr seq sleep id basename rm cat timeout grep cp touch; do
    ln -s "$(command -v "$tool")" "$T/bin/$tool"
done
cat > "$T/bin/systemctl" <<'FAKE'
#!/usr/bin/env bash
echo "systemctl $*" >> "$CALLS"
case "$*" in
    "--user import-environment"*XCURSOR_THEME*) echo "cursor $XCURSOR_THEME $XCURSOR_SIZE" >> "$CALLS" ;;
esac
case "$*" in
    "--user import-environment"*QT_QPA_PLATFORMTHEME*) echo "qt-theme ${QT_QPA_PLATFORMTHEME:-unset}" >> "$CALLS" ;;
esac
# The keyboard: MANAGER_XKB_* are values from environment.d. What a login adds stays in
# $CALLS.manager, over several logins.
kept="$CALLS.manager"; touch "$kept"
for n in XKB_DEFAULT_LAYOUT XKB_DEFAULT_VARIANT XKB_DEFAULT_OPTIONS WORKSPACE_SYSTEM_KEYBOARD; do
    case "$* " in
        "--user import-environment "*" $n "*) sed -i "/^$n=/d" "$kept"; echo "$n=${!n}" >> "$kept" ;;
        "--user unset-environment "*" $n "* | "--user unset-environment $n "*) sed -i "/^$n=/d" "$kept" ;;
        "--user show-environment ")
            own=MANAGER_${n/_DEFAULT/}
            v=$(sed -n "s/^$n=//p" "$kept"); v=${v:-${!own:-}}
            case "$v" in *'('*) v="\$'$v'" ;; esac
            [ -z "$v" ] || echo "$n=$v" ;;
    esac
done
case "$*" in
    "--user show-environment")
        [ -n "${MANAGER_DATA_DIRS:-}" ] && echo "XDG_DATA_DIRS=$MANAGER_DATA_DIRS"
        [ -n "${MANAGER_QT_THEME:-}" ] && echo "QT_QPA_PLATFORMTHEME=$MANAGER_QT_THEME"
        exit 0 ;;
    "--user import-environment"*XDG_DATA_DIRS*) echo "data-dirs ${XDG_DATA_DIRS:-unset}" >> "$CALLS"; exit 0 ;;
    "--user is-active --quiet workspace-x11.socket") [ "${X11_ACTIVE:-$X11_UP}" = 1 ] && exit 0; exit 3 ;;
    "--user start workspace-x11.socket") [ "$X11_UP" = 1 ] && exit 0; exit 1 ;;
    "--user start workspace-session.target") [ "${TARGET_FAIL:-0}" = 1 ] && exit 1; exit 0 ;;
    "--user is-active --quiet gnome-keyring-daemon.socket") [ "${KEYRING_SOCKET:-0}" = 1 ] && exit 0; exit 3 ;;
    "--user is-active"*) exit 3 ;;
    # RELAUNCH_FAIL=n: the first n updates of the relaunch marker fail.
    "--user set-environment WORKSPACE_CORE_RELAUNCH="*)
        [ "$(grep -c 'set-environment WORKSPACE_CORE_RELAUNCH=' "$CALLS")" -le "${RELAUNCH_FAIL:-0}" ] && exit 1
        exit 0 ;;
    "--user unset-environment WORKSPACE_CORE_RELAUNCH") [ "${UNSET_FAIL:-0}" = 1 ] && exit 1; exit 0 ;;
    "--user show -p Result"*)
        # CRASHES=n: the compositor crashes n times before a clean exit.
        n=$(grep -c 'start --wait workspace-compositor.service' "$CALLS")
        # NO_ANSWER=1: the user manager is gone.
        [ "${NO_ANSWER:-0}" = 1 ] && exit 1
        if [ "$n" -le "${CRASHES:-0}" ]; then echo exit-code; else echo success; fi ;;
    "--user show -p ExecMainStatus"*) [ "${NO_ANSWER:-0}" = 1 ] || echo 0 ;;
esac
exit 0
FAKE
cat > "$T/bin/dbus-update-activation-environment" <<'FAKE'
#!/usr/bin/env bash
echo "dbus $* DISPLAY=${DISPLAY:-unset}" >> "$CALLS"
# DBUS_FAIL=1: every D-Bus update fails (a timeout ends the same way).
[ "${DBUS_FAIL:-0}" = 1 ] && exit 1
exit 0
FAKE
printf '#!/bin/sh\nexit 0\n' > "$T/bin/xwayland-satellite"
printf '#!/bin/sh\nexit 1\n' > "$T/bin/localectl"
printf '#!/bin/sh\necho "busctl $*" >> "$CALLS"\nexit 1\n' > "$T/bin/busctl"
chmod +x "$T/bin/systemctl" "$T/bin/dbus-update-activation-environment" \
    "$T/bin/xwayland-satellite" "$T/bin/localectl" "$T/bin/busctl"

run_wrapper() { # $1 = whether the socket comes up, $2 = 1 if the target start fails
    rm -f "$T/calls"
    local rc=0
    env -i PATH="$T/bin" HOME="$T/home" CALLS="$T/calls" X11_UP="$1" TARGET_FAIL="${2:-0}" \
        ${X11_ACTIVE:+X11_ACTIVE="$X11_ACTIVE"} CRASHES="${CRASHES:-0}" DBUS_FAIL="${DBUS_FAIL:-0}" \
        WORKSPACE_SNAP_DESKTOP_DIR="${SNAP_DIR:-$T/no-snapd}" ${MANAGER_DATA_DIRS:+MANAGER_DATA_DIRS="$MANAGER_DATA_DIRS"} \
        ${HOST_DATA_DIRS:+XDG_DATA_DIRS="$HOST_DATA_DIRS"} \
        NO_ANSWER="${NO_ANSWER:-0}" RELAUNCH_FAIL="${RELAUNCH_FAIL:-0}" UNSET_FAIL="${UNSET_FAIL:-0}" \
        XDG_RUNTIME_DIR="$T/run" DISPLAY=:0 bash "$WRAPPER" >/dev/null 2>"$T/err" || rc=$?
    if [ "${2:-0}" = 1 ]; then
        [ "$rc" = 1 ] || fail "a failed target start exited $rc, want 1"
    else
        [ "$rc" = 0 ] || fail "wrapper exited $rc (X11_UP=$1)"
    fi
}
# Line number of the first call matching $1 (empty when none).
first() { grep -n -- "$1" "$T/calls" | head -1 | cut -d: -f1; }
last() { grep -n -- "$1" "$T/calls" | tail -1 | cut -d: -f1; }

# --- pointer theme --------------------------------------------------------------
# GNOME's cursor settings reach apps that only read XCURSOR_THEME/XCURSOR_SIZE.
cat > "$T/bin/gsettings" <<'FAKE'
#!/usr/bin/env bash
case "$*" in
    "get org.gnome.desktop.interface cursor-theme") echo "${CURSOR_THEME_OUT:-'macOS-White'}" ;;
    "get org.gnome.desktop.interface cursor-size") echo "${CURSOR_SIZE_OUT:-32}" ;;
    *) exit 1 ;;
esac
FAKE
chmod +x "$T/bin/gsettings"
mkdir -p "$T/run" "$T/home/.local/lib/workspace"
ln -s "$HERE/../lib/cursor-env.sh" "$T/home/.local/lib/workspace/cursor-env.sh"
cursor_run() { # extra env assignments as arguments
    rm -f "$T/calls"
    env -i PATH="$T/bin" HOME="$T/home" CALLS="$T/calls" X11_UP=1 TARGET_FAIL=0 CRASHES=0 DBUS_FAIL=0 \
        XDG_RUNTIME_DIR="$T/run" "$@" bash -c 'bash "$0"; echo "rc=$?"' "$WRAPPER" >/dev/null 2>"$T/err"
}
imports() { grep 'systemctl --user import-environment' "$T/calls" | head -1; }
: > "$T/run/workspace-compositor-started"
cursor_run XDG_SESSION_ID=27
[ ! -e "$T/run/workspace-compositor-started" ] || fail "stale compositor marker at login"
grep -q 'set-environment WORKSPACE_LOGIN_SESSION=27$' "$T/calls" || fail "missing login session id"
grep -q 'unset-environment WORKSPACE_LOGIN_SESSION$' "$T/calls" || fail "logout left the session id behind"
imports | grep -qw XCURSOR_THEME || fail "XCURSOR_THEME not published from GNOME's cursor-theme"
imports | grep -qw XCURSOR_SIZE || fail "XCURSOR_SIZE not published from GNOME's cursor-size"
grep -qx 'cursor macOS-White 32' "$T/calls" || fail "cursor values did not reach systemd"
grep '^dbus --systemd ' "$T/calls" | grep -q 'XCURSOR_THEME XCURSOR_SIZE' || fail "missing cursor values in D-Bus"
cursor_run XCURSOR_THEME=Adwaita XCURSOR_SIZE=48 XCURSOR_PATH=/custom/icons
grep -qx 'cursor Adwaita 48' "$T/calls" || fail "login replaced explicit cursor settings"
imports | grep -qw XCURSOR_PATH || fail "custom icon path did not reach the compositor"
# A theme name with shell or path characters, or a size out of range, is not exported.
cursor_run CURSOR_THEME_OUT="'a;rm -rf x'" CURSOR_SIZE_OUT=4096
imports | grep -qw XCURSOR_THEME && fail "an unsafe cursor theme name was published"
imports | grep -qw XCURSOR_SIZE && fail "an out-of-range cursor size was published"
# Without gsettings nothing is published, and the login goes on.
mv "$T/bin/gsettings" "$T/gsettings.off"
cursor_run
imports | grep -qw XCURSOR_THEME && fail "XCURSOR_THEME published without gsettings"
grep -q 'start workspace-session.target' "$T/calls" || fail "a missing gsettings blocked the login"
mv "$T/gsettings.off" "$T/bin/gsettings"

# --- the portal at logout -------------------------------------------------------
# It ends with the session on NixOS alone, and not while the user has another desktop.
cat > "$T/bin/loginctl" <<'FAKE'
#!/usr/bin/env bash
case "$*" in
    show-user*) echo "27 ${OTHER:+28}" ;;
    "show-session 27 "*) printf 'Type=wayland\nClass=user\nState=active\n' ;;
    "show-session 28 "*) printf '%s\n' $OTHER ;;
esac
FAKE
chmod +x "$T/bin/loginctl"
portal() { # $1 = whether it has to stop, then assignments
    local want="$1" got=no; shift
    cursor_run XDG_SESSION_ID=27 "$@"
    grep -q 'user stop xdg-desktop-portal.service' "$T/calls" && got=yes
    [ "$got" = "$want" ] || fail "portal stopped: $got, want $want ($*)"
}
portal no WORKSPACE_NIXOS_FILE="$T/missing"
portal yes WORKSPACE_NIXOS_FILE="$T/bin/bash"
portal no WORKSPACE_NIXOS_FILE="$T/bin/bash" OTHER="Type=x11 Class=user State=online"
portal yes WORKSPACE_NIXOS_FILE="$T/bin/bash" OTHER="Type=x11 Class=user State=closing"
portal yes WORKSPACE_NIXOS_FILE="$T/bin/bash" OTHER="Type=tty Class=user State=active"
portal yes WORKSPACE_NIXOS_FILE="$T/bin/bash" OTHER="Type=unspecified Class=manager State=active"

# --- keyboard layout ------------------------------------------------------------
# The layout comes from localectl. When only the console has one, systemd's table says
# which one belongs to it. $1 is what localectl prints, the rest are assignments.
ln -s "$HERE/../lib/keyboard-env.sh" "$T/home/.local/lib/workspace/keyboard-env.sh"
cat > "$T/kbd-model-map" <<'MAP'
# consolelayout	xlayout	xmodel	xvariant	xoptions	bcp47
de		de	pc105	-		terminate:ctrl_alt_bksp	de-DE
de-nodead	de	pc105	nodeadkeys	terminate:ctrl_alt_bksp	-
cz-us-qwertz	cz,us	pc105	-		terminate:ctrl_alt_bksp,grp:shifts_toggle,grp_led:scroll	-
ru		ru,us	pc105	-		terminate:ctrl_alt_bksp,grp:shifts_toggle,grp_led:scroll	ru
ge		ge,us	pc105	-		terminate:ctrl_alt_bksp	ka
tj_alt-UTF8	tj	pc105	-		terminate:ctrl_alt_bksp	tg
sr-cy		rs	pc105	-		terminate:ctrl_alt_bksp	sr
sr-latin	rs	pc105	latin		terminate:ctrl_alt_bksp	sr-Latn
MAP
keys() { # $1 = localectl's output, $2 = what has to reach the compositor, then assignments
    [ -n "${LASTING:-}" ] || rm -f "$T/calls.manager"
    local out="$1" want="$2"; shift 2
    printf '#!%s/bash\ncat <<"OUT"\n%s\nOUT\n' "$T/bin" "$out" > "$T/bin/localectl"
    cursor_run WORKSPACE_KBD_MODEL_MAP="$T/kbd-model-map" "$@"
    local got v
    got=$(env PATH="$T/bin" CALLS="$T/calls" "$@" bash "$T/bin/systemctl" --user show-environment \
        | sed -n "s/^XKB_DEFAULT_//p" | sed "s/\\$'\(.*\)'/\1/" | tr '\n' ' ')
    [ "${got% }" = "$want" ] || fail "keyboard: want '$want', got: $got"
}
console() { printf 'System Locale: LANG=C\n    VC Keymap: %s\n   X11 Layout: %s' "$1" "$2"; }
keys "$(console us 'fr')
  X11 Variant: oss
  X11 Options: compose:menu,terminate:ctrl_alt_bksp" 'LAYOUT=fr VARIANT=oss OPTIONS=compose:menu'
keys "$(console de '(unset)')" 'LAYOUT=de'
keys "$(console de-nodead 'n/a')" 'LAYOUT=de VARIANT=nodeadkeys'
keys "$(console cz-us-qwertz '(unset)')" 'LAYOUT=cz,us OPTIONS=grp:shifts_toggle,grp_led:scroll'
keys "$(console sr-latin '(unset)')" 'LAYOUT=rs VARIANT=latin'
# Without Latin letters nobody could type a Latin password on the lock screen.
keys "$(console ru '(unset)')" 'LAYOUT=us,ru OPTIONS=grp:shifts_toggle,grp_led:scroll'
for layout in ge:ge tj_alt-UTF8:tj sr-cy:rs; do
    keys "$(console "${layout%:*}" '(unset)')" "LAYOUT=us,${layout#*:} OPTIONS=grp:shifts_toggle"
done
# The same for a layout of the system, as "localectl set-keymap ge" writes it. One with a
# key that switches stays as it is.
keys "$(console ge ge,us)" 'LAYOUT=us,ge OPTIONS=grp:shifts_toggle'
keys "$(console ru ru)
  X11 Options: grp:caps_toggle" 'LAYOUT=us,ru OPTIONS=grp:caps_toggle,grp:shifts_toggle'
keys "$(console ru ru)
  X11 Variant: tt" 'LAYOUT=us,ru VARIANT=,tt OPTIONS=grp:shifts_toggle'
keys "$(console ru ru)" 'LAYOUT=us,ru VARIANT=,tt OPTIONS=grp:shifts_toggle' MANAGER_XKB_VARIANT=tt
# The user's variant list was for other layouts. environment.d cannot be unset, so a comma replaces it.
keys "$(console ge ge,us)" 'LAYOUT=us,ge VARIANT=, OPTIONS=grp:shifts_toggle' MANAGER_XKB_VARIANT=,intl
keys "$(console ge ge,us)" 'LAYOUT=us,ge VARIANT=, OPTIONS=grp:shifts_toggle' XKB_DEFAULT_VARIANT=,intl
keys "$(console ua ua)
  X11 Variant: crh" 'LAYOUT=ua VARIANT=crh'
keys "$(console ru ru,us)
  X11 Options: terminate:ctrl_alt_bksp,grp:alt_shift_toggle" 'LAYOUT=ru,us OPTIONS=grp:alt_shift_toggle'
keys "$(console ru ru,us)" 'LAYOUT=ru,us OPTIONS=grp:caps_toggle' XKB_DEFAULT_OPTIONS=grp:caps_toggle
# Options from the environment stay, and the keys that switch are still there.
keys "$(console ge '(unset)')" 'LAYOUT=us,ge OPTIONS=caps:escape,grp:shifts_toggle' XKB_DEFAULT_OPTIONS=caps:escape
keys "$(console de '(unset)')" 'LAYOUT=de OPTIONS=caps:escape' XKB_DEFAULT_OPTIONS=caps:escape
keys "$(console ru '(unset)')" 'LAYOUT=us,ru OPTIONS=grp:shifts_toggle,caps:escape,grp_led:scroll' MANAGER_XKB_OPTIONS=grp:shifts_toggle,caps:escape
keys "$(console us 'us(intl)')" 'LAYOUT=us(intl)'
# environment.d, which only the user manager reads, wins like the login's environment.
keys "$(console de-nodead '(unset)')" 'LAYOUT=us VARIANT=colemak' MANAGER_XKB_LAYOUT=us MANAGER_XKB_VARIANT=colemak
keys "$(console de de)" 'LAYOUT=us(intl)' "MANAGER_XKB_LAYOUT=us(intl)"
grep '^dbus ' "$T/calls" | grep -q XKB_DEFAULT && fail "keyboard values reached D-Bus"
# Several logins with a user manager that stays. GDM hands its environment to the session.
again() { local v=(); mapfile -t v < "$T/calls.manager"; LASTING=1 keys "$1" "$2" "${v[@]}" "${@:3}"; }
keys "$(console de-nodead '(unset)')" 'LAYOUT=de VARIANT=nodeadkeys'
again "$(console de-nodead '(unset)')" 'LAYOUT=de VARIANT=nodeadkeys'
again "$(console de '(unset)')" 'LAYOUT=de'
again "$(console ge '(unset)')" 'LAYOUT=us,ge OPTIONS=grp:shifts_toggle'
again "$(console de '(unset)')" 'LAYOUT=de OPTIONS=caps:escape' MANAGER_XKB_OPTIONS=caps:escape
again "$(console ge '(unset)')" 'LAYOUT=us,ge OPTIONS=caps:escape,grp:shifts_toggle' MANAGER_XKB_OPTIONS=caps:escape
again "$(console de '(unset)')" 'LAYOUT=de OPTIONS=caps:escape' MANAGER_XKB_OPTIONS=caps:escape
again "$(console '(unset)' '(unset)')" ''
# A layout from ~/.profile stays the user's, however often they log in.
again "$(console de '(unset)')" 'LAYOUT=us' XKB_DEFAULT_LAYOUT=us
again "$(console de '(unset)')" 'LAYOUT=us' XKB_DEFAULT_LAYOUT=us
# An older version published "(unset)" as a layout.
for map in de:LAYOUT=de klingon:; do
    printf 'XKB_DEFAULT_LAYOUT=(unset)\n' > "$T/calls.manager"
    again "$(console "${map%%:*}" '(unset)')" "${map#*:}"
done
# Nothing known, a layout that is not in the table, or odd characters: no layout at all.
keys "$(console '(unset)' '(unset)')" ''
keys "$(console klingon '(unset)')" ''
keys "$(console de 'de;x')" ''
# A layout from the environment stays, without the variant of another one.
keys "$(console de-nodead '(unset)')" 'LAYOUT=us' XKB_DEFAULT_LAYOUT=us
printf '#!/bin/sh\nexit 1\n' > "$T/bin/localectl"

# --- Qt platform theme ----------------------------------------------------------
# Qt apps get the portal-reading theme, and logout takes it out of the manager.
cursor_run
grep -q '^qt-theme xdgdesktopportal$' "$T/calls" || fail "QT_QPA_PLATFORMTHEME=xdgdesktopportal not published"
grep -q 'unset-environment QT_QPA_PLATFORMTHEME$' "$T/calls" || fail "logout left our QT_QPA_PLATFORMTHEME behind"
grep -q '^dbus QT_QPA_PLATFORMTHEME= ' "$T/calls" || fail "logout left our QT_QPA_PLATFORMTHEME in D-Bus activation"
# The name that gives Blender its title bar goes the same way, but never to D-Bus,
# which can't forget it.
imports | grep -qw ORIGINAL_XDG_CURRENT_DESKTOP || fail "ORIGINAL_XDG_CURRENT_DESKTOP not published"
[ "$(last 'unset-environment ORIGINAL_XDG_CURRENT_DESKTOP$')" -gt "$(last 'start workspace-session.target')" ] \
    || fail "logout left ORIGINAL_XDG_CURRENT_DESKTOP behind"
grep '^dbus ' "$T/calls" | grep -q ORIGINAL_XDG_CURRENT_DESKTOP && fail "ORIGINAL_XDG_CURRENT_DESKTOP reached D-Bus"
# A theme the user set, in the session's environment or in the user manager's
# (environment.d), is neither replaced nor removed.
for who in QT_QPA_PLATFORMTHEME=qt6ct MANAGER_QT_THEME=kvantum; do
    cursor_run "$who"
    imports | grep -qw QT_QPA_PLATFORMTHEME && fail "the user's Qt theme was replaced ($who)"
    grep -q 'unset-environment QT_QPA_PLATFORMTHEME' "$T/calls" && fail "the user's Qt theme was removed ($who)"
    grep -q 'QT_QPA_PLATFORMTHEME=$\|QT_QPA_PLATFORMTHEME= ' "$T/calls" && fail "the user's Qt theme was cleared in D-Bus ($who)"
done
rm -rf "$T/home" "$T/run"

# --- permissions ----------------------------------------------------------------
state="$T/home/.local/state/workspace"
mkdir -p "$state" "$T/run"
chmod 0755 "$state"
: > "$state/session.log"; chmod 0644 "$state/session.log"
: > "$state/session.log.1"; chmod 0644 "$state/session.log.1"
run_wrapper 1
[ "$(stat -c %a "$state")" = 700 ] || fail "state dir is $(stat -c %a "$state"), want 700"
[ "$(stat -c %a "$state/session.log")" = 600 ] || fail "session.log is $(stat -c %a "$state/session.log")"
[ "$(stat -c %a "$state/session.log.1")" = 600 ] || fail "session.log.1 is $(stat -c %a "$state/session.log.1")"
grep -q 'workspace session start' "$state/session.log" || fail "no start marker in the log"
# The hardware check reads these lines, so their shape is fixed.
line='^=== workspace session %s: 20[0-9-]*T[0-9:]*Z boot=[0-9a-f]{8} pid=[0-9]+%s ===$'
lines() { # $1 = start, crash or end, $2 = the facts
    # shellcheck disable=SC2059
    grep -cE "$(printf "$line" "$1" "$2")" "$state/session.log" || true
}
[ "$(lines start '') $(lines crash '.*') $(lines end ' rc=0')" = "1 0 1" ] || fail "a normal session has not one start and one end: $(grep === "$state/session.log")"
CRASHES=2 run_wrapper 1
[ "$(lines start '') $(lines crash ' result=exit-code status=0') $(lines end ' rc=0')" = "2 2 2" ] || fail "two crashes are not in the log: $(grep === "$state/session.log")"
CRASHES=5 run_wrapper 1
RELAUNCH_FAIL=99 CRASHES=1 run_wrapper 1
[ "$(lines crash ' .*') $(lines end ' rc=0') $(lines end ' rc=0 gave_up=1')" = "8 2 2" ] || fail "the log does not tell that it gave up: $(grep === "$state/session.log")"
# In a shutdown the user manager can go first. That is no crash, and nothing gave up.
[ -f "$state/last-crash" ] || fail "a crash leaves no note for the next login"
mv "$state/last-crash" "$T/crash-note"
NO_ANSWER=1 RELAUNCH_FAIL=99 run_wrapper 1
[ ! -e "$state/last-crash" ] || fail "a shutdown leaves the note of a crash"
[ "$(lines crash ' .*') $(lines end ' rc=0') $(lines end ' rc=0 gave_up=1')" = "8 3 2" ] || fail "a shutdown counts as a crash: $(grep === "$state/session.log")"
run_wrapper 1 1
[ "$(lines start '') $(lines end ' rc=1')" = "6 1" ] || fail "a failed start is not in the log: $(grep === "$state/session.log")"

rm -rf "$T/home"
run_wrapper 1
[ "$(stat -c %a "$state")" = 700 ] || fail "new state dir is $(stat -c %a "$state")"
[ "$(stat -c %a "$state/session.log")" = 600 ] || fail "new session.log is $(stat -c %a "$state/session.log")"

# A symlinked log is replaced, not followed: nothing reaches the target, which keeps
# its mode, and the new log is a private regular file.
rm -f "$state/session.log"; : > "$T/elsewhere"; chmod 0644 "$T/elsewhere"
ln -s "$T/elsewhere" "$state/session.log"
run_wrapper 1
[ ! -s "$T/elsewhere" ] || fail "the wrapper wrote through a symlinked session.log"
[ "$(stat -c %a "$T/elsewhere")" = 644 ] || fail "the wrapper changed a symlink target's mode"
[ -f "$state/session.log" ] && [ ! -L "$state/session.log" ] || fail "a symlinked session.log was not replaced"
[ "$(stat -c %a "$state/session.log")" = 600 ] || fail "the replaced session.log is $(stat -c %a "$state/session.log")"

# A hard-linked log is unlinked, not appended to: the other name keeps its bytes and mode.
rm -f "$state/session.log"; printf 'keep\n' > "$T/linked"; chmod 0644 "$T/linked"
ln "$T/linked" "$state/session.log"
run_wrapper 1
[ "$(cat "$T/linked")" = keep ] || fail "the wrapper appended to a hard-linked session.log"
[ "$(stat -c %a "$T/linked")" = 644 ] || fail "the wrapper chmodded a hard-linked session.log"
[ "$(stat -c %h "$state/session.log")" = 1 ] || fail "a hard-linked session.log was not replaced"

# A FIFO at the log path must not block the login.
rm -f "$state/session.log"; mkfifo "$state/session.log"
rc=0; timeout 30 env -i PATH="$T/bin" HOME="$T/home" CALLS="$T/calls" X11_UP=1 TARGET_FAIL=0 CRASHES=0 \
    XDG_RUNTIME_DIR="$T/run" bash "$WRAPPER" >/dev/null 2>&1 || rc=$?
[ "$rc" = 0 ] || fail "a FIFO session.log blocked or failed the login (exit $rc)"
[ -f "$state/session.log" ] || fail "a FIFO session.log was not replaced"

# --- snap apps ------------------------------------------------------------------
# Without snapd, XDG_DATA_DIRS is not touched.
run_wrapper 1
grep -q 'data-dirs' "$T/calls" && fail "XDG_DATA_DIRS published without snapd"
mkdir -p "$T/snapd-desktop"
# The manager's list (flatpak's generator fills it) gains the snap folder at the end.
SNAP_DIR="$T/snapd-desktop" MANAGER_DATA_DIRS="/flatpak/exports/share:/usr/share" run_wrapper 1
grep -qx "data-dirs /flatpak/exports/share:/usr/share:$T/snapd-desktop" "$T/calls" \
    || fail "snap folder not appended to the manager's XDG_DATA_DIRS: $(grep data-dirs "$T/calls")"
# Already there: the list goes out unchanged, with no second copy.
SNAP_DIR="$T/snapd-desktop" MANAGER_DATA_DIRS="/usr/share:$T/snapd-desktop/" run_wrapper 1
grep -qx "data-dirs /usr/share:$T/snapd-desktop/" "$T/calls" || fail "snap folder added twice"
# A value the manager prints escaped is left alone: not replaced, not published.
SNAP_DIR="$T/snapd-desktop" MANAGER_DATA_DIRS="\$'/flatpak/exports/share\\n:/usr/share'" run_wrapper 1
grep -q 'data-dirs' "$T/calls" && fail "an escaped XDG_DATA_DIRS was replaced: $(grep data-dirs "$T/calls")"
SNAP_DIR="$T/snapd-desktop" MANAGER_DATA_DIRS="'/my apps/share:/usr/share'" run_wrapper 1
grep -q 'data-dirs' "$T/calls" && fail "a quoted XDG_DATA_DIRS was replaced: $(grep data-dirs "$T/calls")"
SNAP_DIR="$T/snapd-desktop" MANAGER_DATA_DIRS='"/my apps/share:/usr/share"' run_wrapper 1
grep -q 'data-dirs' "$T/calls" && fail "a double-quoted XDG_DATA_DIRS was replaced: $(grep data-dirs "$T/calls")"
# No list in the manager: the session's own, else the spec default.
SNAP_DIR="$T/snapd-desktop" HOST_DATA_DIRS="/host/share" run_wrapper 1
grep -qx "data-dirs /host/share:$T/snapd-desktop" "$T/calls" || fail "the session's XDG_DATA_DIRS was not used"
SNAP_DIR="$T/snapd-desktop" run_wrapper 1
grep -qx "data-dirs /usr/local/share:/usr/share:$T/snapd-desktop" "$T/calls" || fail "no default XDG_DATA_DIRS"

# --- DISPLAY --------------------------------------------------------------------
run_wrapper 1
scrub=$(first 'unset-environment DISPLAY$'); imp=$(first 'import-environment')
[ -n "$scrub" ] && [ "$scrub" -lt "$imp" ] || fail "a stale DISPLAY was not scrubbed first"
grep -q 'systemctl --user import-environment DISPLAY$' "$T/calls" || fail "DISPLAY not published"
grep -q 'dbus DISPLAY DISPLAY=:12' "$T/calls" || fail "DISPLAY not given to D-Bus activation"
# Published before the session target starts, so the compositor inherits it.
pub=$(grep -n 'import-environment DISPLAY$' "$T/calls" | head -1 | cut -d: -f1)
tgt=$(grep -n 'start workspace-session.target' "$T/calls" | head -1 | cut -d: -f1)
[ "$pub" -lt "$tgt" ] || fail "DISPLAY published after the session target started"
# The early bulk import must not carry DISPLAY.
grep 'import-environment' "$T/calls" | grep -v 'import-environment DISPLAY$' | grep -qw DISPLAY \
    && fail "DISPLAY went out with the early import"

# A stale DISPLAY=:12 from an earlier session is cleared from D-Bus activation
# before the reservation is attempted.
clear=$(first 'dbus DISPLAY= '); res=$(first 'start workspace-x11.socket')
[ -n "$clear" ] && [ "$clear" -lt "$res" ] || fail "D-Bus DISPLAY not cleared before reserving :12"
# The 20 s bulk update clears it as well, so one successful D-Bus call is enough,
# and the empty value --systemd sets in the user manager is unset right after.
bulk=$(first '^dbus --systemd ')
[ -n "$bulk" ] && sed -n "${bulk}p" "$T/calls" | grep -q ' DISPLAY= ' || fail "the bulk D-Bus update does not clear DISPLAY"
sed -n "$((bulk + 1))p" "$T/calls" | grep -qx 'systemctl --user unset-environment DISPLAY' \
    || fail "DISPLAY= from the bulk update was left in the user manager"

run_wrapper 0
grep -q 'import-environment DISPLAY$' "$T/calls" && fail "DISPLAY published without the socket"
grep -q 'DISPLAY=:12' "$T/calls" && fail "DISPLAY=:12 reached D-Bus without the socket"
# And cleared again after the failed reservation, before the target starts.
res=$(first 'start workspace-x11.socket'); tgt=$(first 'start workspace-session.target')
sed -n "${res},${tgt}p" "$T/calls" | grep -q '^dbus DISPLAY= ' \
    || fail "D-Bus DISPLAY not cleared after a failed reservation"

# A D-Bus update that always fails does not block the login. With :12 reserved a
# stale DISPLAY=:12 in D-Bus points at our own socket, so nothing is logged.
DBUS_FAIL=1 run_wrapper 1
grep -q 'start workspace-session.target' "$T/calls" || fail "a dead session bus blocked the login"
grep -q 'display :12 is not ours' "$T/err" && fail "warned about :12 while it was reserved"
# Without :12 the clear is retried and the failure logged, and the login goes on.
DBUS_FAIL=1 run_wrapper 0
grep -q 'start workspace-session.target' "$T/calls" || fail "a dead session bus blocked the login"
res=$(first 'start workspace-x11.socket'); tgt=$(first 'start workspace-session.target')
sed -n "${res},${tgt}p" "$T/calls" | grep -q '^dbus DISPLAY= ' \
    || fail "D-Bus DISPLAY clear not retried after a failed reservation"
grep -q 'display :12 is not ours and DISPLAY could not be cleared' "$T/err" \
    || fail "a stale D-Bus DISPLAY without :12 was not logged"
# A working bus logs nothing about it.
run_wrapper 0
grep -q 'reach another user' "$T/err" && fail "warned about D-Bus DISPLAY on a working bus"

# At logout DISPLAY leaves D-Bus activation before :12 is released.
run_wrapper 1
tgt=$(first 'start workspace-session.target'); stop=$(last 'stop workspace-session.target')
clear=$(grep -n '^dbus DISPLAY= ' "$T/calls" | cut -d: -f1 | awk -v t="$tgt" '$1 > t' | head -1)
[ -n "$clear" ] && [ "$clear" -lt "$stop" ] || fail "DISPLAY not cleared from D-Bus before :12 was released"
grep -q 'reach another user' "$T/err" && fail "warned at a normal logout"
# A clear that fails through logout is retried after the release and logged.
DBUS_FAIL=1 run_wrapper 1
grep -q 'before releasing display :12' "$T/err" || fail "a failed D-Bus clear at logout was not logged"

# A failed target start releases :12 and unpublishes DISPLAY everywhere.
run_wrapper 1 1
tgt=$(first 'start workspace-session.target')
stop=$(last 'stop workspace-x11.socket'); unset_=$(last 'unset-environment DISPLAY$'); clear=$(last 'dbus DISPLAY= ')
[ -n "$stop" ] && [ "$stop" -gt "$tgt" ] || fail "the X11 socket was left bound after a failed login"
[ -n "$unset_" ] && [ "$unset_" -gt "$tgt" ] || fail "DISPLAY left in the user manager after a failed login"
[ -n "$clear" ] && [ "$clear" -gt "$tgt" ] || fail "DISPLAY left in D-Bus activation after a failed login"

# A normal logout (the compositor exits cleanly) releases it too.
run_wrapper 1
tgt=$(first 'start workspace-session.target'); stop=$(last 'stop workspace-x11.socket')
[ -n "$stop" ] && [ "$stop" -gt "$tgt" ] || fail "the X11 socket was left bound after logout"

rm "$T/bin/xwayland-satellite"
run_wrapper 1
grep -q 'start workspace-x11.socket' "$T/calls" && fail "socket started without satellite"
grep -q 'import-environment DISPLAY$' "$T/calls" && fail "DISPLAY published without satellite"

# A socket start that returns 0 but leaves the unit inactive publishes nothing.
X11_ACTIVE=0 run_wrapper 1
grep -q 'import-environment DISPLAY$' "$T/calls" && fail "DISPLAY published for an inactive socket"

# A compositor crash relaunches without releasing :12: the socket outlives the
# compositor, so apps that already have DISPLAY=:12 keep a display that is ours.
CRASHES=1 run_wrapper 1
[ "$(grep -c 'start --wait workspace-compositor.service' "$T/calls")" = 2 ] || fail "no relaunch after a crash"
second=$(last 'start --wait workspace-compositor.service')
tgt=$(first 'start workspace-session.target')
sed -n "${tgt},${second}p" "$T/calls" | grep -q 'stop workspace-x11.socket\|unset-environment DISPLAY' \
    && fail "a compositor crash released :12 or unpublished DISPLAY"
sed -n "1,${second}p" "$T/calls" | grep -q 'reset-failed .*workspace-x11.socket' \
    || fail "the relaunch does not reset a failed X11 socket"

# --- a relaunch after a crash skips the intro ------------------------------------
# WORKSPACE_CORE_RELAUNCH is 0 for this login's first start (the user manager may
# still hold a 1 from a crashed session), 1 only between a crash and the next
# start, and cleared at logout.
CRASHES=1 run_wrapper 1
zero=$(first '--user set-environment WORKSPACE_CORE_RELAUNCH=0$'); tgt=$(first 'start workspace-session.target')
[ -n "$zero" ] && [ "$zero" -lt "$tgt" ] || fail "a stale WORKSPACE_CORE_RELAUNCH can reach the first start"
start1=$(first 'start --wait workspace-compositor.service'); start2=$(last 'start --wait workspace-compositor.service')
[ "$start1" -lt "$start2" ] || fail "the crashed compositor was not started again"
mark=$(first '--user set-environment WORKSPACE_CORE_RELAUNCH=1$')
[ -n "$mark" ] && [ "$start1" -lt "$mark" ] && [ "$mark" -lt "$start2" ] \
    || fail "the relaunch after a crash is not marked WORKSPACE_CORE_RELAUNCH=1"
[ "$(last 'unset-environment WORKSPACE_CORE_RELAUNCH$')" -gt "$start2" ] \
    || fail "WORKSPACE_CORE_RELAUNCH is left in the user manager after logout"
grep -q 'WORKSPACE_CORE_RELAUNCH' "$T/err" && fail "a marker that worked logged a failure"
run_wrapper 1
grep -q -- '--user set-environment WORKSPACE_CORE_RELAUNCH=1' "$T/calls" && fail "a session without a crash marked a relaunch"

# One failed update is retried, and nothing is logged.
RELAUNCH_FAIL=1 CRASHES=1 run_wrapper 1
[ "$(sed -n "1,${tgt}p" "$T/calls" | grep -c 'set-environment WORKSPACE_CORE_RELAUNCH=0$')" = 2 ] \
    || fail "a failed clear at login is not retried"
grep -q 'WORKSPACE_CORE_RELAUNCH' "$T/err" && fail "a retried marker logged a failure"

# A user manager that refuses every update: the login falls back to clearing the
# value. After a crash we must return to the greeter if we cannot start locked.
RELAUNCH_FAIL=99 CRASHES=1 run_wrapper 1
tgt=$(first 'start workspace-session.target')
[ "$(sed -n "1,${tgt}p" "$T/calls" | grep -c 'set-environment WORKSPACE_CORE_RELAUNCH=0$')" = 2 ] \
    || fail "the explicit 0 is not retried"
clear_in=$(first 'unset-environment WORKSPACE_CORE_RELAUNCH$')
[ -n "$clear_in" ] && [ "$clear_in" -lt "$tgt" ] || fail "no fallback clear when the 0 failed"
grep -q 'could not set WORKSPACE_CORE_RELAUNCH=0' "$T/err" || fail "a failed 0 was not logged"
start1=$(first 'start --wait workspace-compositor.service'); start2=$(last 'start --wait workspace-compositor.service')
[ "$start1" = "$start2" ] || fail "compositor restarted without the lock marker"
[ "$(sed -n "${start1},\$p" "$T/calls" | grep -c 'set-environment WORKSPACE_CORE_RELAUNCH=1$')" = 2 ] \
    || fail "a failed relaunch marker is not retried"
grep -q 'could not set WORKSPACE_CORE_RELAUNCH=1; cannot restart safely, returning to login' "$T/err" \
    || fail "a failed relaunch marker was not logged"
grep -q 'may start locked' "$T/err" && fail "a working fallback clear logged a failure"

RELAUNCH_FAIL=99 UNSET_FAIL=1 run_wrapper 1
grep -q 'could not clear WORKSPACE_CORE_RELAUNCH; this session may start locked' "$T/err" \
    || fail "a login that could neither set nor clear the marker did not say so"

# --- three crashes in a row bring the last good settings back ----------------------
for tool in ls sort wc readlink dirname mktemp cmp rmdir; do ln -s "$(command -v "$tool")" "$T/bin/$tool"; done
mkdir -p "$T/home/.local/lib/workspace"
ln -s "$HERE/../lib/snapshot.sh" "$T/home/.local/lib/workspace/snapshot.sh"
live="$T/home/.config/workspace"
good="$T/home/.local/state/workspace/snapshots/20260101-000000-good"
back="$T/home/.local/state/workspace/last-restore"
mkdir -p "$good"
echo good > "$good/.reason"
for case in all some none; do
    rm -rf "$live" "$back"; mkdir -p "$live"
    for file in config.json theme.css; do echo good > "$good/$file"; echo broken > "$live/$file"; done
    # A link to itself leads nowhere, so that file is refused.
    [ "$case" = all ] || ln -sfn theme.css "$live/theme.css"
    [ "$case" = none ] && ln -sfn config.json "$live/config.json"
    CRASHES=3 run_wrapper 1
    if [ "$case" = none ]; then
        grep -q 'could not restore' "$T/err" && [ ! -e "$back" ] || fail "a restore without a file was reported as one"
        continue
    fi
    [ "$(cat "$live/config.json")" = good ] || fail "the last good settings did not come back ($case)"
    grep -q "restored $case files" "$T/err" && grep -qx "files=$case" "$back" || fail "the log does not say that $case files went back"
done
rm -rf "$live" "$good" "$back"
rm -f "$T/home/.local/lib/workspace/snapshot.sh"

# --- default look for a new user ------------------------------------------------
# Before the first run, with no config anywhere, login copies config.default.json
# and the Workspace theme. Anyone with a config, a theme or a finished first run
# keeps what they have.
if [ -e /etc/xdg/workspace/config.json ]; then
    echo "session-wrapper: skipping the default look checks, this host has /etc/xdg/workspace/config.json"
else
    lib="$T/home/.local/lib/workspace/config"
    cfg="$T/home/.config/workspace"
    mkdir -p "$lib/themes"
    echo '{"version": 1, "layout": {"workspaceStrip": "top"}}' > "$lib/config.default.json"
    echo '/* Workspace. */' > "$lib/themes/workspace.css"
    rm -rf "$cfg" "$T/home/.local/state/workspace/first-run-done"
    run_wrapper 1
    cmp -s "$cfg/config.json" "$lib/config.default.json" || fail "a new user did not get the default config"
    cmp -s "$cfg/theme.css" "$lib/themes/workspace.css" || fail "a new user did not get the Workspace theme"
    # A user who emptied theme.css (the Stock theme) keeps it.
    : > "$cfg/theme.css"; echo '{"version": 1}' > "$cfg/config.json"
    run_wrapper 1
    [ ! -s "$cfg/theme.css" ] || fail "an empty theme.css was replaced"
    grep -q workspaceStrip "$cfg/config.json" && fail "an existing config was replaced"
    # A config without a theme: the theme is not added either.
    rm -f "$cfg/theme.css"
    run_wrapper 1
    [ ! -e "$cfg/theme.css" ] || fail "a theme was added to an existing config"
    # A finished first run keeps a deleted config deleted.
    rm -rf "$cfg"; mkdir -p "$T/home/.local/state/workspace"; : > "$T/home/.local/state/workspace/first-run-done"
    run_wrapper 1
    [ ! -e "$cfg/config.json" ] || fail "the default config came back after the first run"
    rm -f "$T/home/.local/state/workspace/first-run-done"
fi

# --- the setup wizard ------------------------------------------------------------
# It starts on the first login, and once more when a session ended in the middle of a
# preview, so that it can put the settings back.
state="$T/home/.local/state/workspace"
setup="$T/home/.local/lib/workspace/workspace-setup/run-setup.sh"
mkdir -p "$state" "$(dirname "$setup")" "$T/run"
printf '#!/usr/bin/env bash\necho ran >> %q\n' "$T/setup-ran" > "$setup"
chmod +x "$setup"
setup_ran() { # $1 = tenths of a second to wait
    for _ in $(seq 1 "$1"); do [ -s "$T/setup-ran" ] && return 0; sleep 0.1; done
    return 1
}
for case in 'first yes' 'done no' 'undo yes'; do
    rm -f "$T/setup-ran" "$state/first-run-done" "$state/setup-undo.json"
    case "$case" in
        done*) : > "$state/first-run-done" ;;
        undo*) : > "$state/first-run-done"; echo '{}' > "$state/setup-undo.json" ;;
    esac
    run_wrapper 1
    # The wizard waits for the display, which the wrapper takes away as it ends.
    rm -f "$T/run/wayland-0"
    python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$T/run/wayland-0"
    if [ "${case#* }" = yes ]; then
        setup_ran 50 || fail "the setup did not start (${case% *})"
    else
        setup_ran 10 && fail "the setup started again after it was done"
    fi
done
rm -f "$setup" "$state/first-run-done" "$state/setup-undo.json"

# The call runs in the background and may fail, as on every display manager but GDM.
run_wrapper 1
for _ in $(seq 1 50); do grep -q '^busctl' "$T/calls" && break; sleep 0.1; done
[ "$(grep -c '^busctl.*RegisterDisplay' "$T/calls")" = 1 ] || fail "the display manager was not told"

# --- the password store -----------------------------------------------------------
printf '#!/bin/sh\necho "keyring $*" >> "$CALLS"\n' > "$T/bin/gnome-keyring-daemon"
chmod +x "$T/bin/gnome-keyring-daemon"
# It runs in the background, so give it a moment.
taken() { for _ in $(seq 20); do grep '^keyring' "$T/calls" && return; sleep 0.1; done; }
cursor_run
[ -z "$(taken)" ] || fail "started a password store that the login did not open"
mkdir -p "$T/run/keyring"
python3 -c 'import socket, sys; socket.socket(socket.AF_UNIX).bind(sys.argv[1])' "$T/run/keyring/control"
cursor_run
[ "$(taken)" = "keyring --start --components=secrets" ] || fail "did not take over the password store"
cursor_run KEYRING_SOCKET=1
[ -z "$(taken)" ] || fail "touched the password store that systemd starts"

echo "session-wrapper: all checks passed"
