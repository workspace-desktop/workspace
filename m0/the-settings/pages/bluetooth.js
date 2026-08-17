// Bluetooth — live adapter/device status via bluetoothctl (BlueZ); pairing UI
// is planned.

import Gtk from 'gi://Gtk?version=4.0';

import { page, group, infoRow, dim, runCmd, placeholder, plannedRow } from '../lib/widgets.js';

function build(_ctx) {
    const { widget, box } = page('Bluetooth');

    const holder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(holder);
    const note = dim('Reading Bluetooth status…');
    holder.append(note);

    (async () => {
        const show = await runCmd(['bluetoothctl', 'show']);
        if (!show.ok || !show.stdout.includes('Controller')) {
            note.set_label('');
            holder.append(placeholder('bluetooth-active-symbolic', 'No Bluetooth adapter',
                'BlueZ (bluetoothctl) found no controller in this session. Status appears automatically when one is available.'));
            return;
        }
        const powered = /Powered:\s*yes/.test(show.stdout);
        const name = (show.stdout.match(/Alias:\s*(.+)/) || [])[1] || 'Adapter';
        note.set_label('Live status from BlueZ. Pairing and device management are planned.');
        const rows = [infoRow(name.trim(), powered ? 'On' : 'Off')];
        const devs = await runCmd(['bluetoothctl', 'devices', 'Connected']);
        if (devs.ok) {
            for (const line of devs.stdout.trim().split('\n')) {
                const m = line.match(/^Device\s+\S+\s+(.+)$/);
                if (m) rows.push(infoRow(m[1], 'Connected'));
            }
        }
        holder.append(group('Adapter', rows));

        const sw = new Gtk.Switch({ active: powered });
        const pair = new Gtk.Button({ label: 'Pair New Device…' });
        holder.append(group('Coming soon', [
            plannedRow('Bluetooth', 'Toggle the adapter', sw),
            plannedRow('Devices', 'Scan, pair, connect, and trust devices', pair),
        ]));
    })();

    return widget;
}

export default {
    id: 'bluetooth',
    title: 'Bluetooth',
    icon: 'bluetooth-active-symbolic',
    group: 'Connectivity',
    keywords: ['bluetooth', 'pair', 'wireless', 'headphones', 'device'],
    build,
};
