// USBGuard over D-Bus. Its bridge service requires the daemon, so a call that starts
// the bridge starts USBGuard too, and USBGuard without rules blocks the keyboard.
// Every call here therefore refuses to start anything.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { call } from './units.js';

const NAME = 'org.usbguard1';
const DEVICES = '/org/usbguard1/Devices';
const IFACE = 'org.usbguard.Devices1';
export const DAEMON_UNIT = 'usbguard.service';
export const BRIDGE_UNIT = 'usbguard-dbus.service';
export const ALLOW = 0;
export const BLOCK = 1;

/**
 * Writes rules that allow everything connected now, and only then starts the service.
 * Each step runs only after the one before it worked, and the old rules stay beside
 * the new ones as rules.conf~. The rules leave out the hub and the kind of port, so a
 * keyboard still works after it moves from a monitor to the computer.
 */
export function setupCommand(bridge) {
    const units = bridge ? 'usbguard.service usbguard-dbus.service' : 'usbguard.service';
    return `sudo sh -c 'set -e
new=$(mktemp /tmp/usbguard.XXXXXXXXXX)
trap "unlink \\"$new\\"" EXIT
usbguard generate-policy -P > "$new"
sed -i "s/ parent-hash \\"[^\\"]*\\"\\( with-interface \\)/\\1/; s/ with-connect-type \\"[^\\"]*\\"$//" "$new"
set -- /sys/bus/usb/devices/*/idVendor
if ! test -f "$1" || test "$(grep -c "^allow " "$new")" != "$#"; then
    echo "USBGuard could not list every USB device. Setup stopped." >&2
    exit 1
fi
install -b -m 600 "$new" /etc/usbguard/rules.conf
systemctl unmask usbguard.service
systemctl enable ${units}
systemctl restart ${units}'`;
}

const KINDS = [
    ['03', 'Keyboard, mouse or other input'],
    ['08', 'Storage'],
    ['09', 'USB hub'],
    ['0e', 'Camera'],
    ['01', 'Audio'],
    ['07', 'Printer'],
    ['e0', 'Wireless adapter'],
    ['02', 'Network or modem'],
    ['06', 'Camera or phone'],
    ['0b', 'Card reader'],
];

// A rule is words, "quoted strings" with \ escapes, and { lists }.
const TOKEN = /"((?:[^"\\]|\\.)*)"|([{}])|([^\s"{}]+)/g;
const unescape = (s) => s.replace(/\\x([0-9a-fA-F]{2})|\\(.)/g,
    (_m, hex, c) => (hex ? String.fromCharCode(parseInt(hex, 16)) : c));

/** One device rule as { id, allowed, name, usbId, kinds, isInput, isHub, isStorage }. */
export function parseDevice(id, rule) {
    const tokens = [...`${rule}`.matchAll(TOKEN)].map((m) => ({
        text: m[1] !== undefined ? unescape(m[1]) : m[2] ?? m[3], quoted: m[1] !== undefined,
    }));
    const attrs = {};
    for (let i = 1; i < tokens.length; i++) {
        const key = tokens[i].text;
        if (tokens[i].quoted || !/^[a-z-]+$/.test(key)) continue;
        const values = [];
        if (tokens[i + 1]?.text === '{' && !tokens[i + 1].quoted) {
            for (i += 2; i < tokens.length && (tokens[i].quoted || tokens[i].text !== '}'); i++)
                values.push(tokens[i].text);
        } else if (tokens[i + 1]) {
            values.push(tokens[++i].text);
        }
        attrs[key] = values;
    }
    const classes = (attrs['with-interface'] || []).map((c) => c.slice(0, 2).toLowerCase());
    const has = (c) => classes.includes(c);
    const usbId = attrs.id?.[0] || '';
    return {
        id,
        allowed: tokens[0]?.text === 'allow',
        // A device picks its own name, so control characters go and length is limited.
        name: (attrs.name?.[0] || '').replace(/[\p{C}\p{Zl}\p{Zp}]/gu, ' ').trim().slice(0, 80),
        usbId: /^[0-9a-fA-F]{4}:[0-9a-fA-F]{4}$/.test(usbId) ? usbId : '',
        kinds: KINDS.filter(([c]) => has(c)).map(([, label]) => label),
        isInput: has('03') || has('e0'),
        isHub: has('09'),
        isStorage: has('08'),
        // Linux assigns root hubs a port such as usb1. Devices choose their own IDs.
        isPort: /^usb\d+$/.test(attrs['via-port']?.[0] || ''),
    };
}

const usb = (bus, method, params, interactive) => call(bus, {
    name: NAME, path: DEVICES, iface: IFACE, method, params, interactive, activate: false,
});

/** Blocked devices first, then by name. The computer's own ports are left out. */
export async function listDevices(bus) {
    const [devices] = await usb(bus, 'listDevices', new GLib.Variant('(s)', ['match']));
    return devices.map(([id, rule]) => parseDevice(id, rule)).filter((d) => !d.isPort)
        .sort((a, b) => Number(a.allowed) - Number(b.allowed) || a.name.localeCompare(b.name));
}

/** Allow or block a device. `keep` also writes a rule, for the next time it is plugged in. */
export const setDevice = (bus, id, target, keep) =>
    usb(bus, 'applyDevicePolicy', new GLib.Variant('(uub)', [id, target, keep]), true);

/** Call `changed` on every device change, and `present(bool)` when the service comes or goes. */
export function watchDevices(bus, { changed, present }) {
    const sub = bus.signal_subscribe(NAME, IFACE, null, DEVICES, null, Gio.DBusSignalFlags.NONE, () => changed());
    const watch = Gio.bus_watch_name_on_connection(bus, NAME, Gio.BusNameWatcherFlags.NONE,
        () => present(true), () => present(false));
    return () => {
        bus.signal_unsubscribe(sub);
        Gio.bus_unwatch_name(watch);
    };
}
