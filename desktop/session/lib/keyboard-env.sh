#!/usr/bin/env bash
# The keyboard of the system for workspace-core. It reads XKB_DEFAULT_* and has a US
# keyboard without them. A layout that is already in the environment wins.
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
    fi
    # Ctrl+Alt+Backspace ends an X server. Here it would only take the key from apps.
    _kb_options=,$_kb_options,
    _kb_options=${_kb_options//,terminate:ctrl_alt_bksp,/,}
    _kb_options=${_kb_options#,}
    _kb_options=${_kb_options%,}
    case "$_kb_layout$_kb_variant$_kb_options" in
        *[!A-Za-z0-9_,:.+-]*) ;;
        *)
            if [ -n "$_kb_layout" ]; then
                export XKB_DEFAULT_LAYOUT="$_kb_layout"
                [ -n "${XKB_DEFAULT_VARIANT:-}" ] || [ -z "$_kb_variant" ] || export XKB_DEFAULT_VARIANT="$_kb_variant"
                [ -n "${XKB_DEFAULT_OPTIONS:-}" ] || [ -z "$_kb_options" ] || export XKB_DEFAULT_OPTIONS="$_kb_options"
            fi ;;
    esac
    unset -f _kb_get
fi
unset _kb_status _kb_layout _kb_variant _kb_options _kb_console _kb_map _kb_name _kb_l _kb_v _kb_o
