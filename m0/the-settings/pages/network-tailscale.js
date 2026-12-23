// Tailscale integration for the Network page.
// Uses the tailscale CLI via Gio.Subprocess with argv arrays for status, up,
// down, and exit node changes, and Tailscale's LocalAPI Unix socket
// (/localapi/v0/login-interactive + /localapi/v0/watch-ipn-bus) for
// interactive sign-in on the current profile, because `tailscale login`
// switches away to a new empty profile. A fresh install, which has no profile
// yet, signs in with `tailscale up`.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';

import {
    group, row, dim, addRow, clearCard, copyText, isPlainObject,
    READ_TIMEOUT_MS, MUTATE_TIMEOUT_MS,
} from '../lib/widgets.js';

export const MAX_NAME_LEN = 64;
export const MAX_EXIT_LABEL_NAME_LEN = 28;
export const MAX_OS_LEN = 32;
export const MAX_URL_LEN = 2048;
const MAX_ERROR_LEN = 200;
export const MAX_VISIBLE_PEERS = 50;
const POLL_INTERVAL_S = 5;
const OPERATOR_HINT_CMD = 'sudo tailscale set --operator=$USER';
const DEFAULT_LOCALAPI_SOCKETS = [
    '/run/tailscale/tailscaled.sock',
    '/var/run/tailscale/tailscaled.sock',
];

// Read limits. Every read stops at its cap, and the runner then kills the
// child or closes the socket. `tailscale status --json` lists every peer, so
// its stdout cap leaves room for a tailnet with several thousand devices.
const MAX_STATUS_STDOUT_BYTES = 8 * 1024 * 1024;
export const MAX_CLI_STDERR_BYTES = 65_536;
// `tailscale up` lines are short, but a long line must still reach URL
// detection after MAX_STREAM_BYTES cuts what the runner keeps of it.
const MAX_CLI_LINE_BYTES = 131_072;
const MAX_CLI_STREAM_BYTES = 1_048_576;
const MAX_LOCALAPI_LINE_BYTES = 65_536;
const MAX_LOCALAPI_REPLY_BYTES = 262_144;
const MAX_IPN_WATCH_BYTES = 1_048_576;
export const OUTPUT_LIMIT_MSG = 'Tailscale sent more data than expected.';

const MAX_STREAM_BYTES = 65_536;
const MAX_HTTP_HEADER_LINES = 64;
const MAX_HTTP_ERR_BYTES = 8_192;
const MAX_IPN_NOTIFIES = 256;
const LINE_CHUNK_BYTES = 8_192;
const BULK_CHUNK_BYTES = 65_536;
const COPY_FEEDBACK_MS = 1_500;
const STATUS_ERROR_MSG = 'Could not read Tailscale status';

const KNOWN_STATES = new Set([
    'NoState',
    'NeedsLogin',
    'NeedsMachineAuth',
    'Stopped',
    'Starting',
    'Running',
    'InUseOtherUser',
]);

const OS_LABELS = new Map([
    ['linux', 'Linux'],
    ['macos', 'macOS'],
    ['ios', 'iOS'],
    ['android', 'Android'],
    ['windows', 'Windows'],
    ['freebsd', 'FreeBSD'],
    ['openbsd', 'OpenBSD'],
    ['netbsd', 'NetBSD'],
    ['illumos', 'illumos'],
    ['solaris', 'Solaris'],
    ['tvos', 'tvOS'],
]);

// Strip ANSI escapes, control chars, and bidi overrides, then cap length by code point.
export function sanitizeText(value, maxLen = MAX_NAME_LEN) {
    if (typeof value !== 'string') return '';
    let s = value
        // CSI and OSC terminal escape sequences.
        .replace(/\u001B\[[0-9;?]*[ -/]*[@-~]/g, '')
        .replace(/\u001B\][^\u0007\u001B]*(?:\u0007|\u001B\\)/g, '')
        // Replace whitespace control chars with a plain space.
        .replace(/[\r\n\t]+/g, ' ')
        // Drop remaining C0/C1 control chars and Unicode bidi control characters.
        .replace(/[\u0000-\u001F\u007F-\u009F\u061C\u200E\u200F\u202A-\u202E\u2066-\u2069]/g, '')
        .replace(/\s+/g, ' ')
        .trim();
    if (maxLen <= 0) return '';
    const chars = Array.from(s);
    if (chars.length <= maxLen) return s;
    if (maxLen === 1) return chars[0];
    return `${chars.slice(0, maxLen - 1).join('')}…`;
}

// Validate a plain IPv4 or IPv6 literal with no CIDR prefix, zone ID, or flags.
export function ipFamily(value) {
    if (typeof value !== 'string' || value.length === 0 || value.length > 45) return null;
    if (!/^[0-9a-fA-F.:]+$/.test(value)) return null;
    const addr = Gio.InetAddress.new_from_string(value);
    if (!addr) return null;
    const fam = addr.get_family();
    if (fam === Gio.SocketFamily.IPV4) return 'ipv4';
    if (fam === Gio.SocketFamily.IPV6) return 'ipv6';
    return null;
}

export function isValidIp(value) {
    return ipFamily(value) !== null;
}

function stripCidr(value) {
    if (typeof value !== 'string') return null;
    const ip = value.replace(/\/\d{1,3}$/, '');
    return isValidIp(ip) ? ip : null;
}

// Parse an https origin strictly: no userinfo, no control chars, no backslashes.
export function parseHttpsOrigin(rawUrl) {
    if (typeof rawUrl !== 'string' || rawUrl.length === 0 || rawUrl.length > MAX_URL_LEN) return null;
    if (/[\u0000-\u0020\u007F\\]/.test(rawUrl)) return null;
    if (!/^https:\/\//i.test(rawUrl)) return null;
    let uri;
    try {
        uri = GLib.Uri.parse(rawUrl, GLib.UriFlags.NONE);
    } catch (e) {
        return null;
    }
    if (!uri) return null;
    if ((uri.get_scheme() || '').toLowerCase() !== 'https') return null;
    // An empty userinfo ("https://@host/") is "" here, not null, and is rejected too.
    if (uri.get_userinfo() !== null) return null;
    const rawHost = uri.get_host();
    if (!rawHost || typeof rawHost !== 'string') return null;
    const host = rawHost.toLowerCase();
    if (!host || host.endsWith('.')) return null;
    const rawPort = uri.get_port();
    const port = rawPort === -1 ? 443 : rawPort;
    if (!Number.isInteger(port) || port < 1 || port > 65535) return null;
    return { host, port };
}

// Allow AuthURL only if it is an https URL on login.tailscale.com, or on the
// host of controlServerUrl when a caller passes one (see extractControlServerUrl).
export function isAllowedAuthUrl(url, controlServerUrl = null) {
    const parsed = parseHttpsOrigin(url);
    if (!parsed) return false;
    if (parsed.host === 'login.tailscale.com' && parsed.port === 443) return true;
    if (controlServerUrl) {
        const ctrl = parseHttpsOrigin(controlServerUrl);
        if (ctrl && parsed.host === ctrl.host && parsed.port === ctrl.port) return true;
    }
    return false;
}

export function isPermissionError(stderr, stdout = '') {
    const text = `${stderr || ''}\n${stdout || ''}`;
    return /access\s+denied|permission\s+denied|must be root|tailscale set --operator|operation not permitted|eacces/i.test(text);
}

export function isDaemonDownError(stderr, stdout = '') {
    const text = `${stderr || ''}\n${stdout || ''}`;
    return /failed to connect to local tailscaled|doesn't appear to be running|tailscaled[^.\n]{0,200}not running|tailscaled\.sock[^\n]{0,200}(?:no such file|connection refused)|cannot connect to local tailscaled/i.test(text);
}

function extractFirstHttpsUrl(text) {
    if (typeof text !== 'string') return null;
    const m = text.match(/https:\/\/[^\s"'<>()]+/);
    return m ? m[0] : null;
}

function formatOs(rawOs) {
    const clean = sanitizeText(rawOs, MAX_OS_LEN);
    if (!clean) return '';
    return OS_LABELS.get(clean.toLowerCase()) || clean;
}

function extractValidIps(list) {
    if (!Array.isArray(list)) return [];
    const seen = new Set();
    const out = [];
    for (const item of list) {
        if (isValidIp(item) && !seen.has(item)) {
            seen.add(item);
            out.push(item);
        }
    }
    return out;
}

function pickPrimaryIp(ips) {
    if (!ips.length) return '';
    return ips.find((ip) => ipFamily(ip) === 'ipv4') || ips[0];
}

function cleanDnsName(value) {
    if (typeof value !== 'string') return '';
    return sanitizeText(value.replace(/\.+$/, ''), MAX_NAME_LEN);
}

// Tailscale's status JSON has no control server URL today, so this returns
// null for current releases and only login.tailscale.com links open. A
// custom control server (Headscale, for example) therefore gets no link
// opened. The fields below are read in case a later release adds one.
function extractControlServerUrl(raw) {
    const candidates = [
        raw.ControlURL,
        isPlainObject(raw.CurrentTailnet) ? raw.CurrentTailnet.ControlURL : null,
        raw.LoginServer,
    ];
    for (const c of candidates) {
        if (typeof c === 'string') {
            const trimmed = c.trim();
            if (parseHttpsOrigin(trimmed)) return trimmed;
        }
    }
    return null;
}

function comparePeers(a, b) {
    if (a.online !== b.online) return a.online ? -1 : 1;
    const al = a.name.toLowerCase();
    const bl = b.name.toLowerCase();
    if (al < bl) return -1;
    if (al > bl) return 1;
    if (a.name < b.name) return -1;
    if (a.name > b.name) return 1;
    if (a.primaryIp < b.primaryIp) return -1;
    if (a.primaryIp > b.primaryIp) return 1;
    return 0;
}

// Parse `tailscale status --json` output. Never throws on malformed or missing fields.
export function parseStatusJson(text) {
    if (typeof text !== 'string' || !text.trim()) {
        return { ok: false, error: STATUS_ERROR_MSG };
    }
    let raw;
    try {
        raw = JSON.parse(text);
    } catch (e) {
        return { ok: false, error: STATUS_ERROR_MSG };
    }
    if (!isPlainObject(raw)) {
        return { ok: false, error: STATUS_ERROR_MSG };
    }
    if (typeof raw.BackendState !== 'string' || !KNOWN_STATES.has(raw.BackendState)) {
        return { ok: false, error: STATUS_ERROR_MSG };
    }
    const backendState = raw.BackendState;

    if (backendState === 'Running' && !isPlainObject(raw.Self)) {
        return { ok: false, error: STATUS_ERROR_MSG };
    }
    if (raw.Self !== undefined && raw.Self !== null && !isPlainObject(raw.Self)) {
        return { ok: false, error: STATUS_ERROR_MSG };
    }
    if (raw.Peer !== undefined && raw.Peer !== null && !isPlainObject(raw.Peer)) {
        return { ok: false, error: STATUS_ERROR_MSG };
    }
    if (raw.TailscaleIPs !== undefined && raw.TailscaleIPs !== null && !Array.isArray(raw.TailscaleIPs)) {
        return { ok: false, error: STATUS_ERROR_MSG };
    }
    if (isPlainObject(raw.Self)
        && raw.Self.TailscaleIPs !== undefined
        && raw.Self.TailscaleIPs !== null
        && !Array.isArray(raw.Self.TailscaleIPs)) {
        return { ok: false, error: STATUS_ERROR_MSG };
    }

    const controlServerUrl = extractControlServerUrl(raw);
    const rawAuthUrl = typeof raw.AuthURL === 'string' ? raw.AuthURL.trim() : '';
    const authUrl = rawAuthUrl.length > MAX_URL_LEN ? rawAuthUrl.slice(0, MAX_URL_LEN + 1) : rawAuthUrl;
    const authUrlAllowed = authUrl ? isAllowedAuthUrl(authUrl, controlServerUrl) : false;

    const tailnetName = isPlainObject(raw.CurrentTailnet)
        ? sanitizeText(raw.CurrentTailnet.Name, MAX_NAME_LEN)
        : '';

    let self = { name: 'This device', hostName: '', dnsName: '', ipv4: null, ipv6: null, ips: [] };
    if (isPlainObject(raw.Self)) {
        const hostName = sanitizeText(raw.Self.HostName, MAX_NAME_LEN);
        const dnsName = cleanDnsName(raw.Self.DNSName);
        const fromSelf = extractValidIps(raw.Self.TailscaleIPs);
        const selfIps = fromSelf.length ? fromSelf : extractValidIps(raw.TailscaleIPs);
        self = {
            name: dnsName || hostName || 'This device',
            hostName,
            dnsName,
            ipv4: selfIps.find((ip) => ipFamily(ip) === 'ipv4') || null,
            ipv6: selfIps.find((ip) => ipFamily(ip) === 'ipv6') || null,
            ips: selfIps,
        };
    } else if (Array.isArray(raw.TailscaleIPs)) {
        const topIps = extractValidIps(raw.TailscaleIPs);
        self.ips = topIps;
        self.ipv4 = topIps.find((ip) => ipFamily(ip) === 'ipv4') || null;
        self.ipv6 = topIps.find((ip) => ipFamily(ip) === 'ipv6') || null;
    }

    let exitNodeStatus = null;
    if (isPlainObject(raw.ExitNodeStatus)) {
        const statusIps = Array.isArray(raw.ExitNodeStatus.TailscaleIPs)
            ? raw.ExitNodeStatus.TailscaleIPs.map(stripCidr).filter(Boolean)
            : [];
        exitNodeStatus = {
            id: typeof raw.ExitNodeStatus.ID === 'string' ? raw.ExitNodeStatus.ID : '',
            online: raw.ExitNodeStatus.Online === true,
            ips: statusIps,
        };
    }

    const peers = [];
    if (isPlainObject(raw.Peer)) {
        for (const [key, entry] of Object.entries(raw.Peer)) {
            if (!isPlainObject(entry)) continue;
            const id = typeof entry.ID === 'string' && entry.ID ? entry.ID : key;
            const hostName = sanitizeText(entry.HostName, MAX_NAME_LEN);
            const dnsName = cleanDnsName(entry.DNSName);
            const shortDns = dnsName ? dnsName.split('.')[0] : '';
            const name = hostName || shortDns || 'Unnamed device';
            const ips = extractValidIps(entry.TailscaleIPs);
            const primaryIp = pickPrimaryIp(ips);
            peers.push({
                id,
                name,
                hostName,
                dnsName,
                ips,
                primaryIp,
                online: entry.Online === true,
                os: formatOs(entry.OS),
                exitNodeOption: entry.ExitNodeOption === true,
                isCurrentExitNode: entry.ExitNode === true,
            });
        }
    }

    peers.sort(comparePeers);

    let currentExitNode = peers.find((p) => p.isCurrentExitNode && p.primaryIp) || null;
    if (!currentExitNode && exitNodeStatus) {
        if (exitNodeStatus.id) {
            currentExitNode = peers.find((p) => p.id === exitNodeStatus.id && p.primaryIp) || null;
        }
        if (!currentExitNode && exitNodeStatus.ips.length) {
            currentExitNode = peers.find((p) => p.ips.some((ip) => exitNodeStatus.ips.includes(ip))) || null;
        }
        if (currentExitNode) currentExitNode.isCurrentExitNode = true;
    }

    const exitNodes = peers.filter((p) => (p.exitNodeOption || p.isCurrentExitNode) && p.primaryIp);
    const currentExitNodeIp = currentExitNode ? currentExitNode.primaryIp : '';
    const hasUnknownExitNode = !currentExitNode && Boolean(
        exitNodeStatus && (exitNodeStatus.id || exitNodeStatus.ips.length)
    );

    return {
        ok: true,
        backendState,
        controlServerUrl,
        authUrl,
        authUrlAllowed,
        tailnetName,
        self,
        peers,
        visiblePeers: peers.slice(0, MAX_VISIBLE_PEERS),
        overflowPeerCount: Math.max(0, peers.length - MAX_VISIBLE_PEERS),
        exitNodes,
        currentExitNodeIp,
        hasUnknownExitNode,
        exitNodeStatus,
    };
}

// Classify a `tailscale status --json` command result.
export function parseStatusResult(cmdRes) {
    if (!cmdRes || cmdRes.cancelled || cmdRes.skipped) {
        return { kind: 'cancelled' };
    }
    // An oversized reply is cut short, so its stdout is never valid JSON.
    if (cmdRes.limitExceeded) {
        return { kind: 'error', message: OUTPUT_LIMIT_MSG };
    }
    const trimmedOut = typeof cmdRes.stdout === 'string' ? cmdRes.stdout.trim() : '';
    // Tailscale status --json may exit non-zero in Stopped or NeedsLogin while still writing valid JSON.
    if (trimmedOut.startsWith('{')) {
        const parsed = parseStatusJson(trimmedOut);
        if (parsed.ok) return { kind: 'status', status: parsed };
        return { kind: 'error', message: STATUS_ERROR_MSG };
    }
    if (!cmdRes.ok) {
        if (isPermissionError(cmdRes.stderr, cmdRes.stdout)) {
            return { kind: 'permission-error' };
        }
        if (isDaemonDownError(cmdRes.stderr, cmdRes.stdout)) {
            return { kind: 'daemon-down' };
        }
        return { kind: 'error', message: STATUS_ERROR_MSG };
    }
    const parsed = parseStatusJson(trimmedOut);
    if (parsed.ok) return { kind: 'status', status: parsed };
    return { kind: 'error', message: STATUS_ERROR_MSG };
}

// Argv builders. Every CLI command uses an argv array, never a shell string.
export const buildStatusArgv = () => ['tailscale', 'status', '--json'];
export const buildUpArgv = () => ['tailscale', 'up'];

// How the Log in button signs in from this status. 'open' opens the link
// tailscaled already has. 'up' runs `tailscale up` when the backend has not
// started: tailscaled starts it at boot only for a profile with valid prefs, so
// on a fresh install it is still in NoState, and login-interactive needs a
// started backend. There is no profile then, so `up` switches nothing away.
// 'localapi' asks tailscaled for a link on the current profile.
export function signInMethod(status) {
    if (status?.authUrl) return 'open';
    if (status?.backendState === 'NoState') return 'up';
    return 'localapi';
}
export const buildDownArgv = () => ['tailscale', 'down'];

// Validate exit-node IP against strict IP parsing AND the latest status peers.
export function buildExitNodeArgv(ip, status) {
    if (ip === '' || ip === null || ip === undefined) {
        return ['tailscale', 'set', '--exit-node='];
    }
    if (typeof ip !== 'string' || !isValidIp(ip)) return null;
    if (!status || !status.ok || !Array.isArray(status.exitNodes)) return null;
    const allowed = status.exitNodes.some((peer) => Array.isArray(peer.ips) && peer.ips.includes(ip));
    if (!allowed) return null;
    return ['tailscale', 'set', `--exit-node=${ip}`];
}

// Build exit node dropdown options and disambiguate any label that collides
// after truncation, including against the reserved "None" and "Current exit node" labels.
export function buildExitNodeOptions(status) {
    const entries = [{ label: 'None', value: '', reserved: true, peer: null }];
    if (status?.hasUnknownExitNode) {
        entries.push({ label: 'Current exit node', value: null, reserved: true, peer: null });
    }
    const exitNodes = Array.isArray(status?.exitNodes) ? status.exitNodes : [];
    for (const peer of exitNodes) {
        const shortName = sanitizeText(peer.name, MAX_EXIT_LABEL_NAME_LEN);
        const baseLabel = peer.online ? shortName : `${shortName} (offline)`;
        entries.push({ label: baseLabel, value: peer.primaryIp, reserved: false, peer });
    }

    const counts = new Map();
    if (!status?.hasUnknownExitNode) {
        counts.set('Current exit node', 1);
    }
    for (const entry of entries) {
        counts.set(entry.label, (counts.get(entry.label) || 0) + 1);
    }

    const disambiguated = entries.map((entry) => {
        if (entry.reserved || (counts.get(entry.label) || 0) <= 1) {
            return { ...entry };
        }
        const shortName = sanitizeText(entry.peer.name, MAX_EXIT_LABEL_NAME_LEN);
        const detail = entry.peer.online
            ? entry.peer.primaryIp
            : `${entry.peer.primaryIp}, offline`;
        return { ...entry, label: `${shortName} (${detail})` };
    });

    // Peer names are free text, so a name can copy another peer's annotation.
    // Append a peer's own IP while its label is still shared. A label gets it at
    // most once, and two labels that end in different IPs cannot be equal, so
    // this ends after at most one pass per entry.
    const endsWithOwnIp = (entry) => {
        const ip = entry.peer.primaryIp;
        return entry.label.endsWith(`(${ip})`) || entry.label.endsWith(`(${ip}, offline)`);
    };
    for (let pass = 0; pass <= disambiguated.length; pass++) {
        const counts2 = new Map();
        if (!status?.hasUnknownExitNode) {
            counts2.set('Current exit node', 1);
        }
        for (const entry of disambiguated) {
            counts2.set(entry.label, (counts2.get(entry.label) || 0) + 1);
        }
        let changed = false;
        for (const entry of disambiguated) {
            if (!entry.reserved
                && (counts2.get(entry.label) || 0) > 1
                && !endsWithOwnIp(entry)) {
                entry.label = `${entry.label} (${entry.peer.primaryIp})`;
                changed = true;
            }
        }
        if (!changed) break;
    }

    let selectedIndex = 0;
    if (status?.hasUnknownExitNode) {
        selectedIndex = 1;
    } else if (status?.currentExitNodeIp) {
        const idx = disambiguated.findIndex((e) => !e.reserved && e.value === status.currentExitNodeIp);
        if (idx >= 0) selectedIndex = idx;
    }

    return {
        options: disambiguated.map(({ label, value }) => ({ label, value })),
        selectedIndex,
    };
}

function findLocalApiSocket(overridePath = null) {
    if (typeof overridePath === 'string' && overridePath) return overridePath;
    for (const p of DEFAULT_LOCALAPI_SOCKETS) {
        if (GLib.file_test(p, GLib.FileTest.EXISTS)) return p;
    }
    return DEFAULT_LOCALAPI_SOCKETS[0];
}

function connectUnixAsync(socketPath, cancellable) {
    return new Promise((resolve, reject) => {
        try {
            const client = new Gio.SocketClient();
            const addr = Gio.UnixSocketAddress.new(socketPath);
            client.connect_async(addr, cancellable, (c, res) => {
                try {
                    resolve(c.connect_finish(res));
                } catch (e) {
                    reject(e);
                }
            });
        } catch (e) {
            reject(e);
        }
    });
}

// Thrown when a read passes its byte cap.
class OutputLimitError extends Error {
    constructor(what) {
        super(`${what} exceeded its size limit`);
        this.name = 'OutputLimitError';
    }
}

const isLimitError = (e) => e instanceof OutputLimitError;

const closeQuietly = (obj) => {
    try { obj.close(null); } catch (e) { /* already closed */ }
};

function writeBytesOnce(stream, bytes, cancellable) {
    return new Promise((resolve, reject) => {
        try {
            stream.write_bytes_async(bytes, GLib.PRIORITY_DEFAULT, cancellable, (s, res) => {
                try {
                    resolve(s.write_bytes_finish(res));
                } catch (e) {
                    reject(e);
                }
            });
        } catch (e) {
            reject(e);
        }
    });
}

// Write all of data (a string or Uint8Array). Do not use write_all_async with
// a JS Uint8Array: GJS frees the C copy of the array when that call returns,
// so a write that cannot finish at once (a full socket buffer) later sends
// freed memory or fails with EFAULT. write_bytes_async keeps a reference to
// the GLib.Bytes until it completes. It may write only part of it, so loop.
export async function writeAllAsync(stream, data, cancellable) {
    let rest = typeof data === 'string' ? new TextEncoder().encode(data) : data;
    while (rest.length > 0) {
        const written = await writeBytesOnce(stream, new GLib.Bytes(rest), cancellable);
        if (!Number.isInteger(written) || written <= 0 || written > rest.length) {
            throw new Error('Could not write to Tailscale.');
        }
        rest = rest.subarray(written);
    }
}

function readBytesAsync(stream, count, cancellable) {
    return new Promise((resolve, reject) => {
        try {
            stream.read_bytes_async(count, GLib.PRIORITY_DEFAULT, cancellable, (s, res) => {
                try {
                    resolve(s.read_bytes_finish(res).toArray());
                } catch (e) {
                    reject(e);
                }
            });
        } catch (e) {
            reject(e);
        }
    });
}

// Read a stream to its end as UTF-8 text. Throws OutputLimitError as soon as
// more than maxBytes arrive, without reading further.
// GJS's TextDecoder has no stream option, so the chunks are decoded together
// at the end; a character split across two chunks would otherwise break.
async function readAllBounded(stream, maxBytes, cancellable) {
    const chunks = [];
    let total = 0;
    for (;;) {
        const chunk = await readBytesAsync(stream, BULK_CHUNK_BYTES, cancellable);
        if (chunk.length === 0) break;
        total += chunk.length;
        if (total > maxBytes) throw new OutputLimitError('Command output');
        chunks.push(chunk);
    }
    if (chunks.length === 1) return new TextDecoder().decode(chunks[0]);
    const all = new Uint8Array(total);
    let off = 0;
    for (const c of chunks) {
        all.set(c, off);
        off += c.length;
    }
    chunks.length = 0;
    return new TextDecoder().decode(all);
}

// Line reader with a per-line and a total byte cap. Lines end at "\n", and a
// trailing "\r" is dropped. A DataInputStream cannot do this: read_line_async
// buffers a line of any length.
// readLines() returns every complete line read so far (at least one), or null
// at the end of the stream. readLine() returns one line. Use one of the two
// per reader. Both throw OutputLimitError past either cap.
// On GJS 1.90 an await costs about 5 us and a TextDecoder call about 2.4 us.
// Decoding one line per call made 1 MiB of two-byte lines take over 10 s, so
// all complete lines of a chunk are decoded in one call and returned together.
function createLineReader(stream, { maxLineBytes, maxTotalBytes }) {
    const decoder = new TextDecoder();
    // Unread bytes are buf[start..]. Bytes are copied only when a chunk arrives.
    let buf = new Uint8Array(0);
    let start = 0;
    let total = 0;
    let eof = false;
    let queue = [];
    let queued = 0;

    const stripCr = (line) => (line.endsWith('\r') ? line.slice(0, -1) : line);

    // Decode every complete line in the buffer. A "\n" byte never occurs
    // inside a multi-byte UTF-8 character, so splitting the text is safe.
    const drain = () => {
        const last = buf.lastIndexOf(10);
        if (last < start) return null;
        for (let p = start; p <= last;) {
            const nl = buf.indexOf(10, p);
            if (nl - p > maxLineBytes) throw new OutputLimitError('A line');
            p = nl + 1;
        }
        const lines = decoder.decode(buf.subarray(start, last)).split('\n').map(stripCr);
        start = last + 1;
        return lines;
    };

    const readLines = async (cancellable) => {
        for (;;) {
            const lines = drain();
            if (lines) return lines;
            const pending = buf.length - start;
            if (pending > maxLineBytes) throw new OutputLimitError('A line');
            if (eof) {
                if (!pending) return null;
                const rest = stripCr(decoder.decode(buf.subarray(start)));
                start = buf.length;
                return [rest];
            }
            const chunk = await readBytesAsync(stream, LINE_CHUNK_BYTES, cancellable);
            if (chunk.length === 0) {
                eof = true;
                continue;
            }
            total += chunk.length;
            if (total > maxTotalBytes) throw new OutputLimitError('The stream');
            if (pending === 0) {
                buf = chunk;
            } else {
                const joined = new Uint8Array(pending + chunk.length);
                joined.set(buf.subarray(start));
                joined.set(chunk, pending);
                buf = joined;
            }
            start = 0;
        }
    };

    return {
        readLines,
        async readLine(cancellable) {
            if (queued >= queue.length) {
                const lines = await readLines(cancellable);
                if (lines === null) return null;
                queue = lines;
                queued = 0;
            }
            return queue[queued++];
        },
    };
}

async function readHttpHead(reader, cancellable) {
    const statusLine = await reader.readLine(cancellable);
    if (statusLine === null) throw new Error('Tailscale closed the connection unexpectedly.');
    const m = statusLine.match(/^HTTP\/1\.[01]\s+(\d{3})/);
    if (!m) throw new Error('Unexpected response from Tailscale LocalAPI.');
    const statusCode = parseInt(m[1], 10);
    const headers = {};
    let ended = false;
    for (let i = 0; i < MAX_HTTP_HEADER_LINES; i++) {
        const line = await reader.readLine(cancellable);
        if (line === null) throw new Error('Tailscale closed the connection unexpectedly.');
        if (line === '') {
            ended = true;
            break;
        }
        const idx = line.indexOf(':');
        if (idx > 0) {
            const key = line.slice(0, idx).trim().toLowerCase();
            const val = line.slice(idx + 1).trim();
            headers[key] = headers[key] ? `${headers[key]}, ${val}` : val;
        }
    }
    if (!ended) throw new Error('Tailscale LocalAPI response headers exceeded limit.');
    return { statusCode, statusLine, headers };
}

function appendCapped(buf, line, cap) {
    const remaining = cap - buf.length;
    if (remaining <= 0) return buf;
    return buf + `${line}\n`.slice(0, remaining);
}

async function readSmallBody(reader, cancellable, maxBytes = MAX_HTTP_ERR_BYTES) {
    let out = '';
    while (out.length < maxBytes) {
        const line = await reader.readLine(cancellable);
        if (line === null) break;
        out = appendCapped(out, line, maxBytes);
    }
    return out.trim();
}

function waitForSubprocessExit(proc) {
    return new Promise((resolve) => {
        try {
            proc.wait_async(null, (p, res) => {
                try { p.wait_finish(res); } catch (e) { /* already waited or exited */ }
                resolve();
            });
        } catch (e) {
            resolve();
        }
    });
}

const isCancelledError = (e) => Boolean(
    e && typeof e.matches === 'function'
    && e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED)
);

// Strip gtk4-layer-shell from LD_PRELOAD so child binaries and browsers do not inherit it.
function stripLayerShellPreload(preload) {
    if (!preload) return null;
    const kept = preload.split(/[\s:]+/).filter((p) => p && !p.includes('libgtk4-layer-shell'));
    return kept.length ? kept.join(':') : null;
}

function makeSubprocessLauncher() {
    const launcher = new Gio.SubprocessLauncher({
        flags: Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE,
    });
    launcher.setenv('LC_ALL', 'C', true);
    launcher.setenv('LANGUAGE', 'C', true);
    const cleaned = stripLayerShellPreload(GLib.getenv('LD_PRELOAD'));
    if (cleaned) launcher.setenv('LD_PRELOAD', cleaned, true);
    else launcher.unsetenv('LD_PRELOAD');
    return launcher;
}

// Single-operation controller. Guarantees at most one tailscale subprocess or
// LocalAPI login stream runs at a time, waits for a cancelled subprocess to exit
// before starting the next operation, and cancels in-flight work on hide or teardown.
export function createTailscaleRunner({ socketPath = null } = {}) {
    const lim = {
        statusStdoutBytes: MAX_STATUS_STDOUT_BYTES,
        cliStderrBytes: MAX_CLI_STDERR_BYTES,
        cliLineBytes: MAX_CLI_LINE_BYTES,
        cliStreamBytes: MAX_CLI_STREAM_BYTES,
        localApiLineBytes: MAX_LOCALAPI_LINE_BYTES,
        localApiReplyBytes: MAX_LOCALAPI_REPLY_BYTES,
        ipnWatchBytes: MAX_IPN_WATCH_BYTES,
    };
    let activeJob = null;
    // The pending reservation, as { epoch }, or null. Only its owner may
    // release it, so a superseded caller cannot clear a newer reservation.
    let reservation = null;
    let cancelEpoch = 0;

    const release = (token) => {
        if (reservation === token) reservation = null;
    };

    // A reservation that has not been claimed yet is dropped here. Its owner
    // sees the new epoch in claim() and returns cancelled without spawning.
    const cancelActive = () => {
        cancelEpoch++;
        reservation = null;
        const job = activeJob;
        if (!job) return Promise.resolve();
        job.cancel();
        return job.exitedPromise;
    };

    // On success the slot stays reserved until the caller sets activeJob with
    // claim(). The reservation happens before the caller's first await, so a
    // second call in the same main loop iteration (the page and the window
    // both emitting map) sees isBusy() and skips instead of starting a
    // second subprocess. The caller resumes at least one microtask later, and
    // GTK can emit unmap or a teardown signal in that gap, so claim() checks
    // the epoch again before anything starts.
    const acquireSlot = async (kind) => {
        const myEpoch = cancelEpoch;
        if (reservation) return { ok: false, skipped: true };
        if (!activeJob) {
            reservation = { epoch: myEpoch };
            return { ok: true, token: reservation };
        }
        if (kind === 'read' && !activeJob.cancelling) {
            return { ok: false, skipped: true };
        }
        if (kind === 'action' && activeJob.kind !== 'read' && !activeJob.cancelling) {
            return { ok: false, skipped: true };
        }
        const token = { epoch: myEpoch };
        reservation = token;
        const prev = activeJob;
        if (!prev.cancelling) prev.cancel();
        await prev.exitedPromise;
        if (cancelEpoch !== myEpoch || reservation !== token) {
            release(token);
            return { ok: false, cancelled: true };
        }
        if (activeJob) {
            release(token);
            return { ok: false, skipped: true };
        }
        return { ok: true, token };
    };

    // Returns false, and releases the reservation, when cancelActive() ran
    // after acquireSlot() reserved it. The caller must then start nothing.
    const claim = (job, token) => {
        if (reservation !== token || cancelEpoch !== token.epoch || activeJob) {
            release(token);
            return false;
        }
        activeJob = job;
        reservation = null;
        return true;
    };

    const slotFailure = (slot, extra = {}) => ({
        ok: false,
        skipped: Boolean(slot.skipped),
        cancelled: Boolean(slot.cancelled),
        ...extra,
        stdout: '',
        stderr: '',
    });

    const runBuffered = async (argv, { kind = 'read', timeoutMs = READ_TIMEOUT_MS } = {}) => {
        const slot = await acquireSlot(kind);
        if (!slot.ok) return slotFailure(slot);

        return new Promise((resolve) => {
            let done = false;
            let timer = 0;
            let proc = null;
            let resolveExited = null;
            const exitedPromise = new Promise((r) => { resolveExited = r; });
            const cancellable = new Gio.Cancellable();

            const clearTimer = () => {
                if (timer) GLib.source_remove(timer);
                timer = 0;
            };

            const finish = (result, waitExit = false) => {
                if (done) return;
                done = true;
                clearTimer();
                if (waitExit && proc) {
                    exitedPromise.then(() => resolve(result));
                } else {
                    if (activeJob === job) activeJob = null;
                    resolveExited();
                    resolve(result);
                }
            };

            const killProc = () => {
                job.cancelling = true;
                cancellable.cancel();
                if (proc) {
                    try { proc.force_exit(); } catch (e) { /* already exited */ }
                }
            };

            const job = {
                kind,
                cancelling: false,
                exitedPromise,
                cancel() {
                    killProc();
                    finish({ ok: false, cancelled: true, stdout: '', stderr: '' }, true);
                },
            };
            if (!claim(job, slot.token)) {
                resolve({ ok: false, skipped: false, cancelled: true, stdout: '', stderr: '' });
                return;
            }

            try {
                proc = makeSubprocessLauncher().spawnv(argv);
            } catch (e) {
                finish({ ok: false, stdout: '', stderr: `${e.message}` }, false);
                return;
            }

            const exitP = waitForSubprocessExit(proc);

            if (timeoutMs > 0) {
                timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, timeoutMs, () => {
                    timer = 0;
                    killProc();
                    finish({ ok: false, timedOut: true, stdout: '', stderr: 'timed out' }, true);
                    return GLib.SOURCE_REMOVE;
                });
            }

            // Each pipe closes once its own read has settled. Closing a stream
            // with a read still pending fails with G_IO_ERROR_PENDING.
            const readPipe = (stream, cap) => readAllBounded(stream, cap, cancellable)
                .finally(() => closeQuietly(stream));
            const outP = readPipe(proc.get_stdout_pipe(), lim.statusStdoutBytes);
            const errP = readPipe(proc.get_stderr_pipe(), lim.cliStderrBytes);
            Promise.all([outP, errP, exitP]).then(([stdout, stderr]) => {
                finish({ ok: proc.get_successful(), stdout, stderr }, true);
            }).catch((e) => {
                if (done) return;
                killProc();
                if (isLimitError(e)) {
                    finish({ ok: false, limitExceeded: true, stdout: '', stderr: OUTPUT_LIMIT_MSG }, true);
                    return;
                }
                const cancelled = isCancelledError(e);
                finish({ ok: false, cancelled, stdout: '', stderr: cancelled ? '' : `${e.message}` }, true);
            });
            // Promise.all reports only the first failure; keep the other pipe quiet.
            outP.catch(() => {});
            errP.catch(() => {});
            // The job ends once the process has exited and both pipe reads have
            // settled, so cancelActive() can still cancel a read left pending.
            Promise.allSettled([outP, errP, exitP]).then(() => {
                if (activeJob === job) activeJob = null;
                resolveExited();
            });
        });
    };

    // Stream stdout and stderr line-by-line so `tailscale up` (if re-authentication
    // is required) can hand off its AuthURL immediately instead of blocking forever
    // waiting for the human to finish browser login.
    const runStreaming = async (argv, {
        timeoutMs = MUTATE_TIMEOUT_MS,
        stopOnAnyUrl = false,
        stopAfterAuthPrompt = false,
    } = {}) => {
        const slot = await acquireSlot('action');
        if (!slot.ok) return slotFailure(slot, { authUrl: null });

        return new Promise((resolve) => {
            let done = false;
            let timer = 0;
            let proc = null;
            let stdoutBuf = '';
            let stderrBuf = '';
            let sawAuthPrompt = false;
            let openStreams = 2;
            let exited = false;
            let resolveExited = null;
            const exitedPromise = new Promise((r) => { resolveExited = r; });
            const cancellable = new Gio.Cancellable();

            // Cancelling ends any pending read. Each pump then closes its own
            // stream after that read settles (see pump), never while it is pending.
            const finish = (result, waitExit = false) => {
                if (done) return;
                done = true;
                if (timer) GLib.source_remove(timer);
                timer = 0;
                cancellable.cancel();
                if (waitExit && proc) {
                    exitedPromise.then(() => resolve(result));
                } else {
                    if (activeJob === job) activeJob = null;
                    resolveExited();
                    resolve(result);
                }
            };

            const killProc = () => {
                job.cancelling = true;
                cancellable.cancel();
                if (proc) {
                    try { proc.force_exit(); } catch (e) { /* already exited */ }
                }
            };

            const job = {
                kind: 'action',
                cancelling: false,
                exitedPromise,
                cancel() {
                    killProc();
                    finish({ ok: false, cancelled: true, authUrl: null, stdout: stdoutBuf, stderr: stderrBuf }, true);
                },
            };
            if (!claim(job, slot.token)) {
                resolve({ ok: false, skipped: false, cancelled: true, authUrl: null, stdout: '', stderr: '' });
                return;
            }

            try {
                proc = makeSubprocessLauncher().spawnv(argv);
            } catch (e) {
                finish({ ok: false, authUrl: null, stdout: '', stderr: `${e.message}` }, false);
                return;
            }

            if (timeoutMs > 0) {
                timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, timeoutMs, () => {
                    timer = 0;
                    killProc();
                    finish({ ok: false, timedOut: true, authUrl: null, stdout: stdoutBuf, stderr: stderrBuf || 'timed out' }, true);
                    return GLib.SOURCE_REMOVE;
                });
            }

            // The job ends once the process has exited and both pumps have
            // settled, so cancelActive() can still cancel a read left pending.
            const maybeFinishOnExit = () => {
                if (!exited || openStreams !== 0) return;
                if (activeJob === job) activeJob = null;
                resolveExited();
                if (!done) {
                    finish({
                        ok: proc.get_successful(),
                        authUrl: null,
                        stdout: stdoutBuf,
                        stderr: stderrBuf,
                    }, true);
                }
            };

            // Returns true when the line ends the run.
            const handleLine = (line, isStderr) => {
                if (isStderr) {
                    stderrBuf = appendCapped(stderrBuf, line, MAX_STREAM_BYTES);
                } else {
                    stdoutBuf = appendCapped(stdoutBuf, line, MAX_STREAM_BYTES);
                }
                if (/to authenticate,\s*visit:/i.test(line)) {
                    sawAuthPrompt = true;
                }
                const foundUrl = extractFirstHttpsUrl(line);
                const standaloneUrl = foundUrl !== null && line.trim() === foundUrl
                    && !isPermissionError(stderrBuf, stdoutBuf);
                const shouldCapture = foundUrl !== null && (
                    (stopOnAnyUrl && (sawAuthPrompt || standaloneUrl))
                    || (stopAfterAuthPrompt && sawAuthPrompt)
                );
                if (!shouldCapture) return false;
                killProc();
                finish({ ok: true, authUrl: foundUrl, stdout: stdoutBuf, stderr: stderrBuf }, true);
                return true;
            };

            const pump = async (stream, isStderr) => {
                const reader = createLineReader(stream, {
                    maxLineBytes: lim.cliLineBytes,
                    maxTotalBytes: lim.cliStreamBytes,
                });
                try {
                    let stop = false;
                    while (!done && !stop) {
                        const lines = await reader.readLines(cancellable);
                        if (lines === null) break;
                        for (const line of lines) {
                            if (done || handleLine(line, isStderr)) {
                                stop = true;
                                break;
                            }
                        }
                    }
                } catch (e) {
                    if (!done && isLimitError(e)) {
                        killProc();
                        finish({ ok: false, limitExceeded: true, authUrl: null, stdout: stdoutBuf, stderr: OUTPUT_LIMIT_MSG }, true);
                    }
                    // Any other read error ends only this stream.
                } finally {
                    closeQuietly(stream);
                    openStreams--;
                    maybeFinishOnExit();
                }
            };

            pump(proc.get_stdout_pipe(), false);
            pump(proc.get_stderr_pipe(), true);

            waitForSubprocessExit(proc).then(() => {
                exited = true;
                maybeFinishOnExit();
            });
        });
    };

    // Start interactive login on the current profile via Tailscale's LocalAPI:
    // subscribe to /localapi/v0/watch-ipn-bus?mask=0 first (wait for 200 OK
    // headers so the watcher is registered), then POST /localapi/v0/login-interactive
    // (StartLoginInteractiveAs), and return the BrowseToURL notification.
    // It keeps the current profile and its prefs, and tailscaled applies its
    // 6d23h AuthURL age check. It needs a started backend, so a fresh install
    // signs in with `tailscale up` instead (see signInMethod).
    const startLoginInteractive = async ({ timeoutMs = MUTATE_TIMEOUT_MS } = {}) => {
        const slot = await acquireSlot('action');
        if (!slot.ok) return slotFailure(slot, { authUrl: null });

        return new Promise((resolve) => {
            let done = false;
            let timer = 0;
            let work = null;
            let result = null;
            let resolveExited = null;
            const exitedPromise = new Promise((r) => { resolveExited = r; });
            const cancellable = new Gio.Cancellable();
            const closeables = [];

            const settle = () => {
                for (const c of closeables.splice(0)) closeQuietly(c);
                if (activeJob === job) activeJob = null;
                resolveExited();
                resolve(result);
            };

            // Cancel first and close the connections only once the login task
            // below has returned, so no read or write is pending on them.
            const finish = (res) => {
                if (done) return;
                done = true;
                result = res;
                if (timer) GLib.source_remove(timer);
                timer = 0;
                cancellable.cancel();
                if (work) work.then(settle);
                else settle();
            };

            const job = {
                kind: 'action',
                cancelling: false,
                exitedPromise,
                cancel() {
                    job.cancelling = true;
                    finish({ ok: false, cancelled: true, authUrl: null, stdout: '', stderr: '' });
                },
            };
            if (!claim(job, slot.token)) {
                resolve({ ok: false, skipped: false, cancelled: true, authUrl: null, stdout: '', stderr: '' });
                return;
            }

            if (timeoutMs > 0) {
                timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, timeoutMs, () => {
                    timer = 0;
                    job.cancelling = true;
                    finish({ ok: false, timedOut: true, authUrl: null, stdout: '', stderr: 'timed out' });
                    return GLib.SOURCE_REMOVE;
                });
            }

            work = (async () => {
                const sock = findLocalApiSocket(socketPath);
                // 1. Subscribe to IPN bus before triggering StartLoginInteractive.
                const watchConn = await connectUnixAsync(sock, cancellable);
                closeables.push(watchConn);
                if (done) return;
                await writeAllAsync(
                    watchConn.get_output_stream(),
                    'GET /localapi/v0/watch-ipn-bus?mask=0 HTTP/1.0\r\nHost: local-tailscaled.sock\r\n\r\n',
                    cancellable
                );
                const watchReader = createLineReader(watchConn.get_input_stream(), {
                    maxLineBytes: lim.localApiLineBytes,
                    maxTotalBytes: lim.ipnWatchBytes,
                });
                const watchHead = await readHttpHead(watchReader, cancellable);
                if (watchHead.statusCode !== 200) {
                    const body = await readSmallBody(watchReader, cancellable);
                    finish({
                        ok: false,
                        authUrl: null,
                        stdout: '',
                        stderr: body || (watchHead.statusCode === 403 ? 'Access denied' : watchHead.statusLine),
                    });
                    return;
                }

                // 2. Request interactive login on the current profile.
                const postConn = await connectUnixAsync(sock, cancellable);
                closeables.push(postConn);
                if (done) return;
                await writeAllAsync(
                    postConn.get_output_stream(),
                    'POST /localapi/v0/login-interactive HTTP/1.0\r\nHost: local-tailscaled.sock\r\nContent-Length: 0\r\n\r\n',
                    cancellable
                );
                const postReader = createLineReader(postConn.get_input_stream(), {
                    maxLineBytes: lim.localApiLineBytes,
                    maxTotalBytes: lim.localApiReplyBytes,
                });
                const postHead = await readHttpHead(postReader, cancellable);
                const postBody = postHead.statusCode === 204 ? '' : await readSmallBody(postReader, cancellable);
                closeQuietly(postConn);

                if (postHead.statusCode < 200 || postHead.statusCode >= 300) {
                    finish({
                        ok: false,
                        authUrl: null,
                        stdout: '',
                        stderr: postBody || (postHead.statusCode === 403 ? 'login access denied' : postHead.statusLine),
                    });
                    return;
                }

                // 3. Read newline-delimited ipn.Notify JSON messages until BrowseToURL arrives.
                const chunked = (watchHead.headers['transfer-encoding'] || '').toLowerCase().includes('chunked');
                for (let i = 0; i < MAX_IPN_NOTIFIES && !done; i++) {
                    const line = await watchReader.readLine(cancellable);
                    if (line === null) break;
                    const trimmed = line.trim();
                    if (!trimmed) continue;
                    if (chunked && /^[0-9a-fA-F]+(?:;.*)?$/.test(trimmed)) {
                        if (parseInt(trimmed, 16) === 0) break;
                        continue;
                    }
                    if (!trimmed.startsWith('{')) continue;
                    let notify;
                    try {
                        notify = JSON.parse(trimmed);
                    } catch (e) {
                        continue;
                    }
                    if (!isPlainObject(notify)) continue;
                    if (typeof notify.BrowseToURL === 'string' && notify.BrowseToURL.trim()) {
                        finish({ ok: true, authUrl: notify.BrowseToURL.trim(), stdout: '', stderr: '' });
                        return;
                    }
                    if ((notify.LoginFinished !== undefined && notify.LoginFinished !== null) || notify.State === 6) {
                        finish({ ok: true, authUrl: null, loggedIn: true, stdout: '', stderr: '' });
                        return;
                    }
                    if (typeof notify.ErrMessage === 'string' && notify.ErrMessage.trim()) {
                        finish({ ok: false, authUrl: null, stdout: '', stderr: notify.ErrMessage.trim() });
                        return;
                    }
                }

                finish({
                    ok: false,
                    authUrl: null,
                    stdout: '',
                    stderr: 'Tailscale closed the login stream before returning a sign-in link.',
                });
            })().catch((e) => {
                if (done) return;
                const cancelled = isCancelledError(e);
                let stderr = '';
                if (isLimitError(e)) stderr = OUTPUT_LIMIT_MSG;
                else if (!cancelled) stderr = `${e.message || e}`;
                finish({
                    ok: false,
                    cancelled,
                    limitExceeded: isLimitError(e),
                    authUrl: null,
                    stdout: '',
                    stderr,
                });
            });
        });
    };

    return {
        runBuffered,
        runStreaming,
        startLoginInteractive,
        cancelActive,
        isBusy: () => activeJob !== null || reservation !== null,
    };
}

function openAuthUrl(url, controlServerUrl, onResult) {
    if (!isAllowedAuthUrl(url, controlServerUrl)) {
        onResult(false, 'The login link points to an untrusted host and was not opened.');
        return;
    }
    try {
        const launchCtx = new Gio.AppLaunchContext();
        const cleaned = stripLayerShellPreload(GLib.getenv('LD_PRELOAD'));
        if (cleaned) launchCtx.setenv('LD_PRELOAD', cleaned);
        else launchCtx.unsetenv('LD_PRELOAD');
        Gio.AppInfo.launch_default_for_uri_async(url, launchCtx, null, (_obj, res) => {
            try {
                const ok = Gio.AppInfo.launch_default_for_uri_finish(res);
                if (ok) onResult(true, '');
                else onResult(false, 'Could not open the login link in a browser.');
            } catch (e) {
                onResult(false, `Could not open the login link: ${sanitizeText(e.message, MAX_ERROR_LEN)}`);
            }
        });
    } catch (e) {
        onResult(false, `Could not open the login link: ${sanitizeText(e.message, MAX_ERROR_LEN)}`);
    }
}

function firstErrorLine(res) {
    if (res.timedOut) return 'The command timed out.';
    const raw = (res.stderr || res.stdout || '').trim().split('\n').map((l) => l.trim()).filter(Boolean)[0] || '';
    return sanitizeText(raw, MAX_ERROR_LEN) || 'The command failed.';
}

function plainLabel(text, props = {}) {
    const label = new Gtk.Label({
        label: text,
        use_markup: false,
        ...props,
    });
    return label;
}

// Build the Tailscale section for the Network page.
// Returns null if no `tailscale` binary is on PATH.
export function buildTailscale(ctx, pageWidget, { socketPath = null } = {}) {
    if (!GLib.find_program_in_path('tailscale')) return null;

    const holder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    const runner = createTailscaleRunner({ socketPath });

    let destroyed = false;
    let pollId = 0;
    let busy = false;
    let busyText = '';
    let latestStatus = null;
    let viewState = { kind: 'loading' };
    let permissionError = false;
    let actionError = '';
    let lastRenderSig = null;

    const copyTimers = new Set();
    let watchedStack = null;
    let watchedStackSig = 0;
    let watchedWin = null;
    let watchedWinMapSig = 0;
    let watchedWinUnmapSig = 0;

    const clearCopyTimers = () => {
        for (const id of copyTimers) GLib.source_remove(id);
        copyTimers.clear();
    };

    const makeCopyButton = (text, tooltip) => {
        const btn = new Gtk.Button({ label: 'Copy', tooltip_text: tooltip });
        btn.valign = Gtk.Align.CENTER;
        btn.connect('clicked', () => {
            if (!copyText(text, btn)) return;
            btn.set_label('Copied');
            const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, COPY_FEEDBACK_MS, () => {
                copyTimers.delete(id);
                if (!destroyed) btn.set_label('Copy');
                return GLib.SOURCE_REMOVE;
            });
            copyTimers.add(id);
        });
        return btn;
    };

    const makePermissionRow = (leadText) => {
        const wrap = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
        wrap.add_css_class('settings-row');

        const title = plainLabel('Permission required', { xalign: 0, wrap: true });
        title.add_css_class('settings-row-strong');
        title.add_css_class('ts-notice-warning');
        wrap.append(title);

        const body = plainLabel(leadText, { xalign: 0, wrap: true });
        body.add_css_class('dim-label');
        body.add_css_class('settings-row-subtitle');
        wrap.append(body);

        const cmdRow = new Gtk.Box({ spacing: 10 });
        cmdRow.add_css_class('ts-command-box');
        const cmdLabel = plainLabel(OPERATOR_HINT_CMD, {
            xalign: 0,
            hexpand: true,
            selectable: true,
            wrap: true,
            wrap_mode: Pango.WrapMode.CHAR,
        });
        cmdLabel.add_css_class('ts-mono');
        cmdRow.append(cmdLabel);
        cmdRow.append(makeCopyButton(OPERATOR_HINT_CMD, 'Copy operator command'));
        wrap.append(cmdRow);

        return wrap;
    };

    const makeNoticeRow = (text) => {
        const wrap = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4 });
        wrap.add_css_class('settings-row');
        const label = plainLabel(text, { xalign: 0, wrap: true });
        label.add_css_class('ts-notice-warning');
        label.add_css_class('settings-row-subtitle');
        wrap.append(label);
        return wrap;
    };

    const makeIpRow = (title, ip) => {
        const h = new Gtk.Box({ spacing: 12 });
        h.add_css_class('settings-row');
        const v = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            hexpand: true,
            valign: Gtk.Align.CENTER,
        });
        v.append(plainLabel(title, { xalign: 0 }));
        const ipLabel = plainLabel(ip, {
            xalign: 0,
            selectable: true,
            ellipsize: Pango.EllipsizeMode.END,
        });
        ipLabel.add_css_class('dim-label');
        ipLabel.add_css_class('settings-row-subtitle');
        ipLabel.add_css_class('ts-mono');
        v.append(ipLabel);
        h.append(v);
        h.append(makeCopyButton(ip, `Copy ${title}`));
        return h;
    };

    const makeDeviceRow = (peer) => {
        const h = new Gtk.Box({ spacing: 12 });
        h.add_css_class('settings-row');

        const dot = new Gtk.Box({ halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER });
        dot.set_size_request(8, 8);
        dot.add_css_class('ts-status-dot');
        dot.add_css_class(peer.online ? 'ts-status-online' : 'ts-status-offline');
        dot.set_tooltip_text(peer.online ? 'Online' : 'Offline');
        h.append(dot);

        const v = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            hexpand: true,
            valign: Gtk.Align.CENTER,
        });
        v.append(plainLabel(peer.name, {
            xalign: 0,
            ellipsize: Pango.EllipsizeMode.END,
        }));
        const metaParts = [];
        if (peer.os) metaParts.push(peer.os);
        metaParts.push(peer.online ? 'Online' : 'Offline');
        if (peer.isCurrentExitNode) metaParts.push('Exit node');
        const sub = plainLabel(metaParts.join(' · '), {
            xalign: 0,
            ellipsize: Pango.EllipsizeMode.END,
        });
        sub.add_css_class('dim-label');
        sub.add_css_class('settings-row-subtitle');
        v.append(sub);
        h.append(v);

        if (peer.primaryIp) {
            const ipLabel = plainLabel(peer.primaryIp, {
                xalign: 1,
                selectable: true,
                valign: Gtk.Align.CENTER,
            });
            ipLabel.add_css_class('dim-label');
            ipLabel.add_css_class('ts-mono');
            h.append(ipLabel);
        }

        return h;
    };

    const isPageActive = () => {
        if (destroyed) return false;
        if (!pageWidget.get_mapped()) return false;
        const win = ctx.getWindow();
        if (win && !win.get_mapped()) return false;
        const parent = pageWidget.get_parent();
        if (parent instanceof Gtk.Stack && parent.get_visible_child() !== pageWidget) return false;
        return true;
    };

    const stopPoll = () => {
        if (pollId) {
            GLib.source_remove(pollId);
            pollId = 0;
        }
    };

    let turn = 0;
    const startPoll = () => {
        if (pollId || destroyed) return;
        pollId = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, POLL_INTERVAL_S, () => {
            if (!isPageActive()) {
                pollId = 0;
                return GLib.SOURCE_REMOVE;
            }
            // On another workspace GTK still calls the window mapped. Without the
            // keyboard it looks once a minute.
            turn = (turn + 1) % 12;
            if (!busy && !runner.isBusy() && (turn === 0 || ctx.getWindow()?.is_active)) refresh();
            return GLib.SOURCE_CONTINUE;
        });
    };

    const handleActionResult = async (res) => {
        busy = false;
        busyText = '';
        if (destroyed) return;
        if (res.cancelled || res.skipped) {
            render(true);
            return;
        }

        if (res.authUrl) {
            permissionError = false;
            openAuthUrl(res.authUrl, latestStatus?.controlServerUrl || null, (ok, errMsg) => {
                if (destroyed) return;
                if (!ok) actionError = errMsg;
                render(true);
            });
        } else if (!res.ok) {
            if (isPermissionError(res.stderr, res.stdout)) {
                permissionError = true;
                actionError = '';
            } else {
                actionError = firstErrorLine(res);
            }
        } else {
            permissionError = false;
            actionError = '';
        }

        lastRenderSig = null;
        if (isPageActive()) await refresh();
        else render(true);
    };

    const runBusy = async (label, work) => {
        if (busy || destroyed) return;
        busy = true;
        busyText = label;
        actionError = '';
        render(true);
        await handleActionResult(await work());
    };

    const runAction = (argv, label, { streaming = false, stopOnAnyUrl = false, stopAfterAuthPrompt = false } = {}) =>
        runBusy(label, () => (streaming
            ? runner.runStreaming(argv, { timeoutMs: MUTATE_TIMEOUT_MS, stopOnAnyUrl, stopAfterAuthPrompt })
            : runner.runBuffered(argv, { kind: 'action', timeoutMs: MUTATE_TIMEOUT_MS })));

    const runInteractiveLogin = (label = 'Requesting sign-in link...') =>
        runBusy(label, () => runner.startLoginInteractive({ timeoutMs: MUTATE_TIMEOUT_MS }));

    const handleLogin = () => {
        if (busy || destroyed) return;
        const authUrl = latestStatus?.authUrl || '';
        const controlUrl = latestStatus?.controlServerUrl || null;
        const method = signInMethod(latestStatus);
        if (method === 'open') {
            actionError = '';
            openAuthUrl(authUrl, controlUrl, (ok, errMsg) => {
                if (destroyed) return;
                if (!ok) {
                    actionError = errMsg;
                    render(true);
                }
            });
            return;
        }
        if (method === 'up') {
            runAction(buildUpArgv(), 'Requesting sign-in link...', {
                streaming: true,
                stopAfterAuthPrompt: true,
            });
            return;
        }
        runInteractiveLogin('Requesting sign-in link...');
    };

    const handleToggle = (wantConnected) => {
        if (wantConnected) {
            runAction(buildUpArgv(), 'Connecting...', {
                streaming: true,
                stopAfterAuthPrompt: true,
            });
        } else {
            runAction(buildDownArgv(), 'Disconnecting...');
        }
    };

    const handleExitNodePick = (ip) => {
        const argv = buildExitNodeArgv(ip, latestStatus);
        if (!argv) {
            actionError = 'Could not select that exit node because its address is not valid.';
            render(true);
            return;
        }
        runAction(argv, ip ? 'Updating exit node...' : 'Clearing exit node...');
    };

    const render = (force = false) => {
        if (destroyed) return;
        const sig = JSON.stringify({
            viewState,
            permissionError,
            actionError,
            busy,
            busyText,
        });
        if (!force && sig === lastRenderSig) return;
        lastRenderSig = sig;

        clearCopyTimers();
        clearCard(holder);

        if (viewState.kind === 'loading') {
            holder.append(group('Tailscale', [
                row('Tailscale', 'Reading Tailscale status...', null),
            ]));
            return;
        }

        if (viewState.kind === 'daemon-down') {
            const badge = plainLabel('Not running');
            badge.add_css_class('dim-label');
            holder.append(group('Tailscale', [
                row('Tailscale', 'The tailscaled service is not running. Start tailscaled to connect.', badge),
            ]));
            return;
        }

        if (viewState.kind === 'permission-error') {
            holder.append(group('Tailscale', [
                makePermissionRow('Your user cannot read or change Tailscale state. Run this command once in a terminal, then try again:'),
            ]));
            return;
        }

        if (viewState.kind === 'error') {
            holder.append(group('Tailscale', [
                row('Tailscale', viewState.message || STATUS_ERROR_MSG, null),
            ]));
            return;
        }

        const st = viewState.status;
        const mainGroup = group('Tailscale', []);

        const appendErrors = (card) => {
            if (permissionError) {
                addRow(card, makePermissionRow('Your user cannot change Tailscale settings. Run this command once in a terminal, then try again:'));
            }
            if (actionError) addRow(card, makeNoticeRow(actionError));
        };

        const makeConnectSwitch = (active, sensitive) => {
            const sw = new Gtk.Switch({ active, sensitive });
            let ready = false;
            sw.connect('notify::active', () => {
                if (!ready || busy || destroyed) return;
                handleToggle(sw.get_active());
            });
            ready = true;
            return sw;
        };

        if (st.backendState === 'NeedsLogin' || (st.backendState === 'NoState' && !st.self.ips.length)) {
            const loginBtn = new Gtk.Button({
                label: busy ? 'Starting...' : 'Log in',
                tooltip_text: st.authUrl ? 'Open the current sign-in page' : 'Start sign-in on this profile',
            });
            loginBtn.add_css_class('suggested-action');
            loginBtn.set_sensitive(!busy);
            loginBtn.connect('clicked', handleLogin);

            let control = loginBtn;
            if (st.authUrl) {
                const controls = new Gtk.Box({ spacing: 8 });
                const freshBtn = new Gtk.Button({
                    label: 'New link',
                    tooltip_text: 'Request a fresh sign-in link on this profile',
                });
                freshBtn.set_sensitive(!busy);
                freshBtn.connect('clicked', () => runInteractiveLogin('Requesting a new sign-in link...'));
                controls.append(freshBtn);
                controls.append(loginBtn);
                control = controls;
            }
            addRow(mainGroup._card, row('Tailscale', busy ? busyText : 'Sign in to connect this device to your tailnet.', control));
            if (st.authUrl && !st.authUrlAllowed) {
                addRow(mainGroup._card, makeNoticeRow('The login link points to an untrusted host and will not be opened.'));
            }
            appendErrors(mainGroup._card);
            holder.append(mainGroup);
            return;
        }

        if (st.backendState === 'InUseOtherUser') {
            addRow(mainGroup._card, makePermissionRow('Tailscale is controlled by another user. Run this command once in a terminal to manage it from this account:'));
            holder.append(mainGroup);
            return;
        }

        if (st.backendState === 'NeedsMachineAuth') {
            const badge = plainLabel('Pending approval');
            badge.add_css_class('dim-label');
            addRow(mainGroup._card, row('Tailscale', 'This device is waiting for approval from a tailnet administrator.', badge));
            holder.append(mainGroup);
            return;
        }

        if (st.backendState === 'Stopped' || st.backendState === 'Starting' || st.backendState === 'NoState') {
            const starting = st.backendState === 'Starting';
            const sw = makeConnectSwitch(starting, !busy && !starting);
            const subtitle = busy ? busyText : (starting ? 'Connecting...' : 'Disconnected');
            addRow(mainGroup._card, row('Tailscale', subtitle, sw));
            appendErrors(mainGroup._card);
            holder.append(mainGroup);
            return;
        }

        // Running state.
        const sw = makeConnectSwitch(true, !busy);
        const connSubtitle = busy
            ? busyText
            : (st.tailnetName ? `Connected to ${st.tailnetName}` : 'Connected');
        addRow(mainGroup._card, row('Tailscale', connSubtitle, sw));

        const selfNameLabel = plainLabel(st.self.name, {
            xalign: 1,
            selectable: true,
            wrap: true,
            wrap_mode: Pango.WrapMode.WORD_CHAR,
            max_width_chars: 36,
        });
        selfNameLabel.add_css_class('dim-label');
        addRow(mainGroup._card, row('This device', null, selfNameLabel));

        if (st.self.ipv4) {
            addRow(mainGroup._card, makeIpRow('IPv4 address', st.self.ipv4));
        }
        if (st.self.ipv6) {
            addRow(mainGroup._card, makeIpRow('IPv6 address', st.self.ipv6));
        }

        // Exit node picker.
        const { options: exitOptions, selectedIndex: selectedIdx } = buildExitNodeOptions(st);
        const exitLabels = exitOptions.map((o) => o.label);
        const exitValues = exitOptions.map((o) => o.value);

        const dd = Gtk.DropDown.new_from_strings(exitLabels);
        dd.set_selected(selectedIdx);
        dd.set_sensitive(!busy && exitLabels.length > 1);
        let ddReady = false;
        dd.connect('notify::selected', () => {
            if (!ddReady || busy || destroyed) return;
            const idx = dd.get_selected();
            if (idx < 0 || idx >= exitValues.length) return;
            const picked = exitValues[idx];
            if (picked === null) return;
            if (picked === st.currentExitNodeIp && !st.hasUnknownExitNode) return;
            handleExitNodePick(picked);
        });
        ddReady = true;

        let exitSubtitle = 'Route internet traffic through another device';
        if (st.exitNodes.length === 0 && !st.hasUnknownExitNode) {
            exitSubtitle = 'No devices offer exit node access';
        } else if (st.exitNodeStatus && !st.exitNodeStatus.online && (st.currentExitNodeIp || st.hasUnknownExitNode)) {
            exitSubtitle = 'The selected exit node is offline';
        }
        addRow(mainGroup._card, row('Exit node', exitSubtitle, dd));

        appendErrors(mainGroup._card);

        holder.append(mainGroup);

        // Device list (peers).
        const devicesGroup = group('Tailscale devices', []);
        if (st.visiblePeers.length === 0) {
            const empty = dim('No other devices on this tailnet.');
            empty.add_css_class('settings-row');
            addRow(devicesGroup._card, empty);
        } else {
            for (const peer of st.visiblePeers) {
                addRow(devicesGroup._card, makeDeviceRow(peer));
            }
            if (st.overflowPeerCount > 0) {
                const more = dim(
                    `Showing ${MAX_VISIBLE_PEERS} of ${st.peers.length} devices (${st.overflowPeerCount} more).`
                );
                more.add_css_class('settings-row');
                addRow(devicesGroup._card, more);
            }
        }
        holder.append(devicesGroup);
    };

    const refresh = async () => {
        if (destroyed || busy || runner.isBusy() || !isPageActive()) return;
        const res = await runner.runBuffered(buildStatusArgv(), {
            kind: 'read',
            timeoutMs: READ_TIMEOUT_MS,
        });
        if (destroyed || !isPageActive()) return;
        const parsed = parseStatusResult(res);
        if (parsed.kind === 'cancelled') return;
        viewState = parsed;
        if (parsed.kind === 'status') {
            latestStatus = parsed.status;
        } else {
            latestStatus = null;
        }
        render();
    };

    const attachParentWatchers = () => {
        const parent = pageWidget.get_parent();
        if (parent instanceof Gtk.Stack && parent !== watchedStack) {
            if (watchedStack && watchedStackSig) watchedStack.disconnect(watchedStackSig);
            watchedStack = parent;
            watchedStackSig = watchedStack.connect('notify::visible-child', syncActive);
        }
        const win = ctx.getWindow();
        if (win && win !== watchedWin) {
            if (watchedWin) {
                if (watchedWinMapSig) watchedWin.disconnect(watchedWinMapSig);
                if (watchedWinUnmapSig) watchedWin.disconnect(watchedWinUnmapSig);
            }
            watchedWin = win;
            watchedWinMapSig = watchedWin.connect('map', syncActive);
            watchedWinUnmapSig = watchedWin.connect('unmap', syncActive);
        }
    };

    const syncActive = () => {
        if (destroyed) return;
        attachParentWatchers();
        if (isPageActive()) {
            startPoll();
            if (!busy && !runner.isBusy()) refresh();
        } else {
            stopPoll();
            clearCopyTimers();
            runner.cancelActive();
            if (busy) {
                busy = false;
                busyText = '';
                lastRenderSig = null;
            }
        }
    };

    render();
    attachParentWatchers();

    pageWidget.connect('map', syncActive);
    pageWidget.connect('unmap', syncActive);
    if (pageWidget.get_mapped()) syncActive();

    ctx.onTeardown(() => {
        destroyed = true;
        stopPoll();
        clearCopyTimers();
        runner.cancelActive();
        if (watchedStack && watchedStackSig) {
            watchedStack.disconnect(watchedStackSig);
            watchedStack = null;
            watchedStackSig = 0;
        }
        if (watchedWin) {
            if (watchedWinMapSig) watchedWin.disconnect(watchedWinMapSig);
            if (watchedWinUnmapSig) watchedWin.disconnect(watchedWinUnmapSig);
            watchedWin = null;
            watchedWinMapSig = 0;
            watchedWinUnmapSig = 0;
        }
    });

    return holder;
}
