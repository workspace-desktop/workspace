// Network — live read-only status via NetworkManager's CLI (present on
// virtually every target system), refreshed on a poll so hotplug/connect
// changes actually show up; management UI is planned (the full NM D-Bus
// surface deserves its own applet, not a rushed page).

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import { page, group, row, infoRow, dim, runCmd, placeholder, plannedRow, addRow } from '../lib/widgets.js';

// Split nmcli -t output on UNESCAPED separators and unescape (values may
// contain '\:').
const splitTerse = (line) => line.split(/(?<!\\):/).map((s) => s.replace(/\\:/g, ':'));

// Modal password prompt for a protected network (Gtk.AlertDialog can't take
// input). Calls onDone(password) on Connect, nothing on cancel/close.
function promptPassword(parent, ssid, onDone) {
    const w = new Gtk.Window({
        transient_for: parent,
        modal: true,
        title: `Connect to ${ssid}`,
        default_width: 360,
    });
    const v = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 18,
        margin_bottom: 18,
        margin_start: 18,
        margin_end: 18,
    });
    v.append(new Gtk.Label({ label: `"${ssid}" is protected. Enter its password:`, xalign: 0, wrap: true }));
    const entry = new Gtk.PasswordEntry({ show_peek_icon: true });
    v.append(entry);
    const btns = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
    const cancel = new Gtk.Button({ label: 'Cancel' });
    const ok = new Gtk.Button({ label: 'Connect' });
    ok.add_css_class('suggested-action');
    btns.append(cancel);
    btns.append(ok);
    v.append(btns);
    w.set_child(v);
    const submit = () => {
        const pw = entry.get_text();
        w.destroy();
        if (pw) onDone(pw);
    };
    ok.connect('clicked', submit);
    entry.connect('activate', submit);
    cancel.connect('clicked', () => w.destroy());
    w.present();
}

function build(ctx) {
    const { widget, box } = page('Network');

    const note = dim('Reading network status…');
    box.append(note);
    // Status widgets are rebuilt per refresh inside this container.
    const statusHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(statusHolder);
    // Wi-Fi lives in its own holder: scans run on demand (open + Rescan), not
    // on the status poll — a scan powers up the radio and takes seconds.
    const wifiHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(wifiHolder);

    let haveWifi = false;
    let scanning = false;
    const clearHolder = (h) => {
        let child = h.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            h.remove(child);
            child = next;
        }
    };

    const scanWifi = async (rescan) => {
        if (scanning || !haveWifi) return;
        scanning = true;
        const res = await runCmd(['nmcli', '-t', '-f', 'IN-USE,SSID,SIGNAL,SECURITY',
            'dev', 'wifi', 'list', '--rescan', rescan ? 'yes' : 'auto']);
        scanning = false;
        clearHolder(wifiHolder);
        // The Rescan control must survive a failed scan, or a transient nmcli
        // error leaves the page with no way to retry.
        const rescanBtn = new Gtk.Button({ label: 'Rescan', halign: Gtk.Align.START });
        rescanBtn.connect('clicked', () => scanWifi(true));
        if (!res.ok) {
            wifiHolder.append(dim('The Wi-Fi scan failed. Try Rescan.'));
            wifiHolder.append(rescanBtn);
            return;
        }
        const g = group('Wi-Fi Networks', []);
        const seen = new Set();
        const nets = res.stdout.trim().split('\n')
            .map(splitTerse)
            .filter(([, ssid]) => ssid && !seen.has(ssid) && seen.add(ssid))
            .sort((a, b) => parseInt(b[2] || 0, 10) - parseInt(a[2] || 0, 10));
        for (const [inUse, ssid, signal, security] of nets.slice(0, 12)) {
            const secured = security && security !== '--';
            const connectTo = (pw) => {
                note.set_label(`Connecting to ${ssid}…`);
                const argv = ['nmcli', 'dev', 'wifi', 'connect', ssid];
                if (pw) argv.push('password', pw);
                runCmd(argv).then((r) => {
                    note.set_label(r.ok ? `Connected to ${ssid}.` :
                        `Could not connect to ${ssid}: ${(r.stderr || r.stdout).trim().split('\n')[0]}`);
                    refresh();
                    scanWifi(false);
                });
            };
            let control;
            if (inUse === '*') {
                control = new Gtk.Label({ label: 'Connected' });
                control.add_css_class('dim-label');
            } else {
                control = new Gtk.Button({ label: 'Connect' });
                control.connect('clicked', () => {
                    if (secured) promptPassword(ctx.getWindow(), ssid, connectTo);
                    else connectTo(null);
                });
            }
            addRow(g._card, row(ssid, `Signal ${signal}%${secured ? ` · ${security}` : ' · open'}`, control));
        }
        if (!seen.size) addRow(g._card, dim('No networks found.'));
        wifiHolder.append(g);
        wifiHolder.append(rescanBtn);
    };

    const vpnB = new Gtk.Button({ label: 'Add VPN…' });
    box.append(group('Coming soon', [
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
        note.set_label('Live status from NetworkManager.');
        const rows = [];
        const hadWifi = haveWifi;
        haveWifi = false;
        for (const line of res.stdout.trim().split('\n')) {
            // nmcli -t escapes ':' inside values as '\:' — split only on
            // unescaped separators, then unescape (connection names can
            // legitimately contain colons).
            const [dev, type, state, conn] = splitTerse(line);
            if (!dev || type === 'loopback') continue;
            if (type === 'wifi') haveWifi = true;
            rows.push(infoRow(`${dev} (${type})`, conn ? `${conn} · ${state}` : state));
        }
        if (rows.length) statusHolder.append(group('Devices', rows));
        else statusHolder.append(dim('No network devices found.'));
        // A Wi-Fi adapter appeared (or was here at first load): populate the
        // network list once; later scans are manual (Rescan).
        if (haveWifi && !hadWifi) scanWifi(false);
        if (!haveWifi) clearHolder(wifiHolder);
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
    sections: [
        { title: "Wi-Fi networks", keywords: ["wireless", "join", "connect", "ssid"] },
        { title: "Network devices", keywords: ["ethernet", "wired", "interface"] },
        { title: "VPN", keywords: ["wireguard", "openvpn"] },
    ],
    build,
};
