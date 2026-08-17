// Network — live read-only status via NetworkManager's CLI (present on
// virtually every target system), refreshed on a poll so hotplug/connect
// changes actually show up; management UI is planned (the full NM D-Bus
// surface deserves its own applet, not a rushed page).

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import { page, group, infoRow, dim, runCmd, placeholder, plannedRow } from '../lib/widgets.js';

function build(_ctx) {
    const { widget, box } = page('Network');

    const note = dim('Reading network status…');
    box.append(note);
    // Status widgets are rebuilt per refresh inside this container; the
    // planned-controls card below it is static.
    const statusHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(statusHolder);

    const wifi = new Gtk.Switch({ active: true });
    const vpnB = new Gtk.Button({ label: 'Add VPN…' });
    box.append(group('Coming soon', [
        plannedRow('Wi-Fi', 'Scan, join, and manage wireless networks', wifi),
        plannedRow('VPN', 'WireGuard and OpenVPN profiles', vpnB),
    ]));

    let refreshing = false;
    const refresh = async () => {
        if (refreshing) return;
        refreshing = true;
        const res = await runCmd(['nmcli', '-t', '-f', 'DEVICE,TYPE,STATE,CONNECTION', 'device']);
        refreshing = false;
        let child = statusHolder.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            statusHolder.remove(child);
            child = next;
        }
        if (!res.ok) {
            note.set_label('');
            statusHolder.append(placeholder('network-wireless-symbolic', 'Network status unavailable',
                'NetworkManager (nmcli) is not reachable from this session. Live status appears automatically when it is.'));
            return;
        }
        note.set_label('Live status from NetworkManager. Connection management is planned.');
        const rows = [];
        for (const line of res.stdout.trim().split('\n')) {
            // nmcli -t escapes ':' inside values as '\:' — split only on
            // unescaped separators, then unescape (connection names can
            // legitimately contain colons).
            const [dev, type, state, conn] = line
                .split(/(?<!\\):/)
                .map((s) => s.replace(/\\:/g, ':'));
            if (!dev || type === 'loopback') continue;
            rows.push(infoRow(`${dev} (${type})`, conn ? `${conn} — ${state}` : state));
        }
        if (rows.length) statusHolder.append(group('Devices', rows));
        else statusHolder.append(dim('No network devices found.'));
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
    id: 'network',
    title: 'Network',
    icon: 'network-wireless-symbolic',
    group: 'Connectivity',
    keywords: ['wifi', 'wireless', 'ethernet', 'wired', 'vpn', 'internet', 'connection'],
    build,
};
