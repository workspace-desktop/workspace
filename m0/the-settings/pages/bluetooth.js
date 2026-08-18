// Bluetooth — live adapter/device status via bluetoothctl (BlueZ), refreshed
// on a poll so power toggles and connects show up; pairing UI is planned.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import { page, group, infoRow, dim, runCmd, placeholder, plannedRow } from '../lib/widgets.js';

function build(_ctx) {
    const { widget, box } = page('Bluetooth');

    const note = dim('Reading Bluetooth status…');
    box.append(note);
    const statusHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(statusHolder);

    const sw = new Gtk.Switch({ active: true });
    const pair = new Gtk.Button({ label: 'Pair New Device…' });
    box.append(group('Coming soon', [
        plannedRow('Bluetooth', 'Toggle the adapter', sw),
        plannedRow('Devices', 'Scan, pair, connect, and trust devices', pair),
    ]));

    let refreshing = false;
    const refresh = async () => {
        if (refreshing) return;
        refreshing = true;
        const show = await runCmd(['bluetoothctl', 'show']);
        const devs = show.ok ? await runCmd(['bluetoothctl', 'devices', 'Connected']) : { ok: false, stdout: '' };
        refreshing = false;
        let child = statusHolder.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            statusHolder.remove(child);
            child = next;
        }
        if (!show.ok || !show.stdout.includes('Controller')) {
            note.set_label('');
            statusHolder.append(placeholder('bluetooth-active-symbolic', 'No Bluetooth adapter',
                'BlueZ (bluetoothctl) found no controller in this session. Status appears automatically when one is available.'));
            return;
        }
        const powered = /Powered:\s*yes/.test(show.stdout);
        const name = (show.stdout.match(/Alias:\s*(.+)/) || [])[1] || 'Adapter';
        note.set_label('Live status from BlueZ. Pairing and device management are planned.');
        const rows = [infoRow(name.trim(), powered ? 'On' : 'Off')];
        if (devs.ok) {
            for (const line of devs.stdout.trim().split('\n')) {
                const m = line.match(/^Device\s+\S+\s+(.+)$/);
                if (m) rows.push(infoRow(m[1], 'Connected'));
            }
        }
        statusHolder.append(group('Adapter', rows));
    };
    refresh();
    const poll = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 10, () => {
        if (widget.get_mapped()) refresh();
        return GLib.SOURCE_CONTINUE;
    });
    widget.connect('destroy', () => GLib.source_remove(poll));

    return widget;
}

export default {
    id: 'bluetooth',
    title: 'Bluetooth',
    icon: 'bluetooth-active-symbolic',
    group: 'Connectivity',
    keywords: ['bluetooth', 'pair', 'wireless', 'headphones', 'device'],
    sections: [
        { title: "Bluetooth adapter", keywords: ["radio", "on off"] },
        { title: "Connected devices", keywords: ["pair", "headphones"] },
    ],
    build,
};
