// USB devices with USBGuard, and what happens when a disk is plugged in.
//
// Workspace itself has no code that mounts a disk or starts a program from one. GNOME
// has settings for both (org.gnome.desktop.media-handling), but only GNOME Shell reads
// them, so a switch here would do nothing.

import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { dim, addRow, clearCard } from '../lib/widgets.js';
import * as Guard from '../lib/security/usbguard.js';
import { explainError, readUnit, setUnit, watchUnits } from '../lib/security/units.js';
import {
    commandRow, confirm, liveSwitch, missingTool, plain, refresher, section, talkingRow, workButton,
} from '../lib/security/rows.js';

const WHAT = 'USBGuard can block new USB devices until you allow them.';

const describe = (d) => [d.allowed ? 'Allowed' : 'Blocked', d.kinds.join(', ') || 'Unknown kind', d.usbId]
    .filter(Boolean).join(' · ');

function deviceRow(d, system, ctx, refresh) {
    const buttons = new Gtk.Box({ spacing: 6 });
    // A device that can type, or that others hang on, must not be blocked from here:
    // the person could be left without a keyboard.
    const why = d.isInput ? ' You cannot block it here, because you could lock yourself out.'
        : d.isHub ? ' You cannot block it here, because other devices are connected through it.' : '';
    const r = talkingRow(d.name ? plain(d.name) : 'Device without a name', `${describe(d)}.${d.allowed ? why : ''}`, buttons);
    const set = (target, keep) => Guard.setDevice(system, d.id, target, keep).finally(refresh);
    if (d.allowed) {
        const block = workButton('Block', () => r, async () => {
            if (d.isStorage && !await confirm(ctx.getWindow(), 'Block this disk?',
                'Eject it first. Blocking a disk in use is like pulling it out, and you can lose data.', 'Block')) return;
            await set(Guard.BLOCK, true);
        });
        if (why) block.set_sensitive(false);
        buttons.append(block);
    } else {
        const once = workButton('Allow once', () => r, () => set(Guard.ALLOW, false));
        once.set_tooltip_text('Until you unplug it');
        buttons.append(once);
        buttons.append(workButton('Always allow', () => r, () => set(Guard.ALLOW, true)));
    }
    return r;
}

export function mount(ctx, widget, box) {
    const { system } = Gio.DBus;
    let bridge = false;
    let hasBridgeUnit = false;
    let shown = '';

    const guard = section('USB protection', WHAT);
    const devices = section('Connected devices', 'Blocked devices come first. "Always allow" remembers the device. On another USB hub you may have to allow it again.');
    devices.set_visible(false);
    const reading = dim('Checking USBGuard…');
    for (const w of [reading, guard, devices]) box.append(w);
    guard.set_visible(false);

    const toggle = liveSwitch('USBGuard', 'Reading…', async (want) => {
        // Turning it on goes through the setup command, which writes the rules first.
        if (want) return;
        if (!await confirm(ctx.getWindow(), 'Turn off USB protection?',
            'New USB devices may stay blocked until you restart the computer.', 'Turn off')) return;
        await setUnit(system, Guard.DAEMON_UNIT, false, { also: hasBridgeUnit ? [Guard.BRIDGE_UNIT] : [] }).finally(reader.ask);
    });

    const rows = (key, list) => {
        if (key === shown) return;
        shown = key;
        clearCard(guard._card);
        for (const r of list()) addRow(guard._card, r);
    };

    const reader = refresher(ctx, reading, async (closed) => {
        const [daemon, bridgeUnit] = await Promise.all([
            readUnit(system, Guard.DAEMON_UNIT), readUnit(system, Guard.BRIDGE_UNIT),
        ]);
        let list = null;
        let problem = '';
        if (daemon.active && bridge) {
            try { list = await Guard.listDevices(system); } catch (e) { problem = explainError(e); }
        }
        if (closed()) return;
        guard.set_visible(true);
        hasBridgeUnit = bridgeUnit.exists;
        const installed = daemon.active || !!GLib.find_program_in_path('usbguard');
        if (!installed) {
            rows('missing', () => [missingTool('USBGuard', WHAT, 'usbguard')]);
        } else if (!daemon.active) {
            rows(`setup ${hasBridgeUnit}`, () => [
                talkingRow('USB protection is off', 'USBGuard is not running. If you just turned it off, new USB devices may stay blocked until you restart the computer.'),
                commandRow('Turn it on', 'Plug in your keyboard, your mouse and everything else you use first. '
                    + 'This command writes a list that allows all devices connected right now, and only then starts the protection. '
                    + 'Without that list, you could lose access to your keyboard and mouse. Run the whole command in a terminal:', Guard.setupCommand(hasBridgeUnit)),
            ]);
        } else {
            rows(`on ${bridge} ${hasBridgeUnit}`, () => [toggle, ...(bridge ? [] : [commandRow('Show the devices here',
                bridgeUnit.exists ? 'The part of USBGuard that answers Settings is not running. This command starts it:'
                    : 'The part of USBGuard that answers Settings is missing. It is often in a package called usbguard-dbus.',
                bridgeUnit.exists ? `sudo systemctl enable --now ${Guard.BRIDGE_UNIT}` : null)])]);
            toggle.set({
                on: true,
                usable: true,
                text: daemon.startsAtBoot ? 'On. USBGuard applies its rules when you plug in a device.'
                    : 'On. Automatic startup is off.',
            });
        }
        showDevices(list, problem);
    });

    let deviceKey = '';
    const showDevices = (list, problem) => {
        devices.set_visible(!!list || !!problem);
        const key = JSON.stringify([list, problem]);
        if (key === deviceKey) return;
        deviceKey = key;
        clearCard(devices._card);
        if (problem) addRow(devices._card, talkingRow('The devices could not be read', problem));
        else if (list && !list.length) addRow(devices._card, talkingRow('No USB device is connected', null));
        for (const d of list || []) addRow(devices._card, deviceRow(d, system, ctx, reader.ask));
    };

    const disks = section('When you plug in a disk', 'Old viruses spread through programs that started by themselves from a disk.');
    addRow(disks._card, talkingRow('Programs on a disk', 'Workspace never starts a program from a disk you plug in. There is no setting that changes this.'));
    addRow(disks._card, talkingRow('Opening a disk', 'Workspace does not open disks by itself. A disk opens when you click it in your file manager. '
        + 'To check it for viruses, use "Scan a folder" on the Virus scanning page.'));
    box.append(disks);

    const stopUnits = watchUnits(system, [Guard.DAEMON_UNIT, Guard.BRIDGE_UNIT], reader.ask);
    const stopDevices = Guard.watchDevices(system, {
        changed: reader.ask,
        present: (there) => {
            // This also comes right after the page opens, and starts the first read.
            bridge = there;
            reader.run();
        },
    });
    ctx.onTeardown(() => {
        stopUnits();
        stopDevices();
    });
}
