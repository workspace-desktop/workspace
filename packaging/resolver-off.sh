#!/bin/sh
# Packages run this before they are removed. It takes Workspace's DNS resolver out of
# the NetworkManager profiles and then stops it. Exit code 1 means a profile still
# needs the running resolver, so the package has to stay.
ADDRESS=127.0.0.60
UNIT=workspace-resolver.service

command -v systemctl > /dev/null 2>&1 || exit 0
# Switched off by hand, it can still be in a profile. Then there is nothing to keep.
on=1
systemctl -q is-enabled "$UNIT" 2> /dev/null || systemctl -q is-active "$UNIT" 2> /dev/null || on=

get() { nmcli -g "$1" connection show uuid "$2"; }
failed=
changed=
if command -v nmcli > /dev/null 2>&1; then
    if profiles=$(nmcli -g UUID connection show 2> /dev/null); then
        for id in $profiles; do
            servers=$(get ipv4.dns "$id") || { failed="$failed $id"; continue; }
            case ",$(echo "$servers" | tr -d ' ')," in *",$ADDRESS,"*) ;; *) continue ;; esac
            set -- -ipv4.dns "$ADDRESS"
            # Settings also turned the network's own servers off. With another server
            # in the list somebody changed the profile since, so the rest is theirs.
            if [ "$servers" = "$ADDRESS" ]; then
                set -- "$@" ipv4.ignore-auto-dns no
                [ -n "$(get ipv6.dns "$id")" ] || set -- "$@" ipv6.ignore-auto-dns no
            fi
            nmcli connection modify uuid "$id" "$@" || { failed="$failed $id"; continue; }
            changed=1
            name=$(get connection.id "$id")
            echo "$name no longer uses the DNS resolver of Workspace."
            if [ "$servers" = "$ADDRESS" ] && [ "$(get ipv4.method "$id")" = manual ]; then
                echo "$name has a fixed address and now no DNS server. Add one in your network settings."
            fi
            # The profile is right by now. A device that can't take it over while it
            # runs does so when it connects again.
            for device in $(get GENERAL.DEVICES "$id" 2> /dev/null | tr ',' ' '); do
                nmcli device reapply "$device" > /dev/null || echo "Reconnect $device to use its new DNS servers."
            done
        done
        [ -z "$changed" ] || echo 'Your DNS servers from before are in ~/.local/state/theshell/dns-previous.json.'
    else
        failed=' NetworkManager'
    fi
fi
[ -n "$on" ] || exit 0
if [ -n "$failed" ]; then
    echo "These could not leave the DNS resolver of Workspace:$failed" >&2
    echo 'Turn the resolver off in Settings, under DNS. Then remove the package again.' >&2
    echo "Or run \"systemctl disable --now $UNIT\" first. Names no longer resolve on them after that." >&2
    exit 1
fi
systemctl disable --now "$UNIT"
