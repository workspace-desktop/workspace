// Bluetooth — live adapter and device management over BlueZ (bluetoothctl).
// Power the adapter, scan, pair, connect, disconnect and forget devices.
//
// Pairing registers a NoInputNoOutput agent, i.e. "Just Works" pairing: the
// headphones, speakers, mice and controllers people actually pair from a
// settings panel. A device that insists on a displayed passkey (some keyboards)
// needs a two-way agent with its own confirm UI — that rides on the shell's
// system-modal prompt and isn't wired here yet, so those fail honestly with the
// BlueZ error rather than pretending.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import {
    page, group, row, dim, runCmd, placeholder, clearCard, addRow,
} from '../lib/widgets.js';

// Everything we pass to bluetoothctl as a device argument must look like a MAC.
// argv execution means there's no shell to inject into, but a parse slip should
// still never reach the daemon as a command.
const MAC = /^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$/;

const SCAN_SECONDS = 10;

// BlueZ says this two ways depending on version and code path.
const alreadyConnected = (res) =>
    /AlreadyConnected|already connected/i.test(`${res.stderr}\n${res.stdout}`);
// Hard deadlines. `bluetoothctl --timeout` bounds only its own idle loop, not a
// verb like `connect` against a device that is switched off — that one simply
// never returns, and the page would sit `busy` forever.
const ACT_TIMEOUT_MS = 20_000;
const PAIR_TIMEOUT_MS = 45_000;
const READ_TIMEOUT_MS = 8_000;

// `bluetoothctl devices [filter]` → [{ mac, name }]. Unparseable lines (errors,
// the "no default controller" notice) are dropped rather than shown as devices.
async function listDevices(filter) {
    const argv = ['bluetoothctl', 'devices'];
    if (filter) argv.push(filter);
    const res = await runCmd(argv, { timeoutMs: READ_TIMEOUT_MS });
    if (!res.ok) return [];
    const out = [];
    for (const line of res.stdout.split('\n')) {
        const m = line.match(/^Device\s+(\S+)\s+(.+)$/);
        if (m && MAC.test(m[1])) out.push({ mac: m[1], name: m[2].trim() });
    }
    return out;
}

function build(ctx) {
    const { widget, box } = page('Bluetooth');

    const note = dim('Reading Bluetooth status…');
    box.append(note);

    // Adapter
    const powerSwitch = new Gtk.Switch({ active: false, sensitive: false });
    const adapterRow = row('Bluetooth', 'Adapter power', powerSwitch);
    const adapterGroup = group('Adapter', [adapterRow]);
    const statusHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(statusHolder);

    // Devices
    const devicesGroup = group('My Devices', []);
    const availableGroup = group('Available Devices', []);
    const scanBtn = new Gtk.Button({ label: `Scan for ${SCAN_SECONDS}s` });
    const scanRow = row('Nearby devices', 'Put the device in pairing mode first', scanBtn);

    let haveAdapter = false;
    let powered = false;
    let busy = false;          // a mutating bluetoothctl call is in flight
    let switching = false;     // suppress the switch's own notify during sync
    let scanned = [];          // MACs seen by the last scan
    let lastSig = null;        // what the visible rows were rendered from
    let destroyed = false;     // the page went away while a command was in flight

    const setBusy = (on, label) => {
        busy = on;
        scanBtn.set_sensitive(!on && powered);
        powerSwitch.set_sensitive(!on && haveAdapter);
        if (label) note.set_label(label);
    };

    // Run one mutating bluetoothctl command, then re-read the world. Every
    // failure surfaces BlueZ's own first line — "br-connection-profile-unavailable"
    // is more useful than "could not connect".
    const act = async (argv, busyLabel, failLabel) => {
        if (busy) return;
        setBusy(true, busyLabel);
        const res = await runCmd(argv, { timeoutMs: ACT_TIMEOUT_MS });
        if (destroyed) return;
        setBusy(false, null);
        lastSig = null; // we just changed the world: re-render unconditionally
        if (!res.ok) {
            const why = res.timedOut
                ? `it did not respond within ${Math.round(ACT_TIMEOUT_MS / 1000)}s`
                : (res.stderr || res.stdout).trim().split('\n').filter(Boolean).pop() || 'unknown error';
            ctx.oops(`${failLabel}: ${why}`);
        }
        await refresh();
    };

    powerSwitch.connect('notify::active', () => {
        if (switching || !haveAdapter) return;
        const on = powerSwitch.get_active();
        act(['bluetoothctl', 'power', on ? 'on' : 'off'],
            on ? 'Powering the adapter on…' : 'Powering the adapter off…',
            'Could not change the adapter power');
    });

    scanBtn.connect('clicked', async () => {
        if (busy) return;
        setBusy(true, `Scanning for ${SCAN_SECONDS} seconds…`);
        // Non-interactive scan: bluetoothctl exits when the timeout expires.
        // The outer deadline is generous — it exists only in case it doesn't.
        await runCmd(['bluetoothctl', '--timeout', String(SCAN_SECONDS), 'scan', 'on'],
            { timeoutMs: (SCAN_SECONDS + 10) * 1000 });
        const seen = await listDevices(null);
        if (destroyed) return;
        scanned = seen.map((d) => d.mac);
        // Force a redraw even when the scan found nothing new: otherwise the
        // signature still matches, refresh() returns early, and the note is
        // left reading "Scanning for 10 seconds…" indefinitely.
        lastSig = null;
        setBusy(false, null);
        await refresh();
    });

    // Pair, then trust, then connect — what a user means by "pair" is "start
    // using this thing, and keep working after I close the lid". Trust and
    // connect failures are reported but don't undo the pairing: a paired device
    // that didn't connect this once is still paired, and the Connect button in
    // My Devices is right there.
    const pair = async (dev) => {
        if (busy) return;
        setBusy(true, `Pairing with ${dev.name}…`);
        // The agent must be registered by the SAME bluetoothctl that pairs — it
        // only lives for that process.
        const paired = await runCmd(
            ['bluetoothctl', '--agent', 'NoInputNoOutput', '--timeout', '30', 'pair', dev.mac],
            { timeoutMs: PAIR_TIMEOUT_MS });
        if (destroyed) return;
        lastSig = null;
        if (!paired.ok) {
            setBusy(false, null);
            const why = (paired.stderr || paired.stdout).trim().split('\n').filter(Boolean).pop() || 'unknown error';
            ctx.oops(`Could not pair with ${dev.name}: ${why}`);
            await refresh();
            return;
        }
        setBusy(true, `Connecting to ${dev.name}…`);
        await runCmd(['bluetoothctl', 'trust', dev.mac], { timeoutMs: ACT_TIMEOUT_MS });
        const connected = await runCmd(['bluetoothctl', 'connect', dev.mac],
            { timeoutMs: ACT_TIMEOUT_MS });
        if (destroyed) return;
        setBusy(false, null);
        // `pair` often connects the device itself, in which case this `connect`
        // comes back AlreadyConnected. That is the success case arriving by a
        // different route, not a failure to report at the user.
        if (!connected.ok && !alreadyConnected(connected)) {
            const why = (connected.stderr || connected.stdout).trim().split('\n').filter(Boolean).pop() || 'unknown error';
            ctx.oops(`${dev.name} is paired, but did not connect: ${why}`);
        }
        await refresh();
    };

    const rowsFor = (devices, connectedMacs) => devices.map((dev) => {
        const connected = connectedMacs.has(dev.mac);
        const controls = new Gtk.Box({ spacing: 8 });
        const toggle = new Gtk.Button({ label: connected ? 'Disconnect' : 'Connect' });
        toggle.connect('clicked', () => act(
            ['bluetoothctl', connected ? 'disconnect' : 'connect', dev.mac],
            connected ? `Disconnecting ${dev.name}…` : `Connecting to ${dev.name}…`,
            connected ? `Could not disconnect ${dev.name}` : `Could not connect to ${dev.name}`));
        const forget = new Gtk.Button({ label: 'Forget' });
        forget.add_css_class('destructive-action');
        forget.connect('clicked', () => act(
            ['bluetoothctl', 'remove', dev.mac],
            `Removing ${dev.name}…`, `Could not remove ${dev.name}`));
        controls.append(toggle);
        controls.append(forget);
        return row(dev.name, connected ? `${dev.mac} · Connected` : dev.mac, controls);
    });

    let refreshing = false;
    const refresh = async () => {
        if (refreshing || destroyed) return;
        refreshing = true;
        try {
            const show = await runCmd(['bluetoothctl', 'show'], { timeoutMs: READ_TIMEOUT_MS });
            // bluetoothctl takes real time; the page can be gone by now, and
            // touching its widgets after that is a use-after-destroy.
            if (destroyed) return;
            haveAdapter = show.ok && show.stdout.includes('Controller');

            // Read EVERYTHING first, then decide whether to redraw. The poll
            // runs every 10 seconds and these rows carry buttons: rebuilding
            // unconditionally would destroy a Connect button out from under the
            // cursor mid-click. Only an actual change redraws.
            const paired = haveAdapter ? await listDevices('Paired') : [];
            if (destroyed) return;
            const connected = haveAdapter ? await listDevices('Connected') : [];
            if (destroyed) return;
            const known = haveAdapter ? await listDevices(null) : [];
            if (destroyed) return;
            const sig = JSON.stringify([haveAdapter, show.stdout, paired, connected, known, scanned]);
            if (sig === lastSig) return;
            lastSig = sig;

            clearCard(statusHolder);
            if (!haveAdapter) {
                note.set_label('');
                statusHolder.append(placeholder('bluetooth-active-symbolic', 'No Bluetooth adapter',
                    'BlueZ (bluetoothctl) found no controller in this session. Controls appear automatically when one is available.'));
                return;
            }

            powered = /Powered:\s*yes/.test(show.stdout);
            const alias = (show.stdout.match(/Alias:\s*(.+)/) || [])[1] || 'Adapter';
            note.set_label('Live status from BlueZ.');
            switching = true;
            powerSwitch.set_active(powered);
            switching = false;
            powerSwitch.set_sensitive(!busy);
            adapterRow._title.set_label(alias.trim());
            statusHolder.append(adapterGroup);

            if (!powered) {
                statusHolder.append(dim('Turn Bluetooth on to see and pair devices.'));
                scanBtn.set_sensitive(false);
                return;
            }
            scanBtn.set_sensitive(!busy);

            const connectedMacs = new Set(connected.map((d) => d.mac));
            const pairedMacs = new Set(paired.map((d) => d.mac));

            clearCard(devicesGroup._card);
            if (paired.length) {
                for (const r of rowsFor(paired, connectedMacs)) addRow(devicesGroup._card, r);
            } else {
                addRow(devicesGroup._card, dim('No paired devices yet. Scan to find one.'));
            }
            statusHolder.append(devicesGroup);

            // Everything the last scan turned up that isn't already ours.
            const nearby = known.filter(
                (d) => !pairedMacs.has(d.mac) && scanned.includes(d.mac));
            clearCard(availableGroup._card);
            addRow(availableGroup._card, scanRow);
            for (const dev of nearby) {
                const btn = new Gtk.Button({ label: 'Pair' });
                btn.add_css_class('suggested-action');
                btn.connect('clicked', () => pair(dev));
                addRow(availableGroup._card, row(dev.name, dev.mac, btn));
            }
            if (!nearby.length) {
                addRow(availableGroup._card,
                    dim(scanned.length ? 'No new devices found in the last scan.' : 'Scan to look for nearby devices.'));
            }
            statusHolder.append(availableGroup);
            statusHolder.append(dim('Pairing uses "Just Works" (no passkey). A device that requires a displayed passkey needs the shell’s confirm agent, which is still to come.'));
        } finally {
            refreshing = false;
        }
    };

    refresh();
    // The adapter can be powered, connected or dropped from anywhere (a
    // headset's own power button, another app); keep the page truthful.
    const poll = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 10, () => {
        if (widget.get_mapped() && !busy) refresh();
        return GLib.SOURCE_CONTINUE;
    });
    ctx.onTeardown(() => {
        destroyed = true;
        GLib.source_remove(poll);
    });

    return widget;
}

export default {
    id: 'bluetooth',
    title: 'Bluetooth',
    icon: 'bluetooth-active-symbolic',
    group: 'Connectivity',
    keywords: ['bluetooth', 'pair', 'wireless', 'headphones', 'device', 'connect', 'scan'],
    sections: [
        { title: "Adapter", keywords: ["radio", "on off", "power"] },
        { title: "My Devices", keywords: ["paired", "connect", "forget", "headphones"] },
        { title: "Available Devices", keywords: ["scan", "pair", "nearby"] },
    ],
    build,
};
