#!/usr/bin/env bash
# What a package does with the DNS resolver before it is removed. nmcli and systemctl
# are stand-ins that keep each profile in a folder.
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
WORK="$(mktemp -d)"; trap 'rm -rf "$WORK"' EXIT
mkdir "$WORK/bin"
cat > "$WORK/bin/systemctl" <<'S'
#!/bin/sh
case "$*" in
    '-q is-enabled '*|'-q is-active '*) [ -e "$DB/on" ] ;;
    'disable --now workspace-resolver.service') rm "$DB/on" ;;
    *) echo "systemctl $*" >> "$DB/unexpected"; exit 9 ;;
esac
S
cat > "$WORK/bin/nmcli" <<'S'
#!/bin/sh
[ ! -e "$DB/nm-down" ] || exit 8
case "$*" in
    '-g UUID connection show') ls "$DB/p" ;;
    '-g ipv6.dns connection show uuid '*) [ ! -e "$DB/p/$6/no-answer" ] || exit 1; cat "$DB/p/$6/$2" 2> /dev/null || true ;;
    '-e no -g DEVICE device') ls "$DB/d" ;;
    '-g IP4.DNS device show '*) cat "$DB/d/$5" ;;
    '-g '*' connection show uuid '*) cat "$DB/p/$6/$2" 2> /dev/null || true ;;
    'connection modify uuid '*)
        id=$4; shift 4
        [ ! -e "$DB/p/$id/locked" ] || exit 4
        while [ $# -gt 0 ]; do
            case "$1" in
                -ipv4.dns) sed -i "s/$2//; s/^, *//; s/, *\$//; s/, *,/,/" "$DB/p/$id/ipv4.dns" ;;
                *) echo "$2" > "$DB/p/$id/$1" ;;
            esac
            shift 2
        done ;;
    'device reapply '*)
        echo "$3" >> "$DB/reapplied"
        [ ! -e "$DB/busy" ] || exit 4
        echo 192.168.1.1 > "$DB/d/$3" ;;
    *) echo "nmcli $*" >> "$DB/unexpected"; exit 9 ;;
esac
S
chmod 755 "$WORK"/bin/*

fails=0
is() { # WHAT WANTED GOT
    if [ "$2" = "$3" ]; then echo "ok   $1"; else echo "FAIL $1: wanted '$2', got '$3'"; fails=1; fi
}
fresh() { DB="$WORK/$1"; export DB; mkdir -p "$DB/p" "$DB/d"; touch "$DB/on"; }
profile() { # ID DNS IGNORE4 DNS6 IGNORE6 METHOD
    mkdir "$DB/p/$1"
    echo "name-$1" > "$DB/p/$1/connection.id"
    echo "$2" > "$DB/p/$1/ipv4.dns"; echo "$3" > "$DB/p/$1/ipv4.ignore-auto-dns"
    [ -z "$4" ] || echo "$4" > "$DB/p/$1/ipv6.dns"
    echo "$5" > "$DB/p/$1/ipv6.ignore-auto-dns"
    echo "$6" > "$DB/p/$1/ipv4.method"
}
run() { code=0; OUT="$(PATH="$WORK/bin:$PATH" sh "$HERE/../resolver-off.sh" 2>&1)" || code=$?; }
now() { cat "$DB/p/$1/$2" 2> /dev/null || true; }
on() { [ -e "$DB/on" ] && echo on || echo off; }

fresh used
profile ours 127.0.0.60 yes '' yes auto
profile fixed 127.0.0.60 yes 2620:fe::fe yes manual
profile mixed '127.0.0.60, 9.9.9.9' yes 2620:fe::fe yes auto
profile four '127.0.0.60,9.9.9.9' yes '' yes auto
profile own 1.1.1.1 yes '' yes auto
profile near 127.0.0.601 yes '' yes auto
echo '9.9.9.9 | 127.0.0.60' > "$DB/d/wlan0"; echo 127.0.0.601 > "$DB/d/eth0"; echo > "$DB/d/p2p-dev-wlan0"
run
is 'the removal goes on' 0 "$code"
is 'the resolver is off' off "$(on)"
is 'our profile has no server of its own' '' "$(now ours ipv4.dns)"
is 'and asks the network again' no "$(now ours ipv4.ignore-auto-dns)"
is 'for IPv6 too' no "$(now ours ipv6.ignore-auto-dns)"
is 'only the device that uses the resolver takes the change over' wlan0 "$(cat "$DB/reapplied")"
is 'another server beside ours stays' 9.9.9.9 "$(now mixed ipv4.dns)"
is 'and is still the only one asked' yes "$(now mixed ipv4.ignore-auto-dns)"
is 'its IPv6 server stays the only one too' yes "$(now mixed ipv6.ignore-auto-dns)"
is 'nor does one without an IPv6 server ask the network' '9.9.9.9 yes yes' "$(now four ipv4.dns) $(now four ipv4.ignore-auto-dns) $(now four ipv6.ignore-auto-dns)"
is "somebody's own server stays" '1.1.1.1 yes yes' "$(now own ipv4.dns) $(now own ipv4.ignore-auto-dns) $(now own ipv6.ignore-auto-dns)"
is 'a longer address is another one' 127.0.0.601 "$(now near ipv4.dns)"
is 'a fixed address with an IPv6 server can do without ours' '|2620:fe::fe' "$(now fixed ipv4.dns)|$(now fixed ipv6.dns)"
is 'without a word about a missing one' 0 "$(grep -c 'has a fixed address' <<< "$OUT" || true)"
is 'no other call' '' "$(cat "$DB/unexpected" 2> /dev/null || true)"

fresh refused
profile ours 127.0.0.60 yes '' yes auto
profile stuck 127.0.0.60 yes '' yes auto
touch "$DB/p/stuck/locked"
run
is 'a profile that cannot change keeps the package' 1 "$code"
is 'and the resolver' on "$(on)"
is 'and is named' 1 "$(grep -c 'still use.* stuck' <<< "$OUT")"

fresh fixed
profile only 127.0.0.60 yes '' yes manual
run
is 'a fixed address without another server keeps the package' '1 on' "$code $(on)"
is 'and its profile' '127.0.0.60 yes yes' "$(now only ipv4.dns) $(now only ipv4.ignore-auto-dns) $(now only ipv6.ignore-auto-dns)"
is 'and is named' 1 "$(grep -c 'name-only has a fixed address' <<< "$OUT")"
rm "$DB/on"
run
is 'with the resolver off it is freed and told to get a server' '0 | 1' "$code $(now only ipv4.dns)| $(grep -c 'Add one in your network settings' <<< "$OUT")"

fresh busy
profile ours 127.0.0.60 yes '' yes auto
echo 127.0.0.60 > "$DB/d/wlan0"; touch "$DB/busy"
run
is 'a connected device that cannot change keeps the package' 1 "$code"
is 'and the resolver it still asks' on "$(on)"
is 'and is named with a way out' 1 "$(grep -c 'Reconnect wlan0' <<< "$OUT")"
run
is 'also when its profile is right by now' '1 on' "$code $(on)"
echo 192.168.1.1 > "$DB/d/wlan0"
run
is 'connected again it lets the package go' '0 off' "$code $(on)"

fresh silent
profile ours 127.0.0.60 yes '' yes auto
touch "$DB/p/ours/no-answer"
run
is 'a profile that gives no answer is not changed' '1 127.0.0.60 yes' "$code $(now ours ipv4.dns) $(now ours ipv6.ignore-auto-dns)"

fresh down
touch "$DB/nm-down"
run
is 'no answer from NetworkManager keeps the package' 1 "$code"
is 'and the resolver too' on "$(on)"

fresh off
rm "$DB/on"
profile ours 127.0.0.60 yes '' yes auto
run
is 'a profile left over from a resolver that is off is freed too' '0 ' "$code $(now ours ipv4.dns)"
run
is 'with nothing left to free there is no word' '0 ' "$code $OUT"
profile stuck 127.0.0.60 yes '' yes auto
touch "$DB/p/stuck/locked"
run
is 'a resolver that is off is no reason to keep the package' 0 "$code"
touch "$DB/nm-down"
run
is 'nor is a stopped NetworkManager' '0 ' "$code $OUT"
exit "$fails"
