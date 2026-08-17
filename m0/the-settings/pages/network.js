// Network — live read-only status via NetworkManager's CLI (present on
// virtually every target system); management UI is planned (the full NM D-Bus
// surface deserves its own applet, not a rushed page).

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import { page, group, infoRow, dim, runCmd, placeholder, plannedRow } from '../lib/widgets.js';

function build(_ctx) {
    const { widget, box } = page('Network');

    const holder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(holder);
    const note = dim('Reading network status…');
    holder.append(note);

    (async () => {
        const res = await runCmd(['nmcli', '-t', '-f', 'DEVICE,TYPE,STATE,CONNECTION', 'device']);
        if (!res.ok) {
            note.set_label('');
            holder.append(placeholder('network-wireless-symbolic', 'Network status unavailable',
                'NetworkManager (nmcli) is not reachable from this session. Live status appears automatically when it is.'));
            return;
        }
        note.set_label('Live status from NetworkManager. Connection management is planned.');
        const rows = [];
        for (const line of res.stdout.trim().split('\n')) {
            const [dev, type, state, conn] = line.split(':');
            if (!dev || type === 'loopback') continue;
            rows.push(infoRow(`${dev} (${type})`, conn ? `${conn} — ${state}` : state));
        }
        if (rows.length) holder.append(group('Devices', rows));
        else holder.append(dim('No network devices found.'));

        const wifi = new Gtk.Switch({ active: true });
        const vpnB = new Gtk.Button({ label: 'Add VPN…' });
        holder.append(group('Coming soon', [
            plannedRow('Wi-Fi', 'Scan, join, and manage wireless networks', wifi),
            plannedRow('VPN', 'WireGuard and OpenVPN profiles', vpnB),
        ]));
    })();

    return widget;
}

export default {
    id: 'network',
    title: 'Network',
    icon: 'network-wireless-symbolic',
    group: 'Connectivity',
    keywords: ['wifi', 'wireless', 'ethernet', 'wired', 'vpn', 'internet', 'connection'],
    build,
};
