// Headless checks for the Network page's Tailscale integration: status parser,
// hostile input handling, AuthURL validation, argv builder, and subprocess runner
// against a fake `tailscale` script first on PATH.
//
//   dbus-run-session -- gjs -m desktop/workspace-settings/tests/network-tailscale.test.js
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';

import {
    MAX_NAME_LEN,
    MAX_EXIT_LABEL_NAME_LEN,
    MAX_OS_LEN,
    MAX_URL_LEN,
    MAX_VISIBLE_PEERS,
    sanitizeText,
    isValidIp,
    ipFamily,
    isAllowedAuthUrl,
    isPermissionError,
    isDaemonDownError,
    parseStatusJson,
    parseStatusResult,
    buildStatusArgv,
    buildUpArgv,
    buildDownArgv,
    buildExitNodeArgv,
    buildExitNodeOptions,
    createTailscaleRunner,
    buildTailscale,
    signInMethod,
    parseHttpsOrigin,
    writeAllAsync,
    OUTPUT_LIMIT_MSG,
    MAX_CLI_STDERR_BYTES,
} from '../pages/network-tailscale.js';

// Child mode for the page-open check (section 10): the parent runs this file
// again on its own broadway display, so only the page code runs here.
const PAGE_CHILD = 'WORKSPACE_TAILSCALE_PAGE_CHILD';
if (GLib.getenv(PAGE_CHILD)) {
    await runPageChild();
    System.exit(0);
}

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

const eqJson = (a, b) => JSON.stringify(a) === JSON.stringify(b);

const SAMPLE_RUNNING = {
    Version: '1.104.2',
    BackendState: 'Running',
    AuthURL: '',
    TailscaleIPs: ['100.64.0.1', 'fd7a:115c:a1e0::1'],
    CurrentTailnet: {
        Name: 'example-tailnet.ts.net',
        MagicDNSSuffix: 'example-tailnet.ts.net',
        MagicDNSEnabled: true,
    },
    Self: {
        ID: 'self-1',
        HostName: 'laptop',
        DNSName: 'laptop.example-tailnet.ts.net.',
        OS: 'linux',
        TailscaleIPs: ['100.64.0.1', 'fd7a:115c:a1e0::1'],
        Online: true,
        ExitNode: false,
        ExitNodeOption: false,
    },
    ExitNodeStatus: {
        ID: 'peer-nas',
        Online: true,
        TailscaleIPs: ['100.64.0.2/32', 'fd7a:115c:a1e0::2/128'],
    },
    Peer: {
        'nodekey:phone': {
            ID: 'peer-phone',
            HostName: 'phone',
            DNSName: 'phone.example-tailnet.ts.net.',
            OS: 'android',
            TailscaleIPs: ['100.64.0.3', 'fd7a:115c:a1e0::3'],
            Online: true,
            ExitNode: false,
            ExitNodeOption: false,
        },
        'nodekey:nas': {
            ID: 'peer-nas',
            HostName: 'nas',
            DNSName: 'nas.example-tailnet.ts.net.',
            OS: 'linux',
            TailscaleIPs: ['100.64.0.2', 'fd7a:115c:a1e0::2'],
            Online: true,
            ExitNode: true,
            ExitNodeOption: true,
        },
        'nodekey:tablet': {
            ID: 'peer-tablet',
            HostName: 'alpha-tablet',
            DNSName: 'alpha-tablet.example-tailnet.ts.net.',
            OS: 'ios',
            TailscaleIPs: ['100.64.0.4'],
            Online: false,
            ExitNode: false,
            ExitNodeOption: true,
        },
        'nodekey:workstation': {
            ID: 'peer-ws',
            HostName: 'Workstation',
            DNSName: 'workstation.example-tailnet.ts.net.',
            OS: 'macos',
            TailscaleIPs: ['100.64.0.5'],
            Online: false,
            ExitNode: false,
            ExitNodeOption: false,
        },
    },
};

// --- Status parser: Running ---
{
    const st = parseStatusJson(JSON.stringify(SAMPLE_RUNNING));
    check('Running status parses cleanly', st.ok === true && st.backendState === 'Running');
    check('Self name trims trailing DNS dot', st.self.name === 'laptop.example-tailnet.ts.net');
    check('Self extracts IPv4 and IPv6', st.self.ipv4 === '100.64.0.1' && st.self.ipv6 === 'fd7a:115c:a1e0::1');
    check('Tailnet name is extracted', st.tailnetName === 'example-tailnet.ts.net');
    check('Peers sort online first, then by name',
        eqJson(st.peers.map((p) => p.name), ['nas', 'phone', 'alpha-tablet', 'Workstation']));
    check('OS labels format cleanly',
        eqJson(st.peers.map((p) => p.os), ['Linux', 'Android', 'iOS', 'macOS']));
    check('Exit nodes include only ExitNodeOption peers',
        eqJson(st.exitNodes.map((p) => p.name), ['nas', 'alpha-tablet']));
    check('Current exit node IP matches active exit node', st.currentExitNodeIp === '100.64.0.2');
    check('No peer overflow for 4 peers', st.visiblePeers.length === 4 && st.overflowPeerCount === 0);
}

// --- Exit node detection via ExitNodeStatus alone (Peer.ExitNode false) ---
{
    const byId = JSON.parse(JSON.stringify(SAMPLE_RUNNING));
    byId.Peer['nodekey:nas'].ExitNode = false;
    const st1 = parseStatusJson(JSON.stringify(byId));
    check('Current exit node resolves via ExitNodeStatus.ID', st1.currentExitNodeIp === '100.64.0.2');

    const byIp = JSON.parse(JSON.stringify(byId));
    byIp.ExitNodeStatus.ID = '';
    const st2 = parseStatusJson(JSON.stringify(byIp));
    check('Current exit node resolves via ExitNodeStatus.TailscaleIPs CIDR', st2.currentExitNodeIp === '100.64.0.2');
}

// --- 50-device cap ---
{
    const big = JSON.parse(JSON.stringify(SAMPLE_RUNNING));
    big.Peer = {};
    for (let i = 0; i < 63; i++) {
        big.Peer[`nodekey:dev-${i}`] = {
            ID: `id-${i}`,
            HostName: `node-${String(i).padStart(2, '0')}`,
            OS: 'linux',
            TailscaleIPs: [`100.64.1.${i + 1}`],
            Online: i % 3 === 0,
            ExitNode: false,
            ExitNodeOption: false,
        };
    }
    const st = parseStatusJson(JSON.stringify(big));
    check('Device list caps visible peers at 50', st.visiblePeers.length === MAX_VISIBLE_PEERS);
    check('Overflow peer count reports remaining 13 devices', st.overflowPeerCount === 13);
    check('Online devices sort ahead of offline devices in capped list',
        st.visiblePeers.slice(0, 21).every((p) => p.online) && !st.visiblePeers[21].online);
}

// --- Malformed and missing JSON ---
{
    const badInputs = [
        '',
        '   ',
        null,
        undefined,
        '{bad json',
        '[]',
        'null',
        '42',
        '"Running"',
        '{}',
        '{"BackendState": 123}',
        '{"BackendState": "UnknownState"}',
        '{"BackendState": "Running"}',
        '{"BackendState": "Running", "Self": null}',
        '{"BackendState": "Running", "Self": []}',
        '{"BackendState": "Running", "Self": {}, "Peer": []}',
        '{"BackendState": "Running", "Self": {"TailscaleIPs": "100.64.0.1"}}',
        '{"BackendState": "Stopped", "TailscaleIPs": 7}',
    ];
    for (let i = 0; i < badInputs.length; i++) {
        let threw = false;
        let res = null;
        try {
            res = parseStatusJson(badInputs[i]);
        } catch (e) {
            threw = true;
        }
        check(`malformed input #${i} never throws and returns status error`,
            !threw && res && res.ok === false && res.error === 'Could not read Tailscale status');
    }

    // Broken individual peer entries and __proto__ key must not throw or poison Object.prototype.
    const rawWeirdPeers = `{
        "BackendState": "Running",
        "Self": { "HostName": "laptop", "TailscaleIPs": ["100.64.0.1"] },
        "Peer": {
            "__proto__": { "ID": "proto", "HostName": "proto-peer", "TailscaleIPs": ["100.64.0.9"], "Online": true },
            "bad1": null,
            "bad2": 42,
            "bad3": ["not", "an", "object"],
            "partial": { "HostName": 1234, "OS": {}, "TailscaleIPs": "bad", "Online": "yes" }
        }
    }`;
    const weird = parseStatusJson(rawWeirdPeers);
    check('Broken peer entries never throw', weird.ok === true && ({}).polluted === undefined);
    check('Partial peer gets safe defaults',
        weird.peers.some((p) => p.name === 'Unnamed device' && p.primaryIp === '' && p.online === false && p.os === ''));
}

// --- Hostile hostname, OS, and IPs ---
{
    const longHost = `<b>evil</b>\n\r\t\u001b[31mred\u001b[0m\u202Espoof_${'A'.repeat(200)}`;
    const hostile = {
        BackendState: 'Running',
        Self: {
            HostName: longHost,
            DNSName: '',
            TailscaleIPs: ['--exit-node=1.2.3.4', '100.64.0.1; id', '100.64.0.999', '100.64.0.1'],
        },
        Peer: {
            'nodekey:hostile': {
                ID: 'hostile-1',
                HostName: longHost,
                OS: `<i>os</i>\u001b[1m\n${'Z'.repeat(80)}`,
                TailscaleIPs: ['100.64.0.8/32', 'not-an-ip', 'fe80::1%eth0', '100.64.0.8'],
                Online: true,
                ExitNode: false,
                ExitNodeOption: true,
            },
        },
    };
    const st = parseStatusJson(JSON.stringify(hostile));
    check('Hostile status parses without throwing', st.ok === true);
    check('Hostile Self name strips escapes, controls, bidi and caps length',
        Array.from(st.self.name).length <= MAX_NAME_LEN
        && !/[\u0000-\u001F\u007F-\u009F\u202A-\u202E]/.test(st.self.name)
        && !st.self.name.includes('[31m')
        && st.self.name.startsWith('<b>evil</b>'));
    const hp = st.peers[0];
    check('Hostile peer name is sanitized and capped',
        Array.from(hp.name).length <= MAX_NAME_LEN
        && !/[\u0000-\u001F\u007F-\u009F\u202A-\u202E]/.test(hp.name));
    check('Hostile peer OS is sanitized and capped',
        Array.from(hp.os).length <= MAX_OS_LEN
        && !/[\u0000-\u001F\u007F-\u009F]/.test(hp.os));
    check('Hostile Self IPs filter down to valid IP only', eqJson(st.self.ips, ['100.64.0.1']));
    check('Hostile Peer IPs filter down to valid IP only', eqJson(hp.ips, ['100.64.0.8']));
    check('sanitizeText handles non-string values safely', sanitizeText(null) === '' && sanitizeText(123) === '');
}

// --- IP validation ---
{
    check('IPv4 valid', isValidIp('100.64.0.1') && ipFamily('100.64.0.1') === 'ipv4');
    check('IPv6 valid', isValidIp('fd7a:115c:a1e0::1') && ipFamily('fd7a:115c:a1e0::1') === 'ipv6');
    check('CIDR rejected', !isValidIp('100.64.0.1/32'));
    check('Flag rejected', !isValidIp('--exit-node=100.64.0.1'));
    check('Zone ID rejected', !isValidIp('fe80::1%eth0'));
    check('Shell metacharacters rejected', !isValidIp('100.64.0.1;id'));
    check('Out-of-range octet rejected', !isValidIp('100.64.0.256'));
    check('Octal IPv4 rejected', !isValidIp('010.0.0.1'));
}

// --- AuthURL allowlist ---
{
    check('Allows login.tailscale.com https URL',
        isAllowedAuthUrl('https://login.tailscale.com/a/1234567890'));
    check('Allows uppercase scheme and host on login.tailscale.com',
        isAllowedAuthUrl('HTTPS://LOGIN.TAILSCALE.COM/a/abc'));
    check('Allows control server host reported by status',
        isAllowedAuthUrl('https://headscale.example.org/register/abc', 'https://headscale.example.org'));
    check('Allows control server host with matching explicit port',
        isAllowedAuthUrl('https://headscale.example.org:8443/register/abc', 'https://headscale.example.org:8443'));
    check('Rejects control server host with mismatched port',
        !isAllowedAuthUrl('https://headscale.example.org:9443/register/abc', 'https://headscale.example.org:8443'));
    check('Rejects plain http on login.tailscale.com',
        !isAllowedAuthUrl('http://login.tailscale.com/a/1234'));
    check('Rejects subdomain suffix spoof',
        !isAllowedAuthUrl('https://login.tailscale.com.evil.example/a/1234'));
    check('Rejects prefix spoof',
        !isAllowedAuthUrl('https://evil-login.tailscale.com/a/1234'));
    check('Rejects userinfo spoof',
        !isAllowedAuthUrl('https://login.tailscale.com@evil.example/a/1234'));
    check('Rejects empty userinfo',
        !isAllowedAuthUrl('https://@login.tailscale.com/a/1234')
        && parseHttpsOrigin('https://@login.tailscale.com/a/1234') === null);
    check('Rejects empty user and password',
        !isAllowedAuthUrl('https://:@login.tailscale.com/a/1234'));
    check('Rejects backslash spoof',
        !isAllowedAuthUrl('https://login.tailscale.com\\@evil.example/a/1234'));
    check('Rejects non-default port on login.tailscale.com',
        !isAllowedAuthUrl('https://login.tailscale.com:8443/a/1234'));
    check('Rejects javascript URI', !isAllowedAuthUrl('javascript:alert(1)'));
    check('Rejects file URI', !isAllowedAuthUrl('file:///etc/passwd'));
    check('Rejects non-https ControlURL',
        !isAllowedAuthUrl('https://headscale.example.org/a/1', 'http://headscale.example.org'));
    check('Rejects oversized AuthURL',
        !isAllowedAuthUrl(`https://login.tailscale.com/${'a'.repeat(MAX_URL_LEN)}`));

    const needsLogin = parseStatusJson(JSON.stringify({
        BackendState: 'NeedsLogin',
        AuthURL: 'https://headscale.example.org/register/xyz',
        ControlURL: 'https://headscale.example.org',
    }));
    check('NeedsLogin status marks matching control server AuthURL allowed',
        needsLogin.ok && needsLogin.backendState === 'NeedsLogin' && needsLogin.authUrlAllowed === true);

    const evilLogin = parseStatusJson(JSON.stringify({
        BackendState: 'NeedsLogin',
        AuthURL: 'https://evil.example/phish',
    }));
    check('NeedsLogin status marks untrusted AuthURL disallowed',
        evilLogin.ok && evilLogin.authUrlAllowed === false);
}

// --- Argv builders ---
{
    const st = parseStatusJson(JSON.stringify(SAMPLE_RUNNING));
    check('buildStatusArgv', eqJson(buildStatusArgv(), ['tailscale', 'status', '--json']));
    check('buildUpArgv', eqJson(buildUpArgv(), ['tailscale', 'up']));
    check('buildDownArgv', eqJson(buildDownArgv(), ['tailscale', 'down']));
    check('buildExitNodeArgv clears on empty string',
        eqJson(buildExitNodeArgv('', st), ['tailscale', 'set', '--exit-node=']));
    check('buildExitNodeArgv clears on null',
        eqJson(buildExitNodeArgv(null, st), ['tailscale', 'set', '--exit-node=']));
    check('buildExitNodeArgv accepts exit-node peer IPv4',
        eqJson(buildExitNodeArgv('100.64.0.2', st), ['tailscale', 'set', '--exit-node=100.64.0.2']));
    check('buildExitNodeArgv accepts exit-node peer IPv6',
        eqJson(buildExitNodeArgv('fd7a:115c:a1e0::2', st), ['tailscale', 'set', '--exit-node=fd7a:115c:a1e0::2']));
    check('buildExitNodeArgv rejects non-exit-node peer IP',
        buildExitNodeArgv('100.64.0.3', st) === null);
    check('buildExitNodeArgv rejects unknown IP',
        buildExitNodeArgv('100.64.99.99', st) === null);
    check('buildExitNodeArgv rejects flag injection',
        buildExitNodeArgv('--advertise-routes=0.0.0.0/0', st) === null);
    check('buildExitNodeArgv rejects shell metacharacters',
        buildExitNodeArgv('100.64.0.2; rm -rf /', st) === null);
    check('buildExitNodeArgv rejects CIDR suffix',
        buildExitNodeArgv('100.64.0.2/32', st) === null);
    check('buildExitNodeArgv rejects missing status',
        buildExitNodeArgv('100.64.0.2', null) === null);
}

// --- Exit node label formatting and collision disambiguation ---
{
    const mkPeer = (id, name, ip, online = true, current = false) => ({
        ID: id,
        HostName: name,
        OS: 'linux',
        TailscaleIPs: [ip],
        Online: online,
        ExitNode: current,
        ExitNodeOption: true,
    });

    // Two 30-character names that differ only at the end collide after truncation to 28 chars.
    const truncSt = parseStatusJson(JSON.stringify({
        BackendState: 'Running',
        Self: { HostName: 'laptop', TailscaleIPs: ['100.64.0.1'] },
        Peer: {
            a: mkPeer('p1', 'office-gateway-europe-west-001', '100.64.0.10', true, true),
            b: mkPeer('p2', 'office-gateway-europe-west-002', '100.64.0.11', true, false),
            c: mkPeer('p3', 'backup-gateway-europe-east-001', '100.64.0.12', false, false),
            d: mkPeer('p4', 'backup-gateway-europe-east-002', '100.64.0.13', false, false),
        },
    }));
    const truncOpts = buildExitNodeOptions(truncSt);
    const truncLabels = truncOpts.options.map((o) => o.label);
    const truncPrefix1 = sanitizeText('office-gateway-europe-west-001', MAX_EXIT_LABEL_NAME_LEN);
    const truncPrefix2 = sanitizeText('backup-gateway-europe-east-001', MAX_EXIT_LABEL_NAME_LEN);
    check('Truncated colliding online exit nodes both get their Tailscale IP appended',
        truncLabels.includes(`${truncPrefix1} (100.64.0.10)`)
        && truncLabels.includes(`${truncPrefix1} (100.64.0.11)`));
    check('Truncated colliding offline exit nodes both get their Tailscale IP appended',
        truncLabels.includes(`${truncPrefix2} (100.64.0.12, offline)`)
        && truncLabels.includes(`${truncPrefix2} (100.64.0.13, offline)`));
    check('Selected index still points at active colliding exit node',
        truncOpts.options[truncOpts.selectedIndex].value === '100.64.0.10');
    check('All truncated collision labels are unique',
        new Set(truncLabels).size === truncLabels.length);

    // Peers named "None" or "Current exit node" collide with reserved labels and get their IPs.
    const reservedSt = parseStatusJson(JSON.stringify({
        BackendState: 'Running',
        Self: { HostName: 'laptop', TailscaleIPs: ['100.64.0.1'] },
        ExitNodeStatus: { ID: 'unknown-exit', Online: true, TailscaleIPs: ['100.64.9.9/32'] },
        Peer: {
            a: mkPeer('p1', 'None', '100.64.0.20', true),
            b: mkPeer('p2', 'Current exit node', '100.64.0.21', true),
            c: mkPeer('p3', 'nas', '100.64.0.22', true),
        },
    }));
    const reservedOpts = buildExitNodeOptions(reservedSt);
    const reservedLabels = reservedOpts.options.map((o) => o.label);
    check('Reserved "None" stays bare while peer named "None" gets its IP',
        reservedLabels[0] === 'None' && reservedLabels.includes('None (100.64.0.20)'));
    check('Reserved "Current exit node" stays bare while peer with same name gets its IP',
        reservedLabels[1] === 'Current exit node'
        && reservedLabels.includes('Current exit node (100.64.0.21)'));
    check('Non-colliding peer stays unannotated', reservedLabels.includes('nas'));
    check('Unknown active exit node selects reserved "Current exit node"',
        reservedOpts.selectedIndex === 1 && reservedOpts.options[1].value === null);

    // Even when hasUnknownExitNode is false, a peer named "Current exit node" gets its IP.
    const reservedNoUnknownSt = parseStatusJson(JSON.stringify({
        BackendState: 'Running',
        Self: { HostName: 'laptop', TailscaleIPs: ['100.64.0.1'] },
        Peer: {
            a: mkPeer('p1', 'Current exit node', '100.64.0.25', true),
        },
    }));
    const reservedNoUnknownLabels = buildExitNodeOptions(reservedNoUnknownSt).options.map((o) => o.label);
    check('Peer named "Current exit node" is disambiguated even without unknown active exit node',
        reservedNoUnknownLabels.includes('Current exit node (100.64.0.25)'));

    // Formatted collision ("nas (offline)" online vs "nas" offline) and adversarial IP-in-name collision.
    const craftedSt = parseStatusJson(JSON.stringify({
        BackendState: 'Running',
        Self: { HostName: 'laptop', TailscaleIPs: ['100.64.0.1'] },
        Peer: {
            a: mkPeer('p1', 'nas (offline)', '100.64.0.30', true),
            b: mkPeer('p2', 'nas', '100.64.0.31', false),
            c: mkPeer('p3', 'edge', '100.64.0.40', true),
            d: mkPeer('p4', 'edge', '100.64.0.41', true),
            e: mkPeer('p5', 'edge (100.64.0.40)', '100.64.0.42', true),
        },
    }));
    const craftedLabels = buildExitNodeOptions(craftedSt).options.map((o) => o.label);
    check('Formatted "(offline)" collision and adversarial IP-in-name labels are all unique',
        new Set(craftedLabels).size === craftedLabels.length
        && craftedLabels.includes('nas (offline) (100.64.0.30)')
        && craftedLabels.includes('nas (100.64.0.31, offline)')
        && craftedLabels.includes('edge (100.64.0.40) (100.64.0.42)'));

    // An IP that is a prefix of another (100.64.0.4 in 100.64.0.40), and a name
    // that copies a label the second pass creates.
    const prefixSt = parseStatusJson(JSON.stringify({
        BackendState: 'Running',
        Self: { HostName: 'laptop', TailscaleIPs: ['100.64.0.1'] },
        Peer: {
            a: mkPeer('p1', 'e', '100.64.0.40', true),
            b: mkPeer('p2', 'e', '100.64.0.5', true),
            c: mkPeer('p3', 'e (100.64.0.40)', '100.64.0.4', true),
            // 28 characters, the longest name that is not shortened.
            d: mkPeer('p4', 'e (100.64.0.40) (100.64.0.4)', '100.64.0.6', true),
        },
    }));
    const prefixLabels = buildExitNodeOptions(prefixSt).options.map((o) => o.label);
    check('An IP that prefixes another and a copied second-pass label stay unique',
        new Set(prefixLabels).size === prefixLabels.length
        && prefixLabels.includes('e (100.64.0.40)')
        && prefixLabels.includes('e (100.64.0.40) (100.64.0.4)')
        && prefixLabels.includes('e (100.64.0.40) (100.64.0.4) (100.64.0.6)'));
}

// --- Sign-in method ---
{
    check('A cached sign-in link is opened',
        signInMethod({ backendState: 'NeedsLogin', authUrl: 'https://login.tailscale.com/a/x' }) === 'open');
    check('NeedsLogin without a link asks the LocalAPI on the current profile',
        signInMethod({ backendState: 'NeedsLogin', authUrl: '' }) === 'localapi');
    check('A fresh install (NoState, backend not started) runs tailscale up',
        signInMethod({ backendState: 'NoState', authUrl: '' }) === 'up');
}

// --- Status result classification ---
{
    const stoppedNonZero = parseStatusResult({
        ok: false,
        stdout: JSON.stringify({ BackendState: 'Stopped', Self: { HostName: 'laptop' } }),
        stderr: 'Tailscale is stopped.',
    });
    check('Non-zero exit with valid Stopped JSON still parses as Stopped',
        stoppedNonZero.kind === 'status' && stoppedNonZero.status.backendState === 'Stopped');

    const daemonDown = parseStatusResult({
        ok: false,
        stdout: '',
        stderr: "failed to connect to local tailscaled; it doesn't appear to be running",
    });
    check('Daemon down stderr classifies as daemon-down', daemonDown.kind === 'daemon-down');
    check('isDaemonDownError detects socket connection refused',
        isDaemonDownError('dial unix /var/run/tailscale/tailscaled.sock: connect: connection refused'));

    const permDenied = parseStatusResult({
        ok: false,
        stdout: '',
        stderr: 'Access denied: status access denied. Run sudo tailscale set --operator=$USER',
    });
    check('Permission denied stderr classifies as permission-error', permDenied.kind === 'permission-error');
    check('isPermissionError detects Access denied', isPermissionError('Access denied: up access denied'));

    const parseFail = parseStatusResult({
        ok: true,
        stdout: '{not valid json',
        stderr: '',
    });
    check('Malformed JSON stdout classifies as error',
        parseFail.kind === 'error' && parseFail.message === 'Could not read Tailscale status');
}

// --- Subprocess runner against a fake `tailscale` script first on PATH ---
const tmpDir = GLib.dir_make_tmp('workspace-tailscale-test-XXXXXX');
// Unix socket paths are limited to 108 bytes and TMPDIR can be long, so the
// sockets and the broadwayd runtime dir live in a short directory under /tmp.
const sockDir = (() => {
    const [, out] = GLib.spawn_sync(null, ['mktemp', '-d', '/tmp/ts-test-XXXXXX'],
        null, GLib.SpawnFlags.SEARCH_PATH, null);
    const dir = new TextDecoder().decode(out).trim();
    if (!/^\/tmp\/ts-test-[A-Za-z0-9]{6}$/.test(dir)) throw new Error(`mktemp failed: ${dir}`);
    return dir;
})();
const binDir = `${tmpDir}/bin`;
const logFile = `${tmpDir}/argv.log`;
const modeFile = `${tmpDir}/mode`;
const slowPidFile = `${tmpDir}/slow.pid`;
const overlapFile = `${tmpDir}/overlap.txt`;
const fakeTs = `${binDir}/tailscale`;
GLib.mkdir_with_parents(binDir, 0o755);

const fakeScript = `#!/bin/sh
printf '%s\\n' "$*" >> "${logFile}"
mode="running"
if [ -f "${modeFile}" ]; then
    mode="$(cat "${modeFile}")"
fi
case "$1" in
    status)
        if [ "$mode" = "slow" ]; then
            printf '%s\\n' "$$" > "${slowPidFile}.tmp"
            mv "${slowPidFile}.tmp" "${slowPidFile}"
            exec sleep 30
        fi
        if [ "$mode" = "flood-out" ] || [ "$mode" = "flood-err" ]; then
            printf '%s\\n' "$$" > "${slowPidFile}.tmp"
            mv "${slowPidFile}.tmp" "${slowPidFile}"
            if [ "$mode" = "flood-out" ]; then exec yes; fi
            exec yes 1>&2
        fi
        printf '%s\\n' '${JSON.stringify(SAMPLE_RUNNING).replace(/'/g, "'\\''")}'
        exit 0
        ;;
    up|down|set)
        if [ "$1" = "down" ] && [ -f "${slowPidFile}" ]; then
            spid="$(cat "${slowPidFile}")"
            if kill -0 "$spid" 2>/dev/null; then
                printf 'ALIVE:%s\\n' "$spid" > "${overlapFile}"
            else
                printf 'EXITED:%s\\n' "$spid" > "${overlapFile}"
            fi
        fi
        if [ "$mode" = "denied" ]; then
            printf 'Access denied: %s access denied\\n' "$1" >&2
            exit 1
        fi
        if [ "$mode" = "denied-with-link" ]; then
            printf 'Access denied: see https://tailscale.com/kb/1096/rotational-keys\\n' >&2
            exit 1
        fi
        if [ "$mode" = "up-reauth" ] && [ "$1" = "up" ]; then
            printf 'To authenticate, visit:\\n\\n\\thttps://login.tailscale.com/a/reauth123\\n' >&2
            exec sleep 30
        fi
        if [ "$mode" = "huge-line" ] && [ "$1" = "up" ]; then
            printf 'To authenticate, visit:\\n' >&2
            { head -c 70000 /dev/zero | tr '\\0' 'X'; printf ' https://login.tailscale.com/a/hugeline99\\n'; } >&2
            exec sleep 30
        fi
        if [ "$mode" = "up-longline" ] && [ "$1" = "up" ]; then
            printf '%s\\n' "$$" > "${slowPidFile}.tmp"
            mv "${slowPidFile}.tmp" "${slowPidFile}"
            head -c 300000 /dev/zero | tr '\\0' 'X' >&2
            exec sleep 30
        fi
        if [ "$mode" = "up-flood" ] && [ "$1" = "up" ]; then
            printf '%s\\n' "$$" > "${slowPidFile}.tmp"
            mv "${slowPidFile}.tmp" "${slowPidFile}"
            exec yes 1>&2
        fi
        if [ "$mode" = "huge-err" ] && [ "$1" = "up" ]; then
            { head -c 80000 /dev/zero | tr '\\0' 'E'; printf '\\n'; } >&2
            exit 1
        fi
        exit 0
        ;;
esac
exit 1
`;
GLib.file_set_contents(fakeTs, fakeScript);
Gio.File.new_for_path(fakeTs).set_attribute_uint32(
    'unix::mode', 0o755, Gio.FileQueryInfoFlags.NONE, null);

const oldPath = GLib.getenv('PATH') || '/usr/bin:/bin';
GLib.setenv('PATH', `${binDir}:${oldPath}`, true);

const readText = (path) => {
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        return ok ? new TextDecoder().decode(bytes).trim() : '';
    } catch (e) {
        return '';
    }
};

const readLog = () => readText(logFile).split('\n').filter(Boolean);

const waitMs = (ms) => new Promise((r) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
    r();
    return GLib.SOURCE_REMOVE;
}));

const waitForSlowPid = async () => {
    for (let i = 0; i < 200; i++) {
        const pidStr = readText(slowPidFile);
        if (/^\d+$/.test(pidStr)) return pidStr;
        await waitMs(10);
    }
    return '';
};

const isPidAlive = (pidStr) => {
    if (!/^\d+$/.test(pidStr)) return false;
    return GLib.file_test(`/proc/${pidStr}`, GLib.FileTest.IS_DIR);
};

const fakeSock = `${sockDir}/tailscaled.sock`;
let localApiMode = 'ok';
const localApiRequests = [];
let localApiConns = 0;
const watchConns = [];
const watchEntries = [];

// Resolves 'eof' once the peer has closed its end, or 'open' after ms.
const waitForPeerClose = (reader, ms) => new Promise((resolve) => {
    let settled = false;
    const cancellable = new Gio.Cancellable();
    const timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        settled = true;
        cancellable.cancel();
        resolve('open');
        return GLib.SOURCE_REMOVE;
    });
    const next = () => reader.read_bytes_async(65_536, GLib.PRIORITY_DEFAULT, cancellable, (r, res) => {
        if (settled) return;
        let n = 0;
        try { n = r.read_bytes_finish(res).get_size(); } catch (e) { n = 0; }
        if (n > 0) { next(); return; }
        settled = true;
        GLib.source_remove(timer);
        resolve('eof');
    });
    next();
});

const localApiService = new Gio.SocketService();
localApiService.add_address(
    Gio.UnixSocketAddress.new(fakeSock),
    Gio.SocketType.STREAM,
    Gio.SocketProtocol.DEFAULT,
    null
);

const writeStr = (conn, text) => {
    try {
        conn.get_output_stream().write_all(new TextEncoder().encode(text), null);
    } catch (e) { /* client closed */ }
};

localApiService.connect('incoming', (_svc, conn) => {
    localApiConns++;
    const reader = new Gio.DataInputStream({
        base_stream: conn.get_input_stream(),
        newline_type: Gio.DataStreamNewlineType.ANY,
    });
    const reqLines = [];
    const readReq = () => {
        reader.read_line_async(GLib.PRIORITY_DEFAULT, null, (r, res) => {
            let line = null;
            try { [line] = r.read_line_finish_utf8(res); } catch (e) { return; }
            if (line === null) return;
            if (line !== '') {
                reqLines.push(line);
                readReq();
                return;
            }
            const first = reqLines[0] || '';
            const headers = {};
            for (const h of reqLines.slice(1)) {
                const idx = h.indexOf(':');
                if (idx > 0) headers[h.slice(0, idx).trim().toLowerCase()] = h.slice(idx + 1).trim();
            }
            localApiRequests.push({ first, headers });

            if (first.startsWith('GET /localapi/v0/watch-ipn-bus')) {
                const spid = readText(slowPidFile);
                if (spid) {
                    localApiRequests[localApiRequests.length - 1].slowPidAliveAtStart = isPidAlive(spid);
                }
                watchConns.push(conn);
                watchEntries.push({ conn, reader });
                if (localApiMode === 'long-header') {
                    writeAllAsync(conn.get_output_stream(),
                        `HTTP/1.0 200 OK\r\nX-Junk: ${'J'.repeat(70_000)}\r\n\r\n`, null).catch(() => {});
                } else if (localApiMode === 'chunked') {
                    writeStr(conn, 'HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n');
                } else {
                    writeStr(conn, 'HTTP/1.0 200 OK\r\nContent-Type: application/json\r\n\r\n');
                }
                return;
            }
            if (first.startsWith('POST /localapi/v0/login-interactive')) {
                if (localApiMode === 'denied') {
                    writeStr(conn, 'HTTP/1.0 403 Forbidden\r\nContent-Type: text/plain\r\n\r\nlogin access denied\n');
                    try { conn.close(null); } catch (e) {}
                    return;
                }
                writeStr(conn, 'HTTP/1.0 204 No Content\r\n\r\n');
                try { conn.close(null); } catch (e) {}
                const w = watchConns[watchConns.length - 1];
                if (!w) return;
                if (localApiMode === 'silent') return;
                if (localApiMode === 'long-notify') {
                    // One notify line just over the 64 KiB line cap.
                    writeAllAsync(w.get_output_stream(),
                        `{"Junk":"${'N'.repeat(66_000)}"}\n`, null).catch(() => {});
                } else if (localApiMode === 'flood-notify') {
                    // 120 lines of 10 KB: under the 256 message cap, over the 1 MiB watch cap.
                    const line = `{"Junk":"${'F'.repeat(10_000)}"}\n`;
                    writeAllAsync(w.get_output_stream(), line.repeat(120), null).catch(() => {});
                } else if (localApiMode === 'logged-in') {
                    writeStr(w, '{"LoginFinished":{}}\n');
                } else if (localApiMode === 'chunked') {
                    const payload = '{"BrowseToURL":"https://login.tailscale.com/a/chunked999"}\n';
                    const hex = payload.length.toString(16);
                    writeStr(w, `${hex}\r\n${payload}\r\n0\r\n\r\n`);
                } else {
                    writeStr(w, '{"Version":"1.104.2"}\n');
                    writeStr(w, '{"BrowseToURL":"https://login.tailscale.com/a/fresh999"}\n');
                }
                return;
            }
            writeStr(conn, 'HTTP/1.0 404 Not Found\r\n\r\nnot found\n');
            try { conn.close(null); } catch (e) {}
        });
    };
    readReq();
    return false;
});
localApiService.start();

const runner = createTailscaleRunner({ socketPath: fakeSock });
try {
    // 1. status --json
    const stRes = await runner.runBuffered(buildStatusArgv(), { kind: 'read', timeoutMs: 5000 });
    const parsed = parseStatusResult(stRes);
    check('Fake tailscale status --json succeeds via Gio.Subprocess',
        parsed.kind === 'status' && parsed.status.self.ipv4 === '100.64.0.1');

    // 2. up, down, set --exit-node=<ip>, set --exit-node=
    const upRes = await runner.runBuffered(buildUpArgv(), { kind: 'action', timeoutMs: 5000 });
    const downRes = await runner.runBuffered(buildDownArgv(), { kind: 'action', timeoutMs: 5000 });
    const setRes = await runner.runBuffered(
        buildExitNodeArgv('100.64.0.2', parsed.status), { kind: 'action', timeoutMs: 5000 });
    const clearRes = await runner.runBuffered(
        buildExitNodeArgv('', parsed.status), { kind: 'action', timeoutMs: 5000 });
    check('Fake tailscale up/down/set exit cleanly',
        upRes.ok && downRes.ok && setRes.ok && clearRes.ok);
    check('Fake tailscale received exact argv sequence', eqJson(readLog(), [
        'status --json',
        'up',
        'down',
        'set --exit-node=100.64.0.2',
        'set --exit-node=',
    ]));

    // 3. Permission error on action
    GLib.file_set_contents(modeFile, 'denied');
    const deniedRes = await runner.runBuffered(buildUpArgv(), { kind: 'action', timeoutMs: 5000 });
    check('Permission denied action is detected', !deniedRes.ok && isPermissionError(deniedRes.stderr));

    // 4. Streaming `tailscale up` captures AuthURL only after auth prompt, not docs links on error
    GLib.file_set_contents(modeFile, 'up-reauth');
    const t0 = GLib.get_monotonic_time();
    const reauthRes = await runner.runStreaming(buildUpArgv(), { timeoutMs: 5000, stopAfterAuthPrompt: true });
    const elapsedMs = (GLib.get_monotonic_time() - t0) / 1000;
    check('Streaming tailscale up returns AuthURL after auth prompt without waiting for sleep',
        reauthRes.ok && reauthRes.authUrl === 'https://login.tailscale.com/a/reauth123' && elapsedMs < 3000);

    GLib.file_set_contents(modeFile, 'denied-with-link');
    const deniedUp = await runner.runStreaming(buildUpArgv(), { timeoutMs: 5000, stopAfterAuthPrompt: true });
    check('Access-denied line with docs link reports permission error, not AuthURL',
        !deniedUp.ok && !deniedUp.authUrl && isPermissionError(deniedUp.stderr));

    // 4b. Stream cap holds even on a single line longer than MAX_STREAM_BYTES (65536),
    // while URL detection still inspects the full line.
    GLib.file_set_contents(modeFile, 'huge-err');
    const hugeErr = await runner.runStreaming(buildUpArgv(), { timeoutMs: 5000, stopAfterAuthPrompt: true });
    check('Single 80 KB error line is capped strictly to 65536 bytes',
        !hugeErr.ok && hugeErr.stderr.length === 65536);

    GLib.file_set_contents(modeFile, 'huge-line');
    const hugeUrl = await runner.runStreaming(buildUpArgv(), { timeoutMs: 5000, stopAfterAuthPrompt: true });
    check('Huge line caps stderr at 65536 bytes while still extracting AuthURL at end of full line',
        hugeUrl.ok
        && hugeUrl.authUrl === 'https://login.tailscale.com/a/hugeline99'
        && hugeUrl.stderr.length === 65536);

    // 5. LocalAPI startLoginInteractive: watch-ipn-bus first, then POST /localapi/v0/login-interactive
    localApiRequests.length = 0;
    localApiMode = 'ok';
    const localLogin = await runner.startLoginInteractive({ timeoutMs: 5000 });
    check('LocalAPI startLoginInteractive returns BrowseToURL',
        localLogin.ok && localLogin.authUrl === 'https://login.tailscale.com/a/fresh999');
    check('LocalAPI subscribes to watch-ipn-bus?mask=0 before POST login-interactive',
        localApiRequests.length === 2
        && localApiRequests[0].first === 'GET /localapi/v0/watch-ipn-bus?mask=0 HTTP/1.0'
        && localApiRequests[0].headers.host === 'local-tailscaled.sock'
        && !localApiRequests[0].headers.origin
        && !localApiRequests[0].headers.referer
        && localApiRequests[1].first === 'POST /localapi/v0/login-interactive HTTP/1.0'
        && localApiRequests[1].headers.host === 'local-tailscaled.sock');

    // 5b. LocalAPI 403 maps to permission error
    localApiMode = 'denied';
    const localDenied = await runner.startLoginInteractive({ timeoutMs: 5000 });
    check('LocalAPI 403 login access denied reports permission error',
        !localDenied.ok && !localDenied.authUrl && isPermissionError(localDenied.stderr));

    // 5c. LocalAPI chunked HTTP/1.1 response and LoginFinished
    localApiMode = 'chunked';
    const localChunked = await runner.startLoginInteractive({ timeoutMs: 5000 });
    check('LocalAPI handles chunked HTTP/1.1 watch-ipn-bus framing',
        localChunked.ok && localChunked.authUrl === 'https://login.tailscale.com/a/chunked999');

    localApiMode = 'logged-in';
    const localFinished = await runner.startLoginInteractive({ timeoutMs: 5000 });
    check('LocalAPI handles LoginFinished notification',
        localFinished.ok && localFinished.loggedIn === true && localFinished.authUrl === null);

    // 5d. LocalAPI cancellation while waiting on silent stream
    localApiMode = 'silent';
    const silentP = runner.startLoginInteractive({ timeoutMs: 5000 });
    await new Promise((r) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 80, () => { r(); return GLib.SOURCE_REMOVE; }));
    runner.cancelActive();
    const silentRes = await silentP;
    check('cancelActive cancels in-flight LocalAPI login stream cleanly',
        silentRes.cancelled === true && !runner.isBusy());

    // 5e. LocalAPI login preempts an already-started slow status read poll and waits for it to exit
    try { GLib.unlink(slowPidFile); } catch (e) {}
    GLib.file_set_contents(modeFile, 'slow');
    localApiRequests.length = 0;
    localApiMode = 'ok';
    const slowReadForLoginP = runner.runBuffered(buildStatusArgv(), { kind: 'read', timeoutMs: 5000 });
    const loginSlowPid = await waitForSlowPid();
    check('Slow status read started before LocalAPI login preemption',
        /^\d+$/.test(loginSlowPid) && isPidAlive(loginSlowPid));
    const preemptLogin = await runner.startLoginInteractive({ timeoutMs: 5000 });
    const slowReadForLogin = await slowReadForLoginP;
    check('LocalAPI startLoginInteractive killed slow read and waited for exit before starting',
        slowReadForLogin.cancelled === true
        && preemptLogin.ok === true
        && localApiRequests[0]?.slowPidAliveAtStart === false
        && !isPidAlive(loginSlowPid));

    // 5f. Verify `tailscale login` was never invoked
    check('tailscale login CLI subcommand was never invoked',
        !readLog().some((line) => line.startsWith('login')));

    // 6. Single subprocess enforcement: wait for slow status to start, verify concurrent read skips,
    // then preempt with `down` and verify the slow process has exited BEFORE `down` starts.
    try { GLib.unlink(slowPidFile); } catch (e) {}
    try { GLib.unlink(overlapFile); } catch (e) {}
    GLib.file_set_contents(modeFile, 'slow');
    const slowReadP = runner.runBuffered(buildStatusArgv(), { kind: 'read', timeoutMs: 5000 });
    const slowPid = await waitForSlowPid();
    check('Slow status process started before preemption test',
        /^\d+$/.test(slowPid) && isPidAlive(slowPid));

    const skippedRead = await runner.runBuffered(buildStatusArgv(), { kind: 'read', timeoutMs: 5000 });
    check('Concurrent read is skipped while a read is active', skippedRead.skipped === true);

    GLib.file_set_contents(modeFile, 'running');
    const preemptingAction = await runner.runBuffered(buildDownArgv(), { kind: 'action', timeoutMs: 5000 });
    const slowRead = await slowReadP;
    check('Action killed slow read and waited for exit before spawning down',
        slowRead.cancelled === true
        && preemptingAction.ok === true
        && readText(overlapFile) === `EXITED:${slowPid}`
        && !isPidAlive(slowPid));

    try { GLib.unlink(slowPidFile); } catch (e) {}
    GLib.file_set_contents(modeFile, 'slow');
    const toCancelP = runner.runBuffered(buildStatusArgv(), { kind: 'read', timeoutMs: 5000 });
    const cancelPid = await waitForSlowPid();
    check('Slow status process started before cancelActive',
        /^\d+$/.test(cancelPid) && isPidAlive(cancelPid));
    await runner.cancelActive();
    const cancelled = await toCancelP;
    check('cancelActive kills in-flight subprocess and waits until exit',
        cancelled.cancelled === true && !runner.isBusy() && !isPidAlive(cancelPid));

    // 6b. Two reads started in the same main loop iteration, as the page and
    // the window both emitting map do on page open: only one subprocess runs.
    // (buildTailscale itself needs a display, so the runner is checked directly.)
    GLib.file_set_contents(modeFile, 'running');
    const logBefore = readLog().length;
    const firstReadP = runner.runBuffered(buildStatusArgv(), { kind: 'read', timeoutMs: 5000 });
    const busyAfterFirst = runner.isBusy();
    const secondRead = await runner.runBuffered(buildStatusArgv(), { kind: 'read', timeoutMs: 5000 });
    const firstRead = await firstReadP;
    check('A second same-tick status read is skipped and only one status process runs',
        busyAfterFirst === true
        && secondRead.skipped === true
        && parseStatusResult(firstRead).kind === 'status'
        && eqJson(readLog().slice(logBefore), ['status --json']));

    // 6c. cancelActive() in the same tick as a start, as unmap or teardown can
    // do in one main loop dispatch: nothing spawns and the slot is free again.
    // A killed shell may never reach its log line, so count spawnv calls.
    const origSpawnv = Gio.SubprocessLauncher.prototype.spawnv;
    let spawns = 0;
    Gio.SubprocessLauncher.prototype.spawnv = function (argv) {
        spawns++;
        return origSpawnv.call(this, argv);
    };
    try {
        spawns = 0;
        const connsBefore = localApiConns;
        const readP = runner.runBuffered(buildStatusArgv(), { kind: 'read', timeoutMs: 2000 });
        await runner.cancelActive();
        const read = await readP;
        const busyAfterRead = runner.isBusy();
        const upP = runner.runStreaming(buildUpArgv(), { timeoutMs: 2000, stopAfterAuthPrompt: true });
        await runner.cancelActive();
        const up = await upP;
        const busyAfterUp = runner.isBusy();
        const loginP = runner.startLoginInteractive({ timeoutMs: 2000 });
        await runner.cancelActive();
        const login = await loginP;
        const busyAfterLogin = runner.isBusy();
        await waitMs(150);
        check('cancelActive in the same tick as a start spawns nothing and frees the slot',
            read.cancelled === true && up.cancelled === true && login.cancelled === true
            && !busyAfterRead && !busyAfterUp && !busyAfterLogin
            && spawns === 0 && localApiConns === connsBefore);

        // 6d. The same after a wait for an exiting job. cancelActive() stops a
        // slow read and returns its exit promise. A down call then waits on that
        // promise in acquireSlot(). The handler added after it runs once
        // acquireSlot() has returned and before the down call claims the slot,
        // because promise reactions run in the order they were added.
        try { GLib.unlink(slowPidFile); } catch (e) {}
        try { GLib.unlink(overlapFile); } catch (e) {}
        GLib.file_set_contents(modeFile, 'slow');
        const slowP = runner.runBuffered(buildStatusArgv(), { kind: 'read', timeoutMs: 5000 });
        const pid = await waitForSlowPid();
        GLib.file_set_contents(modeFile, 'running');
        spawns = 0;
        const slowExited = runner.cancelActive();
        const downP = runner.runBuffered(buildDownArgv(), { kind: 'action', timeoutMs: 5000 });
        let busyAfterGapCancel = null;
        const gapCancel = slowExited.then(() => {
            const p = runner.cancelActive();
            busyAfterGapCancel = runner.isBusy();
            return p;
        });
        const slow = await slowP;
        await gapCancel;
        const down = await downP;
        await waitMs(150);
        check('cancelActive after a wait for exit, before the claim, spawns nothing',
            /^\d+$/.test(pid) && slow.cancelled === true && down.cancelled === true
            && busyAfterGapCancel === false && !runner.isBusy() && !isPidAlive(pid)
            && spawns === 0 && readText(overlapFile) === '');
    } finally {
        Gio.SubprocessLauncher.prototype.spawnv = origSpawnv;
    }

    // 8. The write loop delivers every byte through a socket whose buffer is
    // full, where write_all_async with a JS array sent freed memory.
    {
        const writeSock = `${sockDir}/write.sock`;
        const writeSvc = new Gio.SocketService();
        writeSvc.add_address(Gio.UnixSocketAddress.new(writeSock),
            Gio.SocketType.STREAM, Gio.SocketProtocol.DEFAULT, null);
        let serverSide = null;
        writeSvc.connect('incoming', (_s, c) => { serverSide = c; return false; });
        writeSvc.start();
        const clientConn = await new Promise((resolve, reject) => {
            new Gio.SocketClient().connect_async(Gio.UnixSocketAddress.new(writeSock), null, (c, res) => {
                try { resolve(c.connect_finish(res)); } catch (e) { reject(e); }
            });
        });
        const N = 1 << 20;
        const payload = new Uint8Array(N);
        for (let i = 0; i < N; i++) payload[i] = (i * 7 + (i >> 8)) & 0xff;
        let writeErr = null;
        const writeP = writeAllAsync(clientConn.get_output_stream(), payload, null)
            .catch((e) => {
                // Close so the reading side below sees the end instead of waiting forever.
                writeErr = e;
                try { clientConn.close(null); } catch (ce) { /* closed */ }
            });
        // Let the socket buffer fill before the other side starts reading.
        await waitMs(200);
        for (let i = 0; i < 20 && !serverSide; i++) await waitMs(10);
        const got = new Uint8Array(N + 1);
        let off = 0;
        const inp = serverSide.get_input_stream();
        while (off < N) {
            const chunk = await new Promise((resolve) => {
                inp.read_bytes_async(65_536, GLib.PRIORITY_DEFAULT, null, (s, res) => {
                    try { resolve(s.read_bytes_finish(res).toArray()); } catch (e) { resolve(new Uint8Array(0)); }
                });
            });
            if (!chunk.length) break;
            got.set(chunk.subarray(0, N + 1 - off), off);
            off += chunk.length;
        }
        await writeP;
        let wrong = 0;
        for (let i = 0; i < N; i++) if (got[i] !== payload[i]) wrong++;
        check('writeAllAsync delivers 1 MiB exactly through a full socket buffer',
            writeErr === null && off === N && wrong === 0);
        try { clientConn.close(null); } catch (e) { /* closed */ }
        try { serverSide.close(null); } catch (e) { /* closed */ }
        writeSvc.stop();
        writeSvc.close();
        try { GLib.unlink(writeSock); } catch (e) { /* gone */ }
    }

    // 9. Read caps. Each stops at its limit and kills the child or closes the socket.
    const floodCase = async (mode, run) => {
        try { GLib.unlink(slowPidFile); } catch (e) {}
        GLib.file_set_contents(modeFile, mode);
        const t = GLib.get_monotonic_time();
        const res = await run();
        const ms = (GLib.get_monotonic_time() - t) / 1000;
        const pid = readText(slowPidFile);
        return { res, ms, pid, dead: /^\d+$/.test(pid) && !isPidAlive(pid) };
    };

    const outFlood = await floodCase('flood-out',
        () => runner.runBuffered(buildStatusArgv(), { kind: 'read', timeoutMs: 10_000 }));
    check('status stdout over 8 MiB stops at the cap and kills the process',
        outFlood.res.ok === false && outFlood.res.limitExceeded === true
        && outFlood.res.stderr === OUTPUT_LIMIT_MSG
        && parseStatusResult(outFlood.res).kind === 'error'
        && parseStatusResult(outFlood.res).message === OUTPUT_LIMIT_MSG
        && outFlood.dead && outFlood.ms < 5000 && !runner.isBusy());

    const errFlood = await floodCase('flood-err',
        () => runner.runBuffered(buildStatusArgv(), { kind: 'read', timeoutMs: 10_000 }));
    check(`status stderr over ${MAX_CLI_STDERR_BYTES} bytes stops at the cap and kills the process`,
        errFlood.res.limitExceeded === true
        && parseStatusResult(errFlood.res).message === OUTPUT_LIMIT_MSG
        && errFlood.dead && errFlood.ms < 5000);

    const longLine = await floodCase('up-longline',
        () => runner.runStreaming(buildUpArgv(), { timeoutMs: 10_000, stopAfterAuthPrompt: true }));
    check('tailscale up line over 128 KiB stops at the cap and kills the process',
        longLine.res.ok === false && longLine.res.limitExceeded === true
        && longLine.res.stderr === OUTPUT_LIMIT_MSG && longLine.dead && longLine.ms < 5000);

    const upFlood = await floodCase('up-flood',
        () => runner.runStreaming(buildUpArgv(), { timeoutMs: 10_000, stopAfterAuthPrompt: true }));
    check('tailscale up output over 1 MiB stops at the cap and kills the process',
        upFlood.res.limitExceeded === true && upFlood.dead && upFlood.ms < 5000 && !runner.isBusy());
    GLib.file_set_contents(modeFile, 'running');

    const localApiCap = async (mode) => {
        localApiMode = mode;
        watchEntries.length = 0;
        const res = await runner.startLoginInteractive({ timeoutMs: 10_000 });
        const entry = watchEntries[watchEntries.length - 1];
        const peer = entry ? await waitForPeerClose(entry.reader, 2000) : 'none';
        return { res, peer };
    };

    const longHeader = await localApiCap('long-header');
    check('LocalAPI header line over 64 KiB stops and closes the watch socket',
        longHeader.res.ok === false && longHeader.res.limitExceeded === true
        && longHeader.res.stderr === OUTPUT_LIMIT_MSG && longHeader.peer === 'eof');

    const longNotify = await localApiCap('long-notify');
    check('LocalAPI notify line over 64 KiB stops and closes the watch socket',
        longNotify.res.limitExceeded === true && !longNotify.res.authUrl && longNotify.peer === 'eof');

    const floodNotify = await localApiCap('flood-notify');
    check('LocalAPI watch over 1 MiB stops and closes the watch socket',
        floodNotify.res.limitExceeded === true && floodNotify.peer === 'eof' && !runner.isBusy());

    // A cancelled login closes its socket once the pending read has ended.
    localApiMode = 'silent';
    watchEntries.length = 0;
    const silentCloseP = runner.startLoginInteractive({ timeoutMs: 10_000 });
    await waitMs(80);
    await runner.cancelActive();
    await silentCloseP;
    const silentEntry = watchEntries[watchEntries.length - 1];
    check('Cancelling a login with a read pending closes the watch socket',
        silentEntry && await waitForPeerClose(silentEntry.reader, 2000) === 'eof');
    localApiMode = 'ok';

    // 10. Opening the page starts one status read. The page and its window
    // both emit map in the same main loop iteration. GTK needs a display, so
    // this runs the file again as a child on a private gtk4-broadwayd.
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        print('skip - page open starts one status read (needs gtk4-broadwayd)');
    } else {
        GLib.file_set_contents(modeFile, 'running');
        const runtime = `${sockDir}/bw`;
        GLib.mkdir_with_parents(runtime, 0o700);
        const bl = new Gio.SubprocessLauncher({
            flags: Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE,
        });
        bl.setenv('XDG_RUNTIME_DIR', runtime, true);
        let server = null;
        let display = null;
        try {
            for (let i = 0; i < 5 && !server; i++) {
                display = `:${40 + Math.floor(Math.random() * 400)}`;
                // --unixsocket replaces the HTTP listener, which otherwise binds a TCP port.
                const s = bl.spawnv([broadwayd, '--unixsocket', `${runtime}/http-${i}.sock`, display]);
                await waitMs(300);
                if (s.get_identifier() !== null) server = s;
                else s.wait(null);
            }
            if (!server) {
                print('skip - page open starts one status read (gtk4-broadwayd did not start)');
            } else {
                // The child counts status calls in the log, so start it empty.
                GLib.file_set_contents(logFile, '');
                let env = GLib.get_environ();
                for (const [k, v] of [
                    [PAGE_CHILD, '1'], ['WORKSPACE_TS_LOG', logFile],
                    ['XDG_RUNTIME_DIR', runtime], ['GIO_USE_VFS', 'local'],
                    ['GTK_A11Y', 'none'], ['GDK_DEBUG', 'no-portals'],
                    ['GDK_BACKEND', 'broadway'], ['BROADWAY_DISPLAY', display],
                ]) env = GLib.environ_setenv(env, k, v, true);
                for (const k of ['WAYLAND_DISPLAY', 'DISPLAY']) env = GLib.environ_unsetenv(env, k);
                const self = GLib.filename_from_uri(import.meta.url)[0];
                const [, out, err] = GLib.spawn_sync(null,
                    [GLib.find_program_in_path('gjs') ?? 'gjs', '-m', self],
                    env, GLib.SpawnFlags.DEFAULT, null);
                const outText = new TextDecoder().decode(out);
                const m = outText.match(/STATUS_CALLS=(\d+)/);
                if (!m) printerr(new TextDecoder().decode(err));
                check('Opening the page starts exactly one status read',
                    m !== null && m[1] === '1' && /RENDERED=1/.test(outText));
            }
        } finally {
            // Only the broadwayd this test started, by its own handle.
            if (server) {
                server.force_exit();
                server.wait(null);
            }
            Gio.Subprocess.new(['rm', '-rf', '--', runtime], Gio.SubprocessFlags.NONE).wait(null);
        }
    }

    // 7. When tailscale is absent from PATH, buildTailscale returns null and adds nothing.
    const emptyBin = `${tmpDir}/empty-bin`;
    GLib.mkdir_with_parents(emptyBin, 0o755);
    GLib.setenv('PATH', emptyBin, true);
    check('buildTailscale returns null when tailscale is not on PATH',
        buildTailscale({ getWindow: () => null, onTeardown: () => {} }, null) === null);
    GLib.rmdir(emptyBin);
} finally {
    localApiService.stop();
    localApiService.close();
    for (const c of watchConns) {
        try { c.close(null); } catch (e) { /* closed */ }
    }
    GLib.setenv('PATH', oldPath, true);
    for (const f of [fakeTs, logFile, modeFile, slowPidFile, `${slowPidFile}.tmp`, overlapFile, fakeSock]) {
        try { GLib.unlink(f); } catch (e) { /* already gone */ }
    }
    try { GLib.rmdir(binDir); } catch (e) { /* already gone */ }
    try { GLib.rmdir(tmpDir); } catch (e) { /* already gone */ }
    Gio.Subprocess.new(['rm', '-rf', '--', sockDir], Gio.SubprocessFlags.NONE).wait(null);
}

if (failures) {
    print(`${failures} failure(s)`);
    System.exit(1);
}
print('network-tailscale: all checks passed');

// Builds the Tailscale section in a plain Gtk.Window (no Gtk.Application),
// shows it, and reports how many `tailscale status` calls the fake CLI logged
// before the 5 s poll could add one.
async function runPageChild() {
    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();
    const logPath = GLib.getenv('WORKSPACE_TS_LOG');
    const sleep = (ms) => new Promise((r) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        r();
        return GLib.SOURCE_REMOVE;
    }));
    const win = new Gtk.Window({ default_width: 640, default_height: 480 });
    const stack = new Gtk.Stack();
    const page = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    stack.add_named(page, 'network');
    win.set_child(stack);
    const teardowns = [];
    const ctx = { getWindow: () => win, onTeardown: (fn) => teardowns.push(fn) };
    // A socket path that does not exist, so nothing can reach a real tailscaled.
    const holder = buildTailscale(ctx, page, { socketPath: `${GLib.path_get_dirname(logPath)}/no.sock` });
    page.append(holder);
    win.present();
    let rendered = 0;
    for (let i = 0; i < 100 && !rendered; i++) {
        await sleep(20);
        // The Running view shows the tailnet name once the status read lands.
        const walk = (w) => {
            for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
                if (c instanceof Gtk.Label && c.get_label()?.includes('example-tailnet.ts.net')) return true;
                if (walk(c)) return true;
            }
            return false;
        };
        if (walk(holder)) rendered = 1;
    }
    await sleep(300);
    let calls = 0;
    try {
        const [, bytes] = GLib.file_get_contents(logPath);
        calls = new TextDecoder().decode(bytes).split('\n').filter((l) => l === 'status --json').length;
    } catch (e) { /* no log means no calls */ }
    print(`RENDERED=${rendered}`);
    print(`STATUS_CALLS=${calls}`);
    for (const fn of teardowns) fn();
    win.destroy();
}
