#!/usr/bin/env bash
# The login session publishes the same theme to the compositor, the portal and
# clients that load images themselves. An explicit environment value wins.
if [ -z "${XCURSOR_THEME:-}" ] && command -v gsettings >/dev/null 2>&1; then
    _ct=$(timeout 2 gsettings get org.gnome.desktop.interface cursor-theme 2>/dev/null | tr -d "'")
    case "$_ct" in
        ''|.|..|*[!A-Za-z0-9._+-]*) ;;
        *) export XCURSOR_THEME="$_ct" ;;
    esac
fi
if [ -z "${XCURSOR_SIZE:-}" ] && command -v gsettings >/dev/null 2>&1; then
    _cs=$(timeout 2 gsettings get org.gnome.desktop.interface cursor-size 2>/dev/null)
    case "$_cs" in
        ''|*[!0-9]*) ;;
        *) [ "$_cs" -ge 8 ] && [ "$_cs" -le 256 ] && export XCURSOR_SIZE="$_cs" ;;
    esac
fi
unset _ct _cs
