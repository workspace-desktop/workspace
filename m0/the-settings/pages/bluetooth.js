import Gio from 'gi://Gio';
import Gtk from 'gi://Gtk?version=4.0';

import {
    page, group, row, dim, runCmd, placeholder, clearCard, addRow, disconnectAll,
} from '../lib/widgets.js';
import { pairDevice, showPairingDialog, watchBluezState } from '../lib/bluetooth-pairing.js';

const SCAN_SECONDS = 10;

// BlueZ says this two ways depending on version and code path.
const alreadyConnected = (res) =>
    /AlreadyConnected|already connected/i.test(`${res.stderr}\n${res.stdout}`);
// Hard deadlines. `bluetoothctl --timeout` bounds only its own idle loop, not a
// verb like `connect` against a device that is switched off, which never
// returns and would leave the page busy forever.
const ACT_TIMEOUT_MS = 20_000;

function build(ctx) {
    const { widget, box } = page('Bluetooth');

    const note = dim('Reading Bluetooth status…');
    // Only while something is going on. An empty line would still take space.
    note.connect('notify::label', () => note.set_visible(!!note.label));
    box.append(note);

    // Adapter
    const powerSwitch = new Gtk.Switch({ active: false, sensitive: false });
    const adapterRow = row('Bluetooth', 'Adapter power', powerSwitch);
    const adapterGroup = group('Adapter', [adapterRow]);
    const statusHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(statusHolder);

    // Devices
    const devicesGroup = group('My devices', []);
    const availableGroup = group('Available devices', []);
    const scanBtn = new Gtk.Button({ label: `Scan for ${SCAN_SECONDS}s` });
    const scanRow = row('Nearby devices', 'Put the device in pairing mode first', scanBtn);

    let haveAdapter = false;
    let adapterAddress = null;
    let powered = false;
    let busy = false;          // a Bluetooth action is in flight
    let switching = false;     // suppress the switch's own notify during sync
    let scanned = new Set();   // MACs seen by the last scan
    let scanEnded = false;     // a scan ended while nobody looked, so its finds are not read yet
    let lastSig = null;        // what the visible rows were rendered from
    let destroyed = false;     // the page went away while a command was in flight
    let pairing = null;
    const deviceSignals = [];
    const availableSignals = [];

    const setBusy = (on, label) => {
        busy = on;
        scanBtn.set_sensitive(!on && powered);
        powerSwitch.set_sensitive(!on && haveAdapter);
        if (label) note.set_label(label);
    };

    const monitor = watchBluezState(() => {
        if (!destroyed && !busy && widget.get_mapped()) render();
    }, { bus: ctx.bluezBus ?? null });

    // Run one mutating bluetoothctl command, then sync from BlueZ. Every
    // failure surfaces BlueZ's own last line because a specific error like
    // "br-connection-profile-unavailable" is more useful than "could not connect".
    const act = async (argv, busyLabel, failLabel) => {
        if (busy) return;
        setBusy(true, busyLabel);
        const res = await runCmd(argv, { timeoutMs: ACT_TIMEOUT_MS });
        if (destroyed) return;
        if (!res.ok) {
            const why = res.timedOut
                ? `it did not respond within ${Math.round(ACT_TIMEOUT_MS / 1000)}s`
                : (res.stderr || res.stdout).trim().split('\n').filter(Boolean).pop() || 'unknown error';
            ctx.oops(`${failLabel}: ${why}`);
        }
        if (widget.get_mapped()) {
            await monitor.sync();
            if (destroyed) return;
        }
        setBusy(false, null);
        lastSig = null; // we just changed the world: re-render unconditionally
        if (widget.get_mapped()) render();
    };

    const onPower = powerSwitch.connect('notify::active', () => {
        if (switching || !haveAdapter) return;
        const on = powerSwitch.get_active();
        act(['bluetoothctl', 'power', on ? 'on' : 'off'],
            on ? 'Powering the adapter on…' : 'Powering the adapter off…',
            'Could not change the adapter power');
    });

    const onScan = scanBtn.connect('clicked', async () => {
        if (busy) return;
        setBusy(true, `Scanning for ${SCAN_SECONDS} seconds…`);
        // Non-interactive scan: bluetoothctl exits when the timeout expires.
        // The outer deadline is generous; it exists only in case it does not.
        await runCmd(['bluetoothctl', '--timeout', String(SCAN_SECONDS), 'scan', 'on'],
            { timeoutMs: (SCAN_SECONDS + 10) * 1000 });
        if (destroyed) return;
        if (widget.get_mapped()) {
            await monitor.sync();
            if (destroyed) return;
        }
        scanEnded = true;
        // Force a redraw even when the scan found nothing new: otherwise the
        // signature still matches, render() returns early, and the note is
        // left reading "Scanning for 10 seconds…" indefinitely.
        lastSig = null;
        setBusy(false, null);
        if (widget.get_mapped()) render();
    });

    // Keep the pairing if the first connection fails. My devices offers Connect.
    const pair = async (dev) => {
        if (busy || !adapterAddress) return;
        setBusy(true, `Pairing with ${dev.name}…`);
        pairing = new Gio.Cancellable();
        try {
            const paired = await pairDevice(adapterAddress, dev,
                (prompt, respond) => showPairingDialog(ctx.getWindow(), prompt, respond),
                { cancellable: pairing });
            if (!paired || destroyed || !widget.get_mapped()) return;

            // The user started this pairing, so trust the device like GNOME
            // does. Without trust, headphones and keyboards don't reconnect
            // by themselves after a reboot. Incoming pairings from other
            // devices never reach this path.
            const trusted = await runCmd(['bluetoothctl', 'trust', dev.mac],
                { timeoutMs: ACT_TIMEOUT_MS });
            if (destroyed || !widget.get_mapped()) return;
            if (!trusted.ok) ctx.oops(`${dev.name} is paired, but won't reconnect by itself: could not mark it trusted`);

            setBusy(true, `Connecting to ${dev.name}…`);
            const connected = await runCmd(['bluetoothctl', 'connect', dev.mac],
                { timeoutMs: ACT_TIMEOUT_MS });
            if (destroyed || !widget.get_mapped()) return;
            if (!connected.ok && !alreadyConnected(connected)) {
                const why = (connected.stderr || connected.stdout).trim().split('\n').filter(Boolean).pop() || 'unknown error';
                ctx.oops(`${dev.name} is paired, but did not connect: ${why}`);
            }
        } catch (error) {
            if (!destroyed && widget.get_mapped()) ctx.oops(`Could not pair with ${dev.name}: ${error.message}`);
        } finally {
            pairing = null;
            if (!destroyed) {
                if (widget.get_mapped()) await monitor.sync();
                if (!destroyed) {
                    setBusy(false, null);
                    lastSig = null;
                    if (widget.get_mapped()) render();
                }
            }
        }
    };

    const rowsFor = (devices) => devices.map((dev) => {
        const connected = dev.connected;
        const controls = new Gtk.Box({ spacing: 8 });
        const toggle = new Gtk.Button({ label: connected ? 'Disconnect' : 'Connect' });
        deviceSignals.push([toggle, toggle.connect('clicked', () => act(
            ['bluetoothctl', connected ? 'disconnect' : 'connect', dev.mac],
            connected ? `Disconnecting ${dev.name}…` : `Connecting to ${dev.name}…`,
            connected ? `Could not disconnect ${dev.name}` : `Could not connect to ${dev.name}`))]);
        const forget = new Gtk.Button({ label: 'Forget' });
        forget.add_css_class('destructive-action');
        deviceSignals.push([forget, forget.connect('clicked', () => act(
            ['bluetoothctl', 'remove', dev.mac],
            `Removing ${dev.name}…`, `Could not remove ${dev.name}`))]);
        controls.append(toggle);
        controls.append(forget);
        return row(dev.name, connected ? `${dev.mac} · Connected` : dev.mac, controls);
    });

    const render = () => {
        if (destroyed) return;
        const { ready, adapter, devices } = monitor.snapshot();
        if (!ready) return;
        if (scanEnded) {
            scanEnded = false;
            scanned = new Set(devices.map((d) => d.mac));
        }

        adapterAddress = adapter?.address ?? null;
        haveAdapter = adapter !== null;

        // Only an actual visible change redraws, so rows and buttons are not
        // rebuilt out from under the pointer mid-click.
        const paired = haveAdapter ? devices.filter((d) => d.paired) : [];
        const nearby = haveAdapter
            ? devices.filter((d) => !d.paired && scanned.has(d.mac))
            : [];
        const sig = JSON.stringify([adapter, paired, nearby, scanned.size > 0]);
        if (sig === lastSig) return;
        lastSig = sig;

        clearCard(statusHolder);
        if (!haveAdapter) {
            powered = false;
            powerSwitch.set_sensitive(false);
            scanBtn.set_sensitive(false);
            note.set_label('');
            statusHolder.append(placeholder('bluetooth-active-symbolic', 'No Bluetooth adapter',
                'No adapter found, or BlueZ is not running. Controls appear when an adapter is available.'));
            return;
        }

        powered = adapter.powered;
        note.set_label('');
        switching = true;
        powerSwitch.set_active(powered);
        switching = false;
        powerSwitch.set_sensitive(!busy);
        adapterRow._title.set_label(adapter.alias);
        statusHolder.append(adapterGroup);

        if (!powered) {
            statusHolder.append(dim('Turn Bluetooth on to see and pair devices.'));
            scanBtn.set_sensitive(false);
            return;
        }
        scanBtn.set_sensitive(!busy);

        disconnectAll(deviceSignals);
        clearCard(devicesGroup._card);
        if (paired.length) {
            for (const r of rowsFor(paired)) addRow(devicesGroup._card, r);
        } else {
            addRow(devicesGroup._card, dim('No paired devices yet. Scan to find one.'));
        }
        statusHolder.append(devicesGroup);

        // Everything the last scan turned up that is not already ours.
        disconnectAll(availableSignals);
        clearCard(availableGroup._card);
        addRow(availableGroup._card, scanRow);
        for (const dev of nearby) {
            const btn = new Gtk.Button({ label: 'Pair' });
            btn.add_css_class('suggested-action');
            availableSignals.push([btn, btn.connect('clicked', () => pair(dev))]);
            addRow(availableGroup._card, row(dev.name, dev.mac, btn));
        }
        if (!nearby.length) {
            addRow(availableGroup._card,
                dim(scanned.size ? 'No new devices found in the last scan.' : 'Scan to look for nearby devices.'));
        }
        statusHolder.append(availableGroup);
    };

    const onMap = widget.connect('map', () => {
        if (!destroyed) monitor.start();
    });
    const onUnmap = widget.connect('unmap', () => {
        pairing?.cancel();
        monitor.stop();
    });
    if (widget.get_mapped()) monitor.start();

    ctx.onTeardown(() => {
        destroyed = true;
        pairing?.cancel();
        monitor.stop();
        disconnectAll(deviceSignals);
        disconnectAll(availableSignals);
        widget.disconnect(onMap);
        widget.disconnect(onUnmap);
        powerSwitch.disconnect(onPower);
        scanBtn.disconnect(onScan);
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
        { title: "My devices", keywords: ["paired", "connect", "forget", "headphones"] },
        { title: "Available devices", keywords: ["scan", "pair", "nearby"] },
    ],
    build,
};
