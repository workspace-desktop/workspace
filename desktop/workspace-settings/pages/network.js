// Network — live status, Wi-Fi and VPN via NetworkManager's CLI (present on
// virtually every target system), refreshed on a poll so hotplug/connect
// changes actually show up. The full NM D-Bus surface still deserves its own
// applet; this page covers what a settings panel is actually asked for.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import {
    page, group, row, infoRow, dim, runCmd, runCmdWithInput, placeholder, addRow, clearCard,
    READ_TIMEOUT_MS, MUTATE_TIMEOUT_MS,
} from '../lib/widgets.js';
import { buildTailscale } from './network-tailscale.js';

// Connection types nmcli reports that belong under "VPN". WireGuard is its own
// type (a kernel device, not NM's vpn plugin API) but it is a VPN to the user.
const VPN_TYPES = new Set(['vpn', 'wireguard']);

// nmcli's import type for a config file, by extension. Anything else has to be
// added through the provider's own tooling — nmcli can't guess.
const IMPORTABLE = [
    { suffix: '.ovpn', type: 'openvpn', label: 'OpenVPN (*.ovpn)' },
    { suffix: '.conf', type: 'wireguard', label: 'WireGuard (*.conf)' },
];

// Split nmcli -t output on UNESCAPED separators and unescape (values may
// contain '\:').
const splitTerse = (line) => line.split(/(?<!\\):/).map((s) => s.replace(/\\:/g, ':'));

// Modal password prompt for a protected network (AskDialog takes no
// input). Calls onDone(password) on Connect, nothing on cancel/close.
function promptPassword(parent, ssid, onDone) {
    const w = new Gtk.Window({
        css_classes: ['workspace-settings', 'settings-dialog'],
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
    // Clear the entry before the window goes, on EVERY way out: GTK's password
    // buffer scrubs its memory on finalize, and this makes sure the text is gone
    // even if something keeps the widget alive a little longer. Cancel and the
    // window's close button take this path too, not only Connect.
    const close = () => {
        entry.set_text('');
        w.destroy();
    };
    const submit = () => {
        const pw = entry.get_text();
        close();
        if (pw) onDone(pw);
    };
    ok.connect('clicked', submit);
    entry.connect('activate', submit);
    cancel.connect('clicked', close);
    w.connect('close-request', () => { entry.set_text(''); return false; });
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
    // nmcli calls take real time; the page can be closed mid-flight, and
    // touching its widgets after that is a use-after-destroy.
    let destroyed = false;

    const scanWifi = async (rescan) => {
        if (scanning || !haveWifi || destroyed) return;
        scanning = true;
        // A rescan powers up the radio and genuinely takes seconds.
        const res = await runCmd(['nmcli', '-t', '-f', 'IN-USE,SSID,SIGNAL,SECURITY',
            'dev', 'wifi', 'list', '--rescan', rescan ? 'yes' : 'auto'],
            { timeoutMs: MUTATE_TIMEOUT_MS });
        scanning = false;
        if (destroyed) return;
        clearCard(wifiHolder);
        // The Rescan control must survive a failed scan, or a transient nmcli
        // error leaves the page with no way to retry.
        const rescanBtn = new Gtk.Button({ label: 'Rescan', halign: Gtk.Align.START });
        rescanBtn.connect('clicked', () => scanWifi(true));
        if (!res.ok) {
            wifiHolder.append(group('Wi-Fi networks', [
                row('Wi-Fi scan failed', 'Could not scan for nearby networks.', rescanBtn),
            ]));
            return;
        }
        const g = group('Wi-Fi networks', []);
        const seen = new Set();
        const nets = res.stdout.trim().split('\n')
            .map(splitTerse)
            .filter(([, ssid]) => ssid && !seen.has(ssid) && seen.add(ssid))
            .sort((a, b) => parseInt(b[2] || 0, 10) - parseInt(a[2] || 0, 10));
        for (const [inUse, ssid, signal, security] of nets.slice(0, 12)) {
            const secured = security && security !== '--';
            const connectTo = (pw) => {
                note.set_label(`Connecting to ${ssid}…`);
                // The password goes in on STDIN, never on the command line:
                // argv is readable by every process of this user in /proc for
                // as long as nmcli runs, and an association runs for seconds.
                // `--ask` makes nmcli read the secrets it is missing from stdin
                // (it does so without a tty — checked against 1.58), so the
                // PSK only ever exists in the pipe. Joining a network can take
                // tens of seconds (association, DHCP), so this is the most
                // likely callback to outlive its page.
                const run = pw
                    ? runCmdWithInput(['nmcli', '--ask', 'dev', 'wifi', 'connect', ssid],
                        `${pw}\n`, { timeoutMs: 60_000 })
                    : runCmd(['nmcli', 'dev', 'wifi', 'connect', ssid], { timeoutMs: 60_000 });
                run.then((r) => {
                    if (destroyed) return;
                    note.set_label(r.ok ? `Connected to ${ssid}.` :
                        `Could not connect to ${ssid}: ${r.timedOut ? 'timed out'
                            : (r.stderr || r.stdout).trim().split('\n')[0]}`);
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
        if (!seen.size) {
            addRow(g._card, row('No networks found', 'No Wi-Fi networks are in range right now.'));
        }
        wifiHolder.append(g);
        wifiHolder.append(rescanBtn);
    };

    // --- VPN ---------------------------------------------------------------
    const vpnHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(vpnHolder);
    let vpnBusy = false;

    // Run a connection verb and re-read. NM's own error line is far more
    // actionable than anything we could write ("secrets were required, but not
    // provided" tells the user exactly what to fix).
    const vpnAct = async (argv, failLabel) => {
        if (vpnBusy || destroyed) return;
        vpnBusy = true;
        const res = await runCmd(argv, { timeoutMs: MUTATE_TIMEOUT_MS });
        vpnBusy = false;
        if (destroyed) return;
        if (!res.ok) {
            const why = res.timedOut
                ? 'timed out'
                : (res.stderr || res.stdout).trim().split('\n').filter(Boolean).pop() || 'unknown error';
            ctx.oops(`${failLabel}: ${why}`);
        }
        vpnSig = null; // we just changed the world: re-render unconditionally
        refreshVpn();
    };

    const importVpn = () => {
        const dialog = new Gtk.FileDialog({ title: 'Import VPN configuration' });
        const filter = new Gtk.FileFilter({ name: 'VPN configurations' });
        for (const { suffix } of IMPORTABLE) filter.add_suffix(suffix.slice(1));
        const filters = Gio.ListStore.new(Gtk.FileFilter);
        filters.append(filter);
        dialog.set_filters(filters);
        dialog.open(ctx.getWindow(), null, (d, res) => {
            let path = null;
            try { path = d.open_finish(res)?.get_path(); } catch (e) { return; } // cancelled
            if (!path) return;
            const kind = IMPORTABLE.find(({ suffix }) => path.toLowerCase().endsWith(suffix));
            if (!kind) {
                ctx.oops('Only OpenVPN (.ovpn) and WireGuard (.conf) files can be imported here.');
                return;
            }
            vpnAct(['nmcli', 'connection', 'import', 'type', kind.type, 'file', path],
                'Could not import that VPN configuration');
        });
    };

    // Signature of the last rendered VPN list. The poll must NOT rebuild the
    // rows every 10 seconds: that would destroy a button out from under the
    // cursor mid-click. Rebuild only when something actually changed.
    let vpnSig = null;
    let vpnRefreshing = false;

    const refreshVpn = async () => {
        // The poll and a just-finished connect/disconnect can both land here;
        // two concurrent passes would append the group twice.
        if (vpnRefreshing || destroyed) return;
        vpnRefreshing = true;
        try {
            await renderVpn();
        } finally {
            vpnRefreshing = false;
        }
    };

    const VPN_AUTH_NOTE = 'Profiles that need a username or one-time code cannot prompt here yet. Connect those from your provider\'s app.';

    const renderVpn = async () => {
        const res = await runCmd(['nmcli', '-t', '-f', 'NAME,TYPE,DEVICE,STATE', 'connection', 'show'],
            { timeoutMs: READ_TIMEOUT_MS });
        if (destroyed) return;
        if (!res.ok) {
            // NM unreachable: the status block above already says so.
            vpnSig = null;
            clearCard(vpnHolder);
            return;
        }
        if (res.stdout === vpnSig) return;
        vpnSig = res.stdout;
        clearCard(vpnHolder);
        const g = group('VPN', [], VPN_AUTH_NOTE);
        const vpns = res.stdout.trim().split('\n')
            .map(splitTerse)
            .filter(([name, type]) => name && VPN_TYPES.has(type));
        const add = new Gtk.Button({ label: 'Import…' });
        add.connect('clicked', importVpn);
        if (!vpns.length) {
            addRow(g._card, row('No VPN connections',
                'Import an OpenVPN or WireGuard file to add one', add));
        } else {
            for (const [name, type, , state] of vpns) {
                // nmcli leaves STATE empty for a connection that is not active.
                // `runCmd` pins LC_ALL=C, so this compares against the untranslated
                // string rather than whatever the session language would print.
                const active = state === 'activated';
                const btn = new Gtk.Button({ label: active ? 'Disconnect' : 'Connect' });
                if (!active) btn.add_css_class('suggested-action');
                btn.connect('clicked', () => vpnAct(
                    ['nmcli', 'connection', active ? 'down' : 'up', 'id', name],
                    active ? `Could not disconnect ${name}` : `Could not connect ${name}`));
                const label = type === 'wireguard' ? 'WireGuard' : 'VPN';
                addRow(g._card, row(name, active ? `${label} · Connected` : label, btn));
            }
            addRow(g._card, row('Add VPN', 'Import an OpenVPN .ovpn or WireGuard .conf file', add));
        }
        vpnHolder.append(g);
    };

    let refreshing = false;
    const refresh = async () => {
        if (refreshing || destroyed) return;
        refreshing = true;
        const res = await runCmd(['nmcli', '-t', '-f', 'DEVICE,TYPE,STATE,CONNECTION', 'device'],
            { timeoutMs: READ_TIMEOUT_MS });
        refreshing = false;
        if (destroyed) return;
        clearCard(statusHolder);
        if (!res.ok) {
            note.set_label('');
            statusHolder.append(placeholder('network-wireless-symbolic', 'Network status unavailable',
                'NetworkManager is not reachable from this session. Status appears automatically when it is.'));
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
        else statusHolder.append(group('Devices', [row('No network devices found')]));
        // A Wi-Fi adapter appeared (or was here at first load): populate the
        // network list once; later scans are manual (Rescan).
        if (haveWifi && !hadWifi) scanWifi(false);
        if (!haveWifi) clearCard(wifiHolder);
        // A VPN can go up or down from anywhere (its own app, a killswitch),
        // so it rides the same poll as the device list.
        if (!vpnBusy) refreshVpn();
    };
    refresh();
    const poll = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 10, () => {
        if (widget.get_mapped()) refresh();
        return GLib.SOURCE_CONTINUE;
    });
    ctx.onTeardown(() => {
        destroyed = true;
        GLib.source_remove(poll);
    });

    const tailscale = buildTailscale(ctx, widget);
    if (tailscale) box.append(tailscale);

    return widget;
}

export default {
    id: 'network',
    title: 'Network',
    icon: 'network-wireless-symbolic',
    group: 'Connectivity',
    keywords: [
        'wifi', 'wireless', 'ethernet', 'wired', 'vpn', 'internet', 'connection',
        'tailscale', 'tailnet', 'exit node',
    ],
    sections: [
        { title: "Wi-Fi networks", keywords: ["wireless", "join", "connect", "ssid"] },
        { title: "Network devices", keywords: ["ethernet", "wired", "interface"] },
        { title: "VPN", keywords: ["wireguard", "openvpn", "tunnel", "import"] },
        // Searches list it only where the tailscale program is installed.
        { title: "Tailscale", keywords: ["tailnet", "exit node", "vpn"], requires: 'tailscale' },
    ],
    build,
};
