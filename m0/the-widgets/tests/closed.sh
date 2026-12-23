#!/usr/bin/env bash
# closed.sh <command> [args]: runs a command away from the live session. It gets an
# empty home, a private session bus that starts nothing, no display and a network
# of its own. In that network "public.test" has a public address, "lan.test" has a
# local one, and a test certificate is trusted for both. CLOSED_HOSTS names more
# public hosts, and CLOSED_BINDS gives bwrap more folders.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
work="$(mktemp -d "${TMPDIR:-/tmp}/widget-closed-XXXXXX")"
finish() { find "$work" -depth -delete; }
trap finish EXIT
mkdir -p "$work"/{home,run,tls}
chmod 700 "$work/run"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 2 -subj /CN=widget-tests \
    -addext "subjectAltName=DNS:public.test,DNS:other.test,DNS:lan.test,DNS:sneaky.test$(printf ',DNS:%s' ${CLOSED_HOSTS:-more.test})" \
    -keyout "$work/tls/key.pem" -out "$work/tls/cert.pem" 2>/dev/null
cat "$work/tls/cert.pem" "$work/tls/key.pem" >"$work/tls/both.pem"
cat >"$work/hosts" <<'H'
127.0.0.1 localhost
8.8.4.4 public.test
8.8.4.4 other.test
127.0.0.1 lan.test
127.0.0.1 sneaky.test
H
printf '8.8.4.4 %s\n' ${CLOSED_HOSTS:-more.test} >>"$work/hosts"
cat >"$work/bus.conf" <<'B'
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><listen>unix:dir=/run/user/test</listen><policy context="default"><allow send_destination="*" eavesdrop="true"/><allow eavesdrop="true"/><allow own="*"/></policy></busconfig>
B
trust=()
for d in /etc/ca-certificates/trust-source/anchors /etc/pki/ca-trust/source/anchors; do
    [[ -d $d ]] && trust+=(--ro-bind "$work/tls" "$d")
done
bwrap --unshare-user --unshare-net --unshare-pid --unshare-ipc --die-with-parent --uid 0 --gid 0 --cap-add CAP_NET_ADMIN --cap-add CAP_SETFCAP \
    --ro-bind / / --dev /dev --proc /proc --tmpfs /home --tmpfs /root --tmpfs /run --tmpfs /tmp --tmpfs /var/tmp \
    --ro-bind "$root" "$root" --bind "$work" "$work" --bind "$work/home" /home/test --bind "$work/run" /run/user/test \
    --ro-bind "$work/hosts" /etc/hosts "${trust[@]}" ${CLOSED_BINDS:-} --chdir "$root" --clearenv \
    --setenv PATH "${CLOSED_PATH:-/usr/bin:/bin}" --setenv HOME /home/test --setenv XDG_RUNTIME_DIR /run/user/test --setenv LANG C.UTF-8 \
    --setenv GTK_A11Y none --setenv GDK_DEBUG no-portals --setenv WAYLAND_DISPLAY none --setenv GIO_USE_VFS local --setenv GSETTINGS_BACKEND memory \
    --setenv DBUS_SYSTEM_BUS_ADDRESS unix:path=/nonexistent --setenv WIDGET_TLS "$work/tls/both.pem" --setenv VERBOSE "${VERBOSE:-}" --setenv WIDGETS_DEBUG 1 \
    -- bash -c 'ip link set lo up; ip addr add 8.8.4.4/32 dev lo; echo 0 >/proc/sys/net/ipv4/ip_unprivileged_port_start
        exec bwrap --unshare-user --uid 1000 --gid 1000 --dev-bind / / -- dbus-run-session --config-file="$0" -- "$@"' "$work/bus.conf" "$@"
