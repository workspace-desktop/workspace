// What a widget may reach on the web. Pure: node and gjs both load this file.

/** An address split into its parts, or null. Only http and https, never with a sign-in. */
export function splitUrl(url) {
    if (typeof url !== 'string' || url.length > 4096 || /[\s\\\x00-\x1f\x7f]/.test(url)) return null;
    const m = /^(https?):\/\/([^/?#]+)([/?#].*)?$/i.exec(url);
    if (!m || m[2].includes('@')) return null;
    const at = /^(\[[0-9a-fA-F:.]+\]|[^:[\]]+)(?::(\d{1,5}))?$/.exec(m[2]);
    if (!at) return null;
    const scheme = m[1].toLowerCase();
    const port = at[2] ? Number(at[2]) : scheme === 'https' ? 443 : 80;
    if (port < 1 || port > 65535) return null;
    const host = at[1].toLowerCase();
    if (!validHost(host)) return null;
    return { scheme, host, port };
}

/** A host name, an IPv4 address or a bracketed IPv6 address. No wildcards. */
function validHost(host) {
    if (typeof host !== 'string' || host.length > 253) return false;
    if (/^\[[0-9a-f:.]+\]$/i.test(host)) return true;
    return host.split('.').every((p) => /^[a-z0-9_](?:[a-z0-9_-]{0,61}[a-z0-9_])?$/i.test(p));
}

/** "host" or "host:port" from widget.json as { host, port } (port null: the usual one), or null. */
export function splitHost(text) {
    const m = /^(\[[0-9a-fA-F:.]+\]|[^:/[\]]+)(?::(\d{1,5}))?$/.exec(typeof text === 'string' ? text : '');
    if (!m || !validHost(m[1])) return null;
    const port = m[2] ? Number(m[2]) : null;
    return port === null || (port > 0 && port < 65536) ? { host: m[1].toLowerCase(), port } : null;
}

const octets = (a) => a.split('.').map(Number);

/**
 * "public", "local" (this computer or the local network) or "never" (no web
 * server has it) for a numeric address. Anything unknown is "never".
 */
export function addressClass(addr) {
    let a = String(addr).toLowerCase().replace(/^\[|\]$/g, '').replace(/%.*$/, '');
    if (a.includes(':')) {
        const words = ipv6Words(a);
        if (!words) return 'never';
        const [w0, w1] = words;
        // IPv4 inside IPv6: mapped, NAT64 and 6to4 reach the IPv4 address.
        const v4 = (hi, lo) => `${hi >> 8}.${hi & 255}.${lo >> 8}.${lo & 255}`;
        if (words.slice(0, 5).every((w) => w === 0) && words[5] === 0xffff) return addressClass(v4(words[6], words[7]));
        if (w0 === 0x64 && w1 === 0xff9b) {
            // A network of its own has 64:ff9b:1::/48, and only it knows where the IPv4 address stands.
            if (words[2] === 1) return 'local';
            return words.slice(2, 6).every((w) => w === 0) && addressClass(v4(words[6], words[7])) === 'public' ? 'public' : 'never';
        }
        if (w0 === 0x2002) return addressClass(v4(w1, words[2])) === 'public' ? 'public' : 'never';
        if (words.slice(0, 7).every((w) => w === 0)) return words[7] === 1 ? 'local' : 'never';
        if ((w0 & 0xfe00) === 0xfc00 || (w0 & 0xffc0) === 0xfe80) return 'local';
        if ((w0 & 0xe000) !== 0x2000) return 'never';
        if (w0 === 0x2001 && (w1 === 0xdb8 || w1 < 0x200)) return 'never';
        return 'public';
    }
    if (!/^(?:(?:0|[1-9]\d{0,2})\.){3}(?:0|[1-9]\d{0,2})$/.test(a)) return 'never';
    const [p, q, r] = octets(a);
    if (octets(a).some((n) => n > 255)) return 'never';
    if (p === 127 || p === 10 || (p === 172 && q >= 16 && q < 32) || (p === 192 && q === 168)
        || (p === 169 && q === 254) || (p === 100 && q >= 64 && q < 128)) return 'local';
    if (p === 0 || p >= 224 || (p === 198 && (q === 18 || q === 19)) || (p === 192 && q === 0 && (r === 0 || r === 2))
        || (p === 198 && q === 51 && r === 100) || (p === 203 && q === 0 && r === 113)) return 'never';
    return 'public';
}

function ipv6Words(a) {
    const tail = /^(.*:)(\d+)\.(\d+)\.(\d+)\.(\d+)$/.exec(a);
    if (tail) {
        const [x, y, z, w] = tail.slice(2).map(Number);
        if ([x, y, z, w].some((n) => n > 255)) return null;
        a = `${tail[1]}${((x << 8) | y).toString(16)}:${((z << 8) | w).toString(16)}`;
    }
    const halves = a.split('::');
    if (halves.length > 2) return null;
    const part = (s) => (s === '' ? [] : s.split(':'));
    const head = part(halves[0]);
    const end = halves.length === 2 ? part(halves[1]) : [];
    const fill = 8 - head.length - end.length;
    if (halves.length === 2 ? fill < 1 : fill !== 0) return null;
    const all = [...head, ...Array(halves.length === 2 ? fill : 0).fill('0'), ...end];
    return all.every((w) => /^[0-9a-f]{1,4}$/.test(w)) ? all.map((w) => parseInt(w, 16)) : null;
}

const READ_METHODS = ['GET', 'HEAD'];
const WRITE_METHODS = ['POST', 'PUT', 'PATCH', 'DELETE'];

/**
 * May this request go out? `web` is the resolved list from manifest.js
 * `webHosts()`: { host, port, write, local, named }. Returns { entry } or { error }.
 */
export function checkRequest(url, method, web, byUser) {
    const u = splitUrl(url);
    if (!u) return { error: `"${String(url).slice(0, 120)}" is not a web address a widget can use` };
    const entry = web.find((w) => w.host === u.host && (w.port ?? (u.scheme === 'https' ? 443 : w.local ? 80 : 443)) === u.port);
    if (!entry) {
        const named = u.port === 443 || u.port === 80 ? u.host : `${u.host}:${u.port}`;
        return { error: `${named} is not in permissions.web of widget.json` };
    }
    if (u.scheme !== 'https' && !entry.local) return { error: `${u.host} must use https` };
    if (WRITE_METHODS.includes(method)) {
        if (!entry.write) return { error: `${method} to ${u.host} needs "write": true for that host in permissions.web` };
        if (!byUser) return { error: `${method} is only allowed after a click, not in a refresh` };
    } else if (!READ_METHODS.includes(method)) {
        return { error: `${String(method).slice(0, 20)} is not a method a widget can use` };
    }
    return { entry, url: u };
}

/** May the connection stay open, now that its numeric address is known? */
export function checkAddress(addr, entry, scheme) {
    const kind = addressClass(addr);
    if (kind === 'public') {
        if (entry.local && entry.named) return `${entry.host} is on the internet, and the widget asked for it only in your own network`;
        return scheme === 'https' ? null : `${entry.host} is on the internet, so it must use https`;
    }
    if (kind === 'local' && entry.local) return null;
    return kind === 'local'
        ? `${entry.host} is in your own network, and the widget did not ask for that`
        : `${entry.host} has an address that no web server uses`;
}
