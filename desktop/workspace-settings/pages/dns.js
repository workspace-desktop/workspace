// DNS — which servers resolve names for this machine, how they're chosen, and
// whether the traffic is encrypted.
//
// Two halves, and the split matters:
//
//   * Per-connection DNS lives in NetworkManager and works everywhere. That is
//     the plain case: a list of servers, DNS-over-TLS if systemd-resolved is
//     the backend, and DNSSEC. NM is also the only PERSISTENT store —
//     `resolvectl` writes are runtime-only and vanish on reconnect.
//
//   * Choosing HOW several servers are used — round-robin, race, strict
//     failover — and DNS-over-HTTPS need `workspace-resolver`, because nothing in the
//     stock stack does them. systemd-resolved has sticky failover only and no
//     DoH; NetworkManager rejects a `dns+https://` server outright. Turning it
//     on is opt-in, authenticated, and reversible.
//
// The dangerous moment is the switch-over: point the system at a resolver that
// cannot answer and the machine loses name resolution, including whatever you
// would use to fix it. So the order is always probe → enable → repoint →
// verify → (revert on failure), and every step reports what it actually did.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import {
    page, group, row, dim, comboRow, buttonRow, addRow, clearCard,
    runCmd, runCmdWithInput, readFile, ROOT,
    READ_TIMEOUT_MS, MUTATE_TIMEOUT_MS, PRIVILEGED_TIMEOUT_MS,
} from '../lib/widgets.js';

// Where the shipped binaries land. The in-tree paths keep a dev checkout usable
// without installing — for the UNPRIVILEGED parts (the probe, `status`).
//
// Anything that runs as root uses the system copy alone. pkexec elevates
// whatever path it is handed, and a binary under the user's own checkout is a
// binary the user — or anything running as the user — can replace before the
// password is typed; the prompt would then be theatre. The polkit action pins
// the same path with its exec.path annotation, so the installed copy also gets
// the resolver's own prompt rather than the generic "run as superuser" one.
const CTL_SYSTEM = '/usr/lib/workspace/workspace-resolver-ctl';
const RESOLVER_BIN = ['/usr/lib/workspace/workspace-resolver',
    GLib.build_filenamev([ROOT, 'workspace-resolver', 'target', 'release', 'workspace-resolver']),
    GLib.build_filenamev([ROOT, 'workspace-resolver', 'target', 'debug', 'workspace-resolver'])];
const CTL_BIN = [CTL_SYSTEM,
    GLib.build_filenamev([ROOT, 'workspace-resolver', 'target', 'release', 'workspace-resolver-ctl']),
    GLib.build_filenamev([ROOT, 'workspace-resolver', 'target', 'debug', 'workspace-resolver-ctl'])];

const firstExisting = (paths) => paths.find((p) => GLib.file_test(p, GLib.FileTest.IS_EXECUTABLE)) || null;

// The address the resolver listens on by default — clear of systemd-resolved's
// 127.0.0.53/.54 so both can coexist while switching over.
const RESOLVER_ADDRESS = '127.0.0.60';

const STRATEGIES = ['failover', 'round-robin', 'adaptive', 'race'];
const STRATEGY_LABELS = [
    'Failover, try next only on failure',
    'Round-robin, rotate per query',
    'Adaptive, prefer fastest server',
    'Race, query several and use the first answer',
];
const STRATEGY_NOTES = [
    'Uses servers in order. The next server is only used as a backup.',
    'Spreads queries across servers and splits query history across providers.',
    'Picks whichever server responds fastest. Order varies over time.',
    'Lowest latency and avoids slow servers, but every queried server sees each lookup.',
];

const PROTOCOLS = ['udp', 'tls', 'https'];
const PROTOCOL_LABELS = ['Unencrypted (UDP)', 'DNS-over-TLS', 'DNS-over-HTTPS'];

// Read the provider presets the repo ships, so picking Quad9 is a click rather
// than a research task.
function loadProviders() {
    const raw = readFile(GLib.build_filenamev([ROOT, 'config', 'dns-providers.json']));
    if (!raw) return [];
    try {
        const parsed = JSON.parse(raw);
        return Array.isArray(parsed?.providers) ? parsed.providers : [];
    } catch (e) {
        return [];
    }
}

// nmcli reports the servers actually in force per device.
async function currentServers() {
    const res = await runCmd(['nmcli', '-t', '-f', 'IP4.DNS,IP6.DNS', 'device', 'show'],
        { timeoutMs: READ_TIMEOUT_MS });
    if (!res.ok) return [];
    const out = [];
    for (const line of res.stdout.split('\n')) {
        const m = line.match(/^IP[46]\.DNS\[\d+\]:\s*(.+)$/);
        if (m && m[1].trim()) out.push(m[1].trim());
    }
    return [...new Set(out)];
}

// The connections we would repoint: the active ones that carry IP config.
async function activeConnections() {
    const res = await runCmd(['nmcli', '-t', '-f', 'NAME,UUID,TYPE,DEVICE', 'connection', 'show', '--active'],
        { timeoutMs: READ_TIMEOUT_MS });
    if (!res.ok) return [];
    return res.stdout.trim().split('\n')
        .map((l) => l.split(/(?<!\\):/).map((s) => s.replace(/\\:/g, ':')))
        .filter(([name, uuid, type]) => name && uuid && type !== 'loopback')
        .map(([name, uuid, type, device]) => ({ name, uuid, type, device }));
}

// How many of the DNS servers NetworkManager reports are the resolver: 'all',
// 'some', 'none', or null when it reports none.
export function resolverRouting(servers) {
    if (!servers.length) return null;
    const ours = servers.filter((server) => server.startsWith(RESOLVER_ADDRESS)).length;
    if (ours === servers.length) return 'all';
    return ours ? 'some' : 'none';
}

// Status line shown directly under the DNS page title.
export function resolverStatusText({ hasBinaries, hasPrivilegedCtl, known = true, active, routed = null }) {
    if (!hasBinaries) {
        return 'Workspace resolver is not installed. Using your connection\'s DNS servers.';
    }
    if (!hasPrivilegedCtl) {
        return 'Workspace resolver is not installed system-wide. Using your connection\'s DNS servers.';
    }
    if (!known) {
        return 'Could not read the Workspace resolver\'s status.';
    }
    if (active && routed === 'all') {
        return `Workspace resolver is on. Queries go through ${RESOLVER_ADDRESS}.`;
    }
    if (active && routed === 'some') {
        return 'Workspace resolver is on, but some connections use other DNS servers.';
    }
    if (active && routed === 'none') {
        // The service can run while no connection points at it, for example
        // after a switch-over that was undone but could not stop the service.
        return 'Workspace resolver is running, but your connections do not use it.';
    }
    if (active) {
        return 'Workspace resolver is on.';
    }
    return 'Workspace resolver is off. Using your connection\'s DNS servers.';
}

function build(ctx) {
    const resolverSwitch = new Gtk.Switch({ active: false, sensitive: false });
    resolverSwitch.set_tooltip_text('Turn the Workspace DNS resolver on or off');
    resolverSwitch.update_property([Gtk.AccessibleProperty.LABEL], ['Use Workspace resolver']);

    const { widget, box, subtitle: statusNote } = page('DNS', 'Reading DNS status…', {
        headerEnd: resolverSwitch,
    });

    let destroyed = false;

    const resolverBin = firstExisting(RESOLVER_BIN);
    const ctlBin = firstExisting(CTL_BIN);
    const privilegedCtl = GLib.file_test(CTL_SYSTEM, GLib.FileTest.IS_EXECUTABLE) ? CTL_SYSTEM : null;
    const hasBinaries = Boolean(resolverBin && ctlBin);
    const hasPrivilegedCtl = Boolean(privilegedCtl);
    const canControl = hasBinaries && hasPrivilegedCtl;

    // --- live status -------------------------------------------------------
    // Keep live status at full contrast while the resolver is off.
    const inUse = group('Resolving through', []);
    box.append(inUse);

    // The resolver configuration groups are dimmed while the resolver is off, but
    // stay editable: turning it on runs a probe against these servers, so on a
    // network that blocks the defaults the user must be able to pick others first.
    const bodyBox = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
    bodyBox.add_css_class('settings-page-body');
    bodyBox.add_css_class('off');
    box.append(bodyBox);

    // --- the resolver ------------------------------------------------------
    // Working copy of the config. Nothing is written until the user acts.
    let servers = [
        { address: '9.9.9.9', protocol: 'tls', name: 'dns.quad9.net' },
        { address: '1.1.1.1', protocol: 'tls', name: 'cloudflare-dns.com' },
    ];
    let strategy = 'failover';
    let unit = { installed: false, enabled: false, active: false, configured: false };
    let statusLoaded = false;
    let busy = false;
    let syncingSwitch = false;
    // Bumped when a change starts, so a status read that began before it is dropped.
    let changeEpoch = 0;
    let syncIdle = 0;

    const serverGroup = group('Servers', [],
        'Enter servers as IP addresses, even for DNS-over-HTTPS. Because this is the system resolver, it cannot look up a provider\'s hostname before resolving names.');

    const say = (text) => { if (!destroyed && statusNote) statusNote.set_label(text); };

    const syncControls = () => {
        if (destroyed) return;
        const active = Boolean(unit.active);
        syncingSwitch = true;
        resolverSwitch.set_active(active);
        resolverSwitch.set_sensitive(canControl && statusLoaded && !busy);
        syncingSwitch = false;
        if (active) bodyBox.remove_css_class('off');
        else bodyBox.add_css_class('off');
    };

    // GTK sets the switch's accessible checked state after `notify::active`
    // returns. Moving the switch back from inside that handler would leave a
    // screen reader announcing the requested state, so put it back from an idle.
    const queueSync = () => {
        if (syncIdle || destroyed) return;
        syncIdle = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
            syncIdle = 0;
            syncControls();
            return GLib.SOURCE_REMOVE;
        });
    };

    const beginChange = () => {
        busy = true;
        changeEpoch++;
        queueSync();
    };

    // Run the control helper. `status` is a plain read and runs directly;
    // anything that changes the system goes through pkexec, which raises the
    // shell's authorization modal.
    const ctl = async (verb, stdin = null) => {
        if (!ctlBin) return { ok: false, stderr: 'workspace-resolver-ctl is not installed' };
        if (verb === 'status') return runCmd([ctlBin, 'status'], { timeoutMs: READ_TIMEOUT_MS });
        // Root only ever runs the installed, root-owned copy (see CTL_SYSTEM).
        if (!privilegedCtl) {
            return { ok: false, stderr: 'workspace-resolver-ctl is not installed system-wide. Run the session installer first.' };
        }
        if (stdin !== null) {
            // The helper reads the config from stdin, and pkexec does pass it
            // through. Writing it into the child directly avoids a temp file
            // that would briefly hold the config where another local process
            // could read or swap it.
            return runCmdWithInput(['pkexec', privilegedCtl, verb], stdin,
                { timeoutMs: PRIVILEGED_TIMEOUT_MS });
        }
        return runCmd(['pkexec', privilegedCtl, verb], { timeoutMs: PRIVILEGED_TIMEOUT_MS });
    };

    const configJson = () => JSON.stringify({
        listen: [`${RESOLVER_ADDRESS}:53`],
        strategy,
        servers,
    }, null, 2);

    // Resolve a name through the PROPOSED upstreams without binding anything.
    // The whole safety story rests on this running while the old resolver is
    // still in charge.
    const probe = async (config = configJson()) => {
        if (!resolverBin) return { ok: false, why: 'workspace-resolver is not installed' };
        // The proposed config goes in the user's runtime dir (0700, tmpfs) and
        // is handed over by env var — the binary never sees the system file, so
        // this cannot disturb a resolver that is already running.
        const path = GLib.build_filenamev([GLib.get_user_runtime_dir(), 'workspace-resolver-probe.json']);
        try {
            GLib.file_set_contents(path, config);
        } catch (e) {
            return { ok: false, why: `could not stage a config to test: ${e.message}` };
        }
        const res = await runCmd([resolverBin, '--probe', 'example.com'],
            { timeoutMs: MUTATE_TIMEOUT_MS, env: { WORKSPACE_RESOLVER_CONFIG: path } });
        try { Gio.File.new_for_path(path).delete(null); } catch (e) { /* best effort */ }
        try {
            const parsed = JSON.parse(res.stdout.trim().split('\n').pop() || '{}');
            return parsed.ok
                ? { ok: true, ms: parsed.ms }
                : { ok: false, why: parsed.error || 'the lookup failed' };
        } catch (e) {
            return { ok: false, why: (res.stderr || 'the probe produced no answer').trim().split('\n')[0] };
        }
    };

    // --- rendering ---------------------------------------------------------
    const renderServers = () => {
        clearCard(serverGroup._card);
        servers.forEach((server, index) => {
            const controls = new Gtk.Box({ spacing: 6 });
            const up = new Gtk.Button({ icon_name: 'go-up-symbolic', sensitive: index > 0 });
            up.set_tooltip_text('Move up to raise failover priority');
            up.connect('clicked', () => {
                [servers[index - 1], servers[index]] = [servers[index], servers[index - 1]];
                renderServers();
            });
            const remove = new Gtk.Button({ icon_name: 'list-remove-symbolic' });
            remove.set_tooltip_text('Remove');
            remove.connect('clicked', () => {
                servers.splice(index, 1);
                renderServers();
            });
            controls.append(up);
            controls.append(remove);
            const label = PROTOCOL_LABELS[PROTOCOLS.indexOf(server.protocol)] || server.protocol;
            const detail = server.name ? `${label} · ${server.name}` : label;
            addRow(serverGroup._card, row(server.address, detail, controls));
        });
        if (!servers.length) {
            addRow(serverGroup._card, row('No servers configured', 'Add one below, or pick a provider.'));
        }
    };

    // Adding a server by hand: address + protocol + certificate name.
    const addServerRow = () => {
        const boxRow = new Gtk.Box({ spacing: 6 });
        const address = new Gtk.Entry({ placeholder_text: 'IP address', width_chars: 14 });
        const proto = Gtk.DropDown.new_from_strings(PROTOCOL_LABELS);
        const certName = new Gtk.Entry({ placeholder_text: 'certificate name', width_chars: 16, sensitive: false });
        proto.connect('notify::selected', () => {
            // TLS and HTTPS authenticate the server by certificate, so the name
            // is not optional for them.
            certName.set_sensitive(PROTOCOLS[proto.get_selected()] !== 'udp');
        });
        const add = new Gtk.Button({ icon_name: 'list-add-symbolic' });
        add.add_css_class('suggested-action');
        add.connect('clicked', () => {
            const ip = address.get_text().trim();
            const protocol = PROTOCOLS[proto.get_selected()];
            const cert = certName.get_text().trim();
            if (!ip) return ctx.oops('Enter the server\'s IP address.');
            if (protocol !== 'udp' && !cert) {
                return ctx.oops(`${PROTOCOL_LABELS[proto.get_selected()]} checks the server's certificate, so enter its certificate hostname, such as dns.quad9.net.`);
            }
            servers.push(protocol === 'udp' ? { address: ip, protocol }
                : { address: ip, protocol, name: cert });
            address.set_text('');
            certName.set_text('');
            renderServers();
            return undefined;
        });
        boxRow.append(address);
        boxRow.append(proto);
        boxRow.append(certName);
        boxRow.append(add);
        return row('Add server', 'Encrypted servers need the name on their certificate', boxRow);
    };

    const providerRow = () => {
        const providers = loadProviders();
        const dd = Gtk.DropDown.new_from_strings(
            ['Choose a provider…', ...providers.map((p) => p.label)]);
        const useEncrypted = new Gtk.CheckButton({ label: 'Encrypted', active: true });
        const apply = new Gtk.Button({ label: 'Use' });
        apply.connect('clicked', () => {
            const provider = providers[dd.get_selected() - 1];
            if (!provider) return ctx.oops('Pick a provider first.');
            const kind = useEncrypted.get_active() ? 'tls' : 'udp';
            const list = provider.servers[kind] || provider.servers.tls || provider.servers.udp || [];
            if (!list.length) return ctx.oops(`${provider.label} publishes no ${kind.toUpperCase()} servers.`);
            servers = list.map((s) => ({ ...s, protocol: kind }));
            renderServers();
            return undefined;
        });
        const controls = new Gtk.Box({ spacing: 8 });
        controls.append(useEncrypted);
        controls.append(dd);
        controls.append(apply);
        const note = providers.length ? 'Replaces the list above' : 'No provider list found';
        return row('Provider presets', note, controls);
    };

    const buildActionGroup = () => {
        if (!hasBinaries) {
            return group(null, [row('Workspace resolver',
                'workspace-resolver is not installed, so custom strategies and DNS-over-HTTPS are unavailable.',
                dim('Unavailable'))]);
        }
        if (!hasPrivilegedCtl) {
            // A checkout build can test settings but never switch the machine
            // over: the switch runs as root, and root runs the installed copy only.
            return group(null, [row('Workspace resolver',
                'workspace-resolver is built but not installed system-wide. Run desktop/session/install-systemd-session.sh to install it.',
                dim('Not installed'))]);
        }
        // The result has its own line. The status above is read again every few seconds.
        const testRow = buttonRow('Test these settings',
            'Resolves a name through the servers above without changing anything',
            'Test', async () => {
                if (busy) return;
                beginChange();
                testRow._subtitle.set_label('Testing…');
                let result;
                try {
                    result = await probe();
                } finally {
                    busy = false;
                }
                if (destroyed) return;
                syncControls();
                testRow._subtitle.set_label(result.ok
                    ? `These servers work. Answered in ${result.ms} ms.`
                    : `These servers did not resolve: ${result.why}`);
                refresh();
            });
        return group(null, [testRow]);
    };

    // --- the switch-over ---------------------------------------------------
    // The four properties that decide where a connection's DNS goes. IPv6 is in
    // here for a reason: a connection that gets nameservers over DHCPv6 or a
    // router advertisement will happily keep resolving through them, so
    // repointing IPv4 alone leaves every AAAA-capable lookup escaping the
    // resolver — silently, while the page reports that everything is encrypted.
    const DNS_PROPS = ['ipv4.dns', 'ipv4.ignore-auto-dns', 'ipv6.dns', 'ipv6.ignore-auto-dns'];

    // Where a connection's ORIGINAL DNS settings are kept while ours are in
    // force. Without this, turning the resolver off would "restore" a hand-
    // configured connection to automatic DNS and lose the user's servers for
    // good — the settings are only in NetworkManager, and we overwrote them.
    const savedPath = () => GLib.build_filenamev(
        [GLib.get_user_state_dir(), 'workspace', 'dns-previous.json']);

    const readSaved = () => {
        const raw = readFile(savedPath());
        if (!raw) return {};
        try {
            const parsed = JSON.parse(raw);
            return parsed && typeof parsed === 'object' ? parsed : {};
        } catch (e) {
            return {};
        }
    };

    const writeSaved = (state) => {
        try {
            GLib.mkdir_with_parents(GLib.path_get_dirname(savedPath()), 0o755);
            // Names of networks are nobody else's business.
            GLib.file_set_contents_full(savedPath(), `${JSON.stringify(state, null, 2)}\n`, GLib.FileSetContentsFlags.CONSISTENT, 0o600);
            return true;
        } catch (e) {
            logError(e, 'workspace-settings: could not record the previous DNS settings');
            return false;
        }
    };

    /**
     * Split one `nmcli -t` line at its field separator, which is the first colon that is
     * not backslash-escaped.
     *
     * Terse output escapes the separator inside values, so an IPv6 server comes back as
     * `ipv6.dns:2001\:4860\:4860\:\:8888`. Splitting on the first colon of all still
     * finds the right one here — the keys we ask for contain no colons — but scanning for
     * an UNESCAPED one is what makes that a property of the parser rather than a
     * coincidence of the field list.
     */
    const splitTerse = (line) => {
        for (let i = 0; i < line.length; i++) {
            if (line[i] === '\\') { i += 1; continue; }
            if (line[i] === ':') return [line.slice(0, i), line.slice(i + 1)];
        }
        return null;
    };

    /**
     * Undo that escaping. Without this the saved copy of an IPv6 server keeps its
     * backslashes, and handing `2001\:4860\:4860\:\:8888` back to
     * `nmcli connection modify` writes it literally — NetworkManager rejects it, and the
     * profile's original IPv6 servers can never be restored. It stays redirected instead.
     */
    const unescapeTerse = (v) => v.replace(/\\(.)/g, '$1');

    // Read the four properties off one connection.
    const readDnsProps = async (uuid) => {
        const res = await runCmd(['nmcli', '-t', '-f', DNS_PROPS.join(','),
            'connection', 'show', uuid], { timeoutMs: READ_TIMEOUT_MS });
        if (!res.ok) return null;
        const out = {};
        for (const line of res.stdout.split('\n')) {
            const parts = splitTerse(line);
            if (!parts) continue;
            const [key, value] = parts;
            if (DNS_PROPS.includes(key)) out[key] = unescapeTerse(value);
        }
        return out;
    };

    const applyDnsProps = async (uuid, props) => {
        const args = ['nmcli', 'connection', 'modify', uuid];
        for (const key of DNS_PROPS) args.push(key, props[key] ?? '');
        return runCmd(args, { timeoutMs: MUTATE_TIMEOUT_MS });
    };

    // Re-activating is what makes a change take effect now rather than at the
    // next reconnect.
    /**
     * Does NetworkManager still know this uuid? `true` / `false` / `null` for "could not
     * find out".
     *
     * The distinction is the point. Deciding a profile is DELETED lets us drop its saved
     * original, and a plain command-failed check cannot tell "no such connection" from
     * "nmcli timed out" — so one transient hiccup would discard the only copy of
     * somebody's DNS settings and let the resolver stop on top of it. Asked by listing
     * the uuids: if the list itself fails we know nothing, and knowing nothing must not
     * look like proof.
     */
    const connectionExists = async (uuid) => {
        const res = await runCmd(['nmcli', '-t', '-f', 'uuid', 'connection', 'show'],
            { timeoutMs: READ_TIMEOUT_MS });
        if (!res.ok) return null;
        return res.stdout.split('\n').some((line) => line.trim() === uuid);
    };

    /** Bring connections back up, returning the names that would not come. */
    const reactivate = async (connections) => {
        const stuck = [];
        for (const c of connections) {
            const res = await runCmd(['nmcli', 'connection', 'up', c.uuid], { timeoutMs: MUTATE_TIMEOUT_MS });
            if (!res.ok) stuck.push(c.name);
        }
        return stuck;
    };

    // Point every active connection at our resolver, recording what was there
    // first. IPv6 gets no servers at all rather than a second address to listen
    // on: ignore-auto-dns with an empty list means the connection contributes no
    // IPv6 nameservers, so there is nothing for a lookup to leak to.
    const takeOverDns = async () => {
        const connections = await activeConnections();
        const saved = readSaved();
        const failures = [];

        // Read and persist every profile's original DNS before changing any
        // connection. Skipping a profile whose read fails keeps restoreDns from
        // falling back to automatic DNS and discarding hand-configured servers.
        const recorded = new Set();
        for (const c of connections) {
            const before = await readDnsProps(c.uuid);
            if (destroyed) return { failures, connections };
            // Only record the FIRST time: enabling twice must not overwrite the
            // user's originals with our own values.
            if (before && !saved[c.uuid]) saved[c.uuid] = { name: c.name, props: before };
            if (before || saved[c.uuid]) recorded.add(c.uuid);
            else failures.push(`${c.name}: could not read its current DNS, so it was left alone`);
        }
        if (!writeSaved(saved)) {
            return {
                failures: [
                    'could not record your current DNS settings, so nothing was changed. '
                    + 'Check that ~/.local/state is writable and has free space.',
                ],
                connections: [],
                aborted: true,
            };
        }

        const changed = [];
        for (const c of connections) {
            if (destroyed) return { failures, connections };
            if (!recorded.has(c.uuid)) continue;
            const res = await applyDnsProps(c.uuid, {
                'ipv4.dns': RESOLVER_ADDRESS,
                'ipv4.ignore-auto-dns': 'yes',
                'ipv6.dns': '',
                'ipv6.ignore-auto-dns': 'yes',
            });
            if (res.ok) changed.push(c);
            else failures.push(`${c.name}: ${(res.stderr || '').trim().split('\n').pop()}`);
        }
        // Only the ones we actually changed need bouncing — and one that will not come
        // back up is not a success. Its LIVE DNS is still whatever it was, so the
        // machine-wide getent check that follows can pass on the strength of another
        // connection while this one quietly never went through the resolver at all.
        const stuck = await reactivate(changed);
        for (const name of stuck) {
            failures.push(`${name}: changed, but the connection would not come back up`);
        }
        return { failures, connections: changed };
    };

    // Put every connection back exactly as it was. A connection we have no
    // record for falls back to automatic DNS, which is the only sensible guess —
    // and the caller says so rather than pretending it was a clean restore.
    const restoreDns = async () => {
        const connections = await activeConnections();
        const saved = readSaved();
        const guessed = [];
        // Only profiles that are OURS to put back — and all of them, not just the ones
        // connected right now: a profile redirected during takeover that has since
        // disconnected is not in the active list, so it kept pointing at 127.0.0.60, and
        // reconnecting it after the resolver stops means no DNS at all. nmcli edits a
        // profile by uuid whether or not it is up. Everything we recorded, plus any
        // active profile whose DNS is currently our resolver — that one we clearly
        // redirected and then lost the record for, and leaving it would strand it at an
        // address with nothing listening.
        //
        // Emphatically NOT "every active connection": one that came up after takeover
        // with its own hand-configured servers was never touched by us, and sending it
        // through the automatic-DNS fallback would erase exactly the settings this code
        // exists to protect.
        const byUuid = new Map();
        for (const [uuid, entry] of Object.entries(saved)) {
            byUuid.set(uuid, { uuid, name: entry?.name || uuid });
        }
        for (const c of connections) {
            if (byUuid.has(c.uuid)) continue;
            const now = await readDnsProps(c.uuid);
            if (destroyed) return { guessed, failed: [] };
            // The EXACT shape takeover writes, not merely "mentions our address". A
            // profile that lists 127.0.0.60 among its own hand-configured servers is
            // not ours, and adopting it sends it through the no-record fallback that
            // replaces its IPv4 and IPv6 servers with automatic — destroying precisely
            // the settings this code exists to protect.
            const ours =
                now &&
                now['ipv4.dns'] === RESOLVER_ADDRESS &&
                now['ipv4.ignore-auto-dns'] === 'yes' &&
                !now['ipv6.dns'] &&
                now['ipv6.ignore-auto-dns'] === 'yes';
            if (ours) byUuid.set(c.uuid, c);
        }
        const failed = [];
        for (const c of byUuid.values()) {
            const entry = saved[c.uuid];
            let res;
            if (entry?.props) {
                res = await applyDnsProps(c.uuid, entry.props);
            } else {
                guessed.push(c.name);
                res = await applyDnsProps(c.uuid, {
                    'ipv4.dns': '', 'ipv4.ignore-auto-dns': 'no',
                    'ipv6.dns': '', 'ipv6.ignore-auto-dns': 'no',
                });
            }
            // The record is dropped only when the profile really went back. If
            // NetworkManager refused or timed out, forgetting the original would leave
            // the profile pointed at 127.0.0.60 with nothing listening AND no copy of
            // what it used to say — the one state there is no way back from. Keeping it
            // means the next attempt, or the next session, can still put it right.
            if (res?.ok) {
                delete saved[c.uuid];
            } else if ((await connectionExists(c.uuid)) === false) {
                // The profile is GONE — definitely, not "we could not ask". There is
                // nothing left to restore and never will be, so the record goes with it:
                // keeping it would fail the same way at every disable and leave the
                // resolver impossible to turn off, which is a worse end state than the
                // one this record protects against. A `null` answer means we could not
                // find out, and falls through to the failure list where it belongs.
                delete saved[c.uuid];
            } else {
                failed.push(c.name);
            }
        }
        writeSaved(saved);
        // Bounce only what we changed AND is actually up. An untouched connection has no
        // reason to be dropped and brought back, and one that is down will read its
        // profile when it next connects.
        const active = new Set(connections.map((c) => c.uuid));
        const stuck = await reactivate([...byUuid.values()].filter((c) => active.has(c.uuid)));
        // A profile whose file was rewritten but which would not come back up still has
        // 127.0.0.60 in its LIVE state. Stopping the resolver on top of that is exactly
        // the failure the `failed` list exists to prevent, so it counts the same.
        for (const name of stuck) {
            if (!failed.includes(name)) failed.push(name);
        }
        return { guessed, failed };
    };

    const runResolverChange = async (work) => {
        beginChange();
        try {
            await work();
        } finally {
            // Read the real state before releasing the switch. Otherwise it is
            // clickable for the length of a status read while still showing the
            // state from before the change, and a click repeats the change.
            try {
                await refresh();
            } finally {
                busy = false;
                syncControls();
            }
        }
    };

    const enableResolver = () => runResolverChange(async () => {
        // One snapshot for the probe and the save, so an edit made while the
        // probe runs is never saved without being tested.
        const config = configJson();
        // 1. Prove the upstreams work while the CURRENT resolver is still
        //    the one in charge. Everything after this can be undone; a
        //    machine that cannot resolve cannot easily be fixed.
        say('Checking that these servers can resolve…');
        const probed = await probe(config);
        if (destroyed) return;
        if (!probed.ok) {
            ctx.oops(`Not switching over: these servers did not resolve (${probed.why}). Nothing was changed.`);
            say('');
            return;
        }

        say('Saving the configuration…');
        const wrote = await ctl('set-config', config);
        if (destroyed) return;
        if (!wrote.ok) {
            ctx.oops(`Could not save the resolver configuration: ${(wrote.stderr || 'authorization was refused').trim().split('\n').pop()}`);
            say('');
            return;
        }

        say('Starting the resolver…');
        const started = await ctl('enable');
        if (destroyed) return;
        if (!started.ok) {
            ctx.oops(`Could not start the resolver: ${(started.stderr || 'authorization was refused').trim().split('\n').pop()}`);
            say('');
            return;
        }

        say('Pointing this machine at it…');
        const { failures, aborted } = await takeOverDns();
        if (destroyed) return;
        if (aborted) {
            // No NetworkManager profile was touched, so there is nothing to restore
            // — but the resolver service IS running by now, started a few lines up.
            // Leaving it up would show as "active" in the UI while nothing points at
            // it, and switching that off later would run a restore with no saved
            // record and replace hand-configured DNS with automatic. Put it back.
            const undone = await ctl('disable');
            if (destroyed) return;
            // Say what actually happened. Reporting "nothing was changed" while the
            // resolver is still running would be a lie, and the one thing that could
            // put it right — a later disable — has no backup to restore from.
            ctx.oops(undone.ok
                ? `Not switching over: ${failures.join(' ')}`
                : `Not switching over: ${failures.join(' ')} Could not stop the resolver either: ${(undone.stderr || 'authorization was refused').trim().split('\n').pop()}. `
                  + 'It is still running, and your DNS was not changed, so nothing '
                  + 'is broken. Stop it from here once that is fixed.');
            say('');
            return;
        }

        // 2. Verify through the REAL path, not the probe. If name
        //    resolution is broken now, put it back immediately — this is
        //    the step that makes the feature safe to try.
        // `getent hosts` goes through NSS exactly as an application would,
        // which is the point: the probe proved the upstreams work, this
        // proves the SYSTEM is actually reaching them.
        const check = await runCmd(['getent', 'hosts', 'example.com'],
            { timeoutMs: MUTATE_TIMEOUT_MS });
        if (destroyed) return;
        if (!check.ok) {
            say('Lookup failed. Restoring your previous DNS…');
            const back = await restoreDns();
            if (destroyed) return;
            if (back.failed.length) {
                // Same rule as the disable path: a profile still pointing at the
                // resolver must not be stranded by stopping it. Leave it up.
                ctx.oops(
                    'The resolver started, but DNS lookup failed and previous settings could not be restored for '
                    + `${back.failed.join(', ')}. `
                    + 'The resolver is still running so those connections keep working. '
                    + 'Existing backups are kept for profiles that could not be updated.'
                );
                return;
            }
            await ctl('disable');
            if (destroyed) return;
            ctx.oops('The resolver started, but DNS lookup failed. Your previous DNS settings were restored.');
        } else if (failures.length) {
            ctx.oops(`Some connections kept their own DNS: ${failures.join('; ')}`);
        }
    });

    const disableResolver = () => runResolverChange(async () => {
        say('Restoring your connection\'s DNS…');
        // Order matters: hand DNS back BEFORE stopping the resolver, so
        // there is never a moment pointing at something that isn't running.
        const { guessed, failed } = await restoreDns();
        if (destroyed) return;
        if (guessed.length) {
            ctx.oops(`No record of the previous DNS settings for ${guessed.join(', ')}, so ${guessed.length === 1 ? 'it was' : 'they were'} set back to automatic. Check them if you had servers configured by hand.`);
        }
        if (failed.length) {
            // Those profiles still point at the resolver, so stopping it now would
            // take their DNS away entirely. Better a working resolver nobody asked
            // for than a machine that cannot resolve: leave it running and say so.
            // Their originals are still recorded, so trying again can finish the job.
            ctx.oops(
                `Could not restore DNS for ${failed.join(', ')}, so the resolver is `
                + 'still running. Turning it off now would leave those connections '
                + 'without DNS. Existing backups are kept for profiles that could not be updated. Try again.'
            );
            return;
        }
        const stopped = await ctl('disable');
        if (destroyed) return;
        if (!stopped.ok) {
            ctx.oops(`Could not stop the resolver: ${(stopped.stderr || 'authorization was refused').trim().split('\n').pop()}`);
        }
    });

    resolverSwitch.connect('notify::active', () => {
        if (syncingSwitch) return;
        const want = resolverSwitch.get_active();
        // Keep the switch at the current real state until the system change finishes.
        queueSync();
        if (busy || !canControl || !statusLoaded) return;
        // Putting the switch back to the real state is never a request.
        if (want === Boolean(unit.active)) return;
        if (want) enableResolver(); else disableResolver();
    });

    // --- refresh -----------------------------------------------------------
    const readStatus = async () => {
        const epoch = changeEpoch;
        const [inUseServers, status] = await Promise.all([
            currentServers(),
            ctlBin ? ctl('status') : Promise.resolve({ ok: false }),
        ]);
        if (destroyed) return;
        // A change started while this read ran, so the result is older than the
        // change. The change reads the status again when it finishes.
        if (epoch !== changeEpoch) return;
        let parsed = null;
        if (status.ok) {
            try { parsed = JSON.parse(status.stdout.trim()); } catch (e) { parsed = null; }
        }
        if (parsed && typeof parsed === 'object' && typeof parsed.active === 'boolean') {
            unit = { ...unit, ...parsed };
            statusLoaded = true;
        } else {
            // Without a status the switch would show "off" whatever the service
            // is doing, so it stays locked until a read succeeds.
            statusLoaded = false;
        }

        clearCard(inUse._card);
        if (inUseServers.length) {
            for (const server of inUseServers) {
                const ours = server.startsWith(RESOLVER_ADDRESS);
                addRow(inUse._card, row(server,
                    ours ? 'Workspace resolver' : 'From this connection', null));
            }
        } else {
            addRow(inUse._card, row('No DNS servers reported',
                'NetworkManager has no active DNS servers right now.'));
        }
        const routed = resolverRouting(inUseServers);
        say(resolverStatusText({
            hasBinaries, hasPrivilegedCtl, known: statusLoaded, active: Boolean(unit.active), routed,
        }));
        syncControls();
    };

    // One read at a time. A call while a read runs queues one more read after it,
    // so a refresh asked for after a change never returns the older result.
    let refreshing = null;
    let refreshAgain = false;
    const refresh = () => {
        if (destroyed) return Promise.resolve();
        if (refreshing) {
            refreshAgain = true;
            return refreshing;
        }
        refreshing = (async () => {
            try {
                do {
                    refreshAgain = false;
                    await readStatus();
                } while (refreshAgain && !destroyed);
            } finally {
                refreshing = null;
            }
        })();
        return refreshing;
    };

    bodyBox.append(serverGroup);
    bodyBox.append(group(null, [providerRow(), addServerRow()]));
    const strategyRow = comboRow('Strategy', STRATEGY_NOTES[0], STRATEGY_LABELS, 0, (idx) => {
        strategy = STRATEGIES[idx];
        // `row()` hands back its subtitle label precisely so this does not have
        // to walk the widget tree and break the next time the layout changes.
        strategyRow._subtitle?.set_label(STRATEGY_NOTES[idx]);
    });
    bodyBox.append(group('How they are used', [strategyRow],
        'Encrypted DNS hides lookups from your local network, not from the DNS provider you choose.'));
    bodyBox.append(buildActionGroup());

    renderServers();
    syncControls();
    refresh();

    // Poll only while this page is visible. The stack unmaps hidden pages and window
    // close unmaps every page, so no timer runs while DNS is off screen.
    // A window that the user is not working in may be on another workspace, where GTK
    // still calls it mapped. It looks every two minutes.
    let poll = 0;
    let turn = 0;
    const stopPolling = () => {
        if (poll) GLib.source_remove(poll);
        poll = 0;
    };
    widget.connect('map', () => {
        if (!busy) refresh();
        if (!poll) {
            poll = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 10, () => {
                turn = (turn + 1) % 12;
                if (!busy && (turn === 0 || ctx.getWindow()?.is_active)) refresh();
                return GLib.SOURCE_CONTINUE;
            });
        }
    });
    widget.connect('unmap', stopPolling);
    ctx.onTeardown(() => {
        destroyed = true;
        stopPolling();
        if (syncIdle) GLib.source_remove(syncIdle);
        syncIdle = 0;
    });

    return widget;
}

export default {
    id: 'dns',
    title: 'DNS',
    icon: 'network-server-symbolic',
    group: 'Connectivity',
    keywords: ['dns', 'resolver', 'nameserver', 'doh', 'dot', 'dns-over-tls',
        'dns-over-https', 'encrypted', 'quad9', 'cloudflare', 'round robin', 'failover'],
    sections: [
        { title: "Servers", keywords: ["nameserver", "upstream", "add"] },
        { title: "Provider presets", keywords: ["quad9", "cloudflare", "google", "mullvad", "adguard"] },
        { title: "How they are used", keywords: ["strategy", "round robin", "failover", "race", "adaptive"] },
        { title: "Encrypted DNS", label: "Add server", keywords: ["dns over tls", "dns over https", "doh", "dot", "privacy"] },
    ],
    build,
};
