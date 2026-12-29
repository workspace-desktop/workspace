#!/usr/bin/env bash
# The keyboard of the system for workspace-core. It reads XKB_DEFAULT_* and has a US
# keyboard without them. A layout that is already in the environment wins. Options from
# there stay, and those of the system come after them.
# An older version of Workspace may have left these words there.
case "${XKB_DEFAULT_LAYOUT:-}" in '(unset)'|n/a) unset XKB_DEFAULT_LAYOUT ;; esac
if [ -z "${XKB_DEFAULT_LAYOUT:-}" ] && command -v localectl >/dev/null 2>&1; then
    _kb_status=$(timeout 5 localectl status 2>/dev/null)
    # A setting without a value is "(unset)", in older versions of systemd "n/a".
    _kb_get() {
        local value
        value=$(printf '%s\n' "$_kb_status" | sed -n "s/^ *$1: *//p" | tr -d ' ')
        case "$value" in '(unset)'|n/a) ;; *) printf '%s' "$value" ;; esac
    }
    _kb_layout=$(_kb_get 'X11 Layout')
    _kb_variant=$(_kb_get 'X11 Variant')
    _kb_options=$(_kb_get 'X11 Options')
    _kb_console=$(_kb_get 'VC Keymap')
    _kb_map=${WORKSPACE_KBD_MODEL_MAP:-/usr/share/systemd/kbd-model-map}
    if [ -z "$_kb_layout" ] && [ -n "$_kb_console" ] && [ -r "$_kb_map" ]; then
        # Only the text console has a layout, for example on Arch after an installation
        # by hand. systemd has a table with the desktop layout of each console layout.
        while read -r _kb_name _kb_l _ _kb_v _kb_o _; do
            [ "$_kb_name" = "$_kb_console" ] || continue
            _kb_layout=$_kb_l
            _kb_variant=${_kb_v#-}
            _kb_options=${_kb_o#-}
            break
        done < "$_kb_map"
        _kb_switch=
    else
        case "$_kb_layout/,$_kb_options,${XKB_DEFAULT_OPTIONS:-}" in
            *,*/*,grp:*) _kb_switch=1 ;;
            *) _kb_switch= ;;
        esac
    fi
    # These have no Latin letters, and a Latin password could not be typed on the lock
    # screen. US comes first, and both Shift keys together switch. A layout of the system
    # that already has a key for this stays as it is.
    case "$_kb_switch${_kb_layout%%,*}/$_kb_variant" in
        ara/*|bg/*|by/*|ge/*|gr/*|il/*|kh/*|kz/*|mk/*|rs/|ru/*|tj/*|ua/*)
            _kb_layout=us,${_kb_layout%%,*}
            _kb_variant=
            _kb_options=${_kb_options:+$_kb_options,}grp:shifts_toggle ;;
    esac
    case "$_kb_layout$_kb_variant$_kb_options" in *[!A-Za-z0-9_,:.\(\)+-]*) _kb_layout= ;; esac
    if [ -n "$_kb_layout" ]; then
        export XKB_DEFAULT_LAYOUT="$_kb_layout"
        [ -n "${XKB_DEFAULT_VARIANT:-}" ] || [ -z "$_kb_variant" ] || export XKB_DEFAULT_VARIANT="$_kb_variant"
        for _kb_o in ${_kb_options//,/ }; do
            # Ctrl+Alt+Backspace ends an X server. Here it would only take the key from apps.
            case ",terminate:ctrl_alt_bksp,${XKB_DEFAULT_OPTIONS:-}," in
                *",$_kb_o,"*) ;;
                *) export XKB_DEFAULT_OPTIONS="${XKB_DEFAULT_OPTIONS:+$XKB_DEFAULT_OPTIONS,}$_kb_o" ;;
            esac
        done
    fi
    unset -f _kb_get
fi
unset _kb_status _kb_switch _kb_layout _kb_variant _kb_options _kb_console _kb_map _kb_name _kb_l _kb_v _kb_o
