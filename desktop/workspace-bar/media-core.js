// Shared MPRIS2 media model, sandbox-checked album art loader, and GTK media
// card builder. Used by both system-control@workspace (Quick Settings) and
// media@workspace (bar media control + popover).

import { currentAccentName, desktopAppIconWith, onAccentChange } from '../workspace-theme/accent.js';
import { Lru as LruCache } from './dash-model.js';

const PROPS_IFACE = 'org.freedesktop.DBus.Properties';
const PROBE_RETRY_MS = [1000, 2000, 4000, 8000];

function sectionHeading(ctx, text) {
    const l = new ctx.Gtk.Label({ label: text, xalign: 0 });
    l.add_css_class('dim-label');
    return l;
}

function section(ctx) {
    return new ctx.Gtk.Box({ orientation: ctx.Gtk.Orientation.VERTICAL, spacing: 6, visible: false });
}

// --- media: MPRIS2 players ------------------------------------------------------
//
// One card per player: artwork, title, artist, app name, a seek bar and the
// transport buttons. Every value comes from an arbitrary session app, so each
// one is type checked before use and a wrong type falls back to a default.

export const MPRIS_PREFIX = 'org.mpris.MediaPlayer2.';
export const MPRIS_NS = 'org.mpris.MediaPlayer2'; // arg0 namespace match (NO trailing dot)
export const MPRIS_PATH = '/org/mpris/MediaPlayer2';
export const ROOT_IFACE = 'org.mpris.MediaPlayer2';
export const PLAYER_IFACE = 'org.mpris.MediaPlayer2.Player';
export const NO_TRACK = '/org/mpris/MediaPlayer2/TrackList/NoTrack';
export const MPRIS_CALL_MS = 5000;

// Any app can own any number of org.mpris names. Past MAX_PLAYERS the rest wait
// for a free slot, so a flood of names cannot grow the panel or the proxy count.
export const MAX_PLAYERS = 8;
const MAX_WAITING = 64;
const NAME_COALESCE_MS = 50;
// Labels ellipsize, but a megabyte title would still cost a full Pango layout.
const MAX_TEXT_CHARS = 300;
// A track longer than this (about 115 days) is a broken length, not a track.
const MAX_LENGTH_US = 1e13;

// Artwork. ART_SIZE is the thumbnail side in logical pixels; the decode is
// ART_SIZE times the scale factor, cropped square.
const ART_SIZE = 56;
export const ART_MAX_BYTES = 5 * 1024 * 1024;
// A 5 MB PNG can describe a gigapixel image. Headers past this are refused.
// gdk-pixbuf with glycin decodes the whole image before it scales, so this also
// bounds the decode buffer: 36 MB at 4 bytes per pixel. Bought album art is
// often 3000 x 3000.
export const ART_MAX_PIXELS = 3000 * 3000;
// Once the decodes since the last collection pass this many pixels, the JS GC
// runs (see decodeQueued).
const ART_GC_BUDGET_PIXELS = 8 * 1000 * 1000;
const ART_DEADLINE_MS = 15000;
const ART_MAX_REDIRECTS = 5;
const ART_REDIRECTS = [301, 302, 303, 307, 308];
// File reads that may run at once. A FIFO pins its slot (see readFileGated).
const ART_FILE_SLOTS = 2;
// Decodes that may still run past their deadline before no new one starts.
const ART_OVERDUE_DECODES = 1;
const ART_CACHE_ENTRIES = 6;
const MAX_URL_CHARS = 4096;
const ART_USER_AGENT = 'Workspace-shell';
// How far into a JPEG the strict marker walk looks for the first frame header.
const JPEG_SCAN_BYTES = 64 * 1024;
// At most this many artist names are read from xesam:artist.
const MAX_ARTISTS = 16;
// A /proc/<pid>/cgroup bigger than this is not read.
const CGROUP_MAX_BYTES = 16384;
const DESKTOP_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,200}$/;
export const DESKTOP_INFO_CACHE_ENTRIES = 64;
const desktopInfoCaches = new WeakMap();

// "1:05", "12:00" or "1:02:03" for a time in microseconds. Anything that is
// not a finite number above zero gives "0:00".
export function fmtMediaTime(us) {
    const n = Number(us);
    const s = Number.isFinite(n) && n > 0 ? Math.floor(n / 1e6) : 0;
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const ss = String(s % 60).padStart(2, '0');
    return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}

// 'file', 'http' (for http and https) or null. Every other scheme is refused,
// and so are URLs with user info (no credentials leave the bar) or controls.
// A file URL must name a local absolute path.
export function artUrlScheme(url) {
    if (typeof url !== 'string' || url.length === 0 || url.length > MAX_URL_CHARS) return null;
    if (/[\x00-\x20\x7f]/.test(url)) return null;
    const m = /^([A-Za-z][A-Za-z0-9+.-]*):\/\/([^/?#]*)(.*)$/.exec(url);
    if (!m || m[2].includes('@')) return null;
    const scheme = m[1].toLowerCase();
    if (scheme === 'file')
        return (m[2] === '' || m[2].toLowerCase() === 'localhost') && m[3].startsWith('/') ? 'file' : null;
    if (scheme === 'http' || scheme === 'https') return m[2] !== '' ? 'http' : null;
    return null;
}

// The URL a redirect from `url` leads to, or null: it passes the same check as the
// first URL, and https never goes back to http.
export function artRedirect(GLib, url, location) {
    if (!location) return null;
    try {
        const next = GLib.Uri.resolve_relative(url, location, GLib.UriFlags.ENCODED);
        if (artUrlScheme(next) !== 'http') return null;
        return /^https:/i.test(url) && !/^https:/i.test(next) ? null : next;
    } catch (e) {
        return null;
    }
}

// 'blocked', 'local' or 'public' for an IP address string. Blocked: unspecified,
// link-local, multicast, and other addresses no art server has (0.0.0.0/8,
// 240.0.0.0/4, the rest of ::/96). Local: loopback, RFC 1918, 100.64.0.0/10,
// fc00::/7 and fec0::/10. IPv4 inside IPv6 (::ffff:0:0/96, 64:ff9b::/96) is
// judged as IPv4. Anything that does not parse is blocked.
export function artAddressClass(addr) {
    if (typeof addr !== 'string' || addr.length > 64) return 'blocked';
    const v4 = parseIPv4(addr);
    if (v4) return ipv4Class(v4);
    const b = parseIPv6(addr);
    if (!b) return 'blocked';
    const zero = (from, to) => b.slice(from, to).every((x) => x === 0);
    if (zero(0, 10) && b[10] === 0xff && b[11] === 0xff) return ipv4Class(b.slice(12));
    if (b[0] === 0 && b[1] === 0x64 && b[2] === 0xff && b[3] === 0x9b && zero(4, 12)) return ipv4Class(b.slice(12));
    if (zero(0, 12)) return zero(12, 15) && b[15] === 1 ? 'local' : 'blocked';
    if (b[0] === 0xff) return 'blocked';
    if (b[0] === 0xfe && (b[1] & 0xc0) === 0x80) return 'blocked';
    if (b[0] === 0xfe && (b[1] & 0xc0) === 0xc0) return 'local';
    if ((b[0] & 0xfe) === 0xfc) return 'local';
    return 'public';
}

function ipv4Class([a, b]) {
    if (a === 0 || a >= 224 || (a === 169 && b === 254)) return 'blocked';
    if (a === 127 || a === 10 || (a === 172 && b >= 16 && b < 32) || (a === 192 && b === 168) ||
        (a === 100 && b >= 64 && b < 128))
        return 'local';
    return 'public';
}

// Four bytes for a dotted quad, or null.
// A part with a leading zero is refused: glibc reads "010" as octal.
const IPV4_RE = /^(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,2})$/;
function parseIPv4(s) {
    const m = IPV4_RE.exec(s);
    if (!m) return null;
    const b = m.slice(1).map(Number);
    return b.every((n) => n <= 255) ? b : null;
}

// Sixteen bytes for an IPv6 address (a zone id after % is dropped), or null.
function parseIPv6(s) {
    let str = s.toLowerCase().replace(/%.*$/, '');
    const last = str.lastIndexOf(':');
    if (last < 0) return null;
    if (str.includes('.', last)) {
        const v4 = parseIPv4(str.slice(last + 1));
        if (!v4) return null;
        str = `${str.slice(0, last + 1)}${((v4[0] << 8) | v4[1]).toString(16)}:${((v4[2] << 8) | v4[3]).toString(16)}`;
    }
    const halves = str.split('::');
    if (halves.length > 2) return null;
    const groups = (h) => (h === '' ? [] : h.split(':'));
    const head = groups(halves[0]);
    const tail = halves.length === 2 ? groups(halves[1]) : [];
    const fill = 8 - head.length - tail.length;
    if (halves.length === 1 ? fill !== 0 : fill < 1) return null;
    const all = [...head, ...new Array(halves.length === 2 ? fill : 0).fill('0'), ...tail];
    if (!all.every((g) => /^[0-9a-f]{1,4}$/.test(g))) return null;
    const out = [];
    for (const g of all) {
        const n = parseInt(g, 16);
        out.push(n >> 8, n & 0xff);
    }
    return out;
}

// True when the host of an http(s) URL names this machine or the local network:
// a loopback or private address (see artAddressClass), localhost, a name of one
// label, or a name under .localhost, .local, .lan, .home.arpa or .internal. Art
// from such a URL may come from a LAN server. Art from any other URL may not
// reach a loopback or private address, by redirect or by DNS.
export function artUrlHostIsLocal(url) {
    const m = /^[A-Za-z][A-Za-z0-9+.-]*:\/\/([^/?#]*)/.exec(typeof url === 'string' ? url : '');
    if (!m) return false;
    const v6 = /^\[([^\]]*)\]/.exec(m[1]);
    const host = (v6 ? v6[1] : m[1].replace(/:\d*$/, '')).toLowerCase().replace(/\.$/, '');
    if (v6 || /^[\d.]+$/.test(host)) return artAddressClass(host) === 'local';
    if (!/^[a-z0-9_-]+(\.[a-z0-9_-]+)*$/.test(host)) return false;
    return !host.includes('.') || /(^|\.)(localhost|local|lan|home\.arpa|internal)$/.test(host);
}

// True when a /proc/<pid>/cgroup text puts the process in a snap unit
// (snap.<name>.<app>...). The text after the second colon of a line is a path,
// so every unit name in it follows a slash.
export function cgroupIsSnap(text) {
    return /\/snap\.[^/\n]/.test(text);
}

// True when the cgroup text puts the process in a Flatpak app unit
// (app-flatpak-<id>-<n>.scope), the rule workspace-core's authz uses too. This also
// catches an xdg-dbus-proxy that a Flatpak runs for its bus connection: that is
// the PID the bus reports, and it can run outside the app's own sandbox.
export function cgroupIsFlatpak(text) {
    return /\/app-flatpak-[^/\n]/.test(text);
}

// Whether the bar may fetch http(s) art for a player, from what the sandbox
// check read (null for a read that failed): the player's PID before and after
// the file reads, the id of its root directory and of the bar's own, the
// targets of its /proc/<pid>/ns/mnt and ns/net links and of the bar's own
// (a player with no network of its own must not borrow the bar's), whether
// /.flatpak-info exists in its root ('present', 'absent' or null), and its
// cgroup text. Only a complete set of reads that shows no sandbox says yes.
// A sandboxed app with no network permission could otherwise make the bar
// send a GET to any URL it likes.
export function webArtAllowed({ pid, pidAfter, root, ownRoot, mntNs, ownMntNs, netNs, ownNetNs, flatpakInfo, cgroup }) {
    if (!Number.isInteger(pid) || pid <= 0 || pidAfter !== pid) return false;
    if (typeof root !== 'string' || root === '' || root !== ownRoot) return false;
    if (typeof mntNs !== 'string' || mntNs === '' || mntNs !== ownMntNs) return false;
    if (typeof netNs !== 'string' || netNs === '' || netNs !== ownNetNs) return false;
    if (flatpakInfo !== 'absent') return false;
    return typeof cgroup === 'string' && !cgroupIsSnap(cgroup) && !cgroupIsFlatpak(cgroup);
}

// playerctld relays the metadata of other players from a host process, so a
// sandboxed player's URL would pass its check.
const MPRIS_RELAY = 'org.mpris.MediaPlayer2.playerctld';

// The art URL a card may load for player p: file art always, http(s) art only
// once the sandbox check said yes for this player, and never through a relay.
export function mediaArtUrl(p) {
    const scheme = artUrlScheme(p.artUrl);
    if (scheme === 'file') return p.artUrl;
    const relay = p.busName === MPRIS_RELAY || (typeof p.busName === 'string' && p.busName.startsWith(`${MPRIS_RELAY}.`));
    return scheme === 'http' && p.webArt === true && !relay ? p.artUrl : '';
}

// Playing players first, then paused ones, then the rest, each group in the
// order the players appeared. Takes and returns { status, seq } objects.
export function orderPlayers(players) {
    const rank = (s) => (s === 'Playing' ? 0 : s === 'Paused' ? 1 : 2);
    return [...players].sort((a, b) => rank(a.status) - rank(b.status) || a.seq - b.seq);
}

// Hide a stopped player with no metadata or play action.
export function playerHasContent({ canPlay, status, hasMetadata }) {
    return canPlay !== false || status !== 'Stopped' || !!hasMetadata;
}

// The position at `now` (microseconds, monotonic) for a position `pos` read at
// `at`, moving at `rate` while playing (a negative rate plays backwards),
// clamped to zero and to the track length when known.
export function extrapolatePosition({ pos, at, rate, playing, length }, now) {
    let p = Number.isFinite(pos) && pos > 0 ? pos : 0;
    if (playing && Number.isFinite(rate) && rate !== 0 && now > at) p = Math.max(0, p + (now - at) * rate);
    return length > 0 ? Math.min(p, length) : p;
}

// { format, width, height } from a PNG, JPEG, GIF or WebP header, or null for
// anything else. SVG and other formats are refused before any decoder sees them.
export function sniffImageSize(b) {
    if (!(b instanceof Uint8Array) || b.length < 10) return null;
    const be16 = (i) => (b[i] << 8) | b[i + 1];
    const le16 = (i) => b[i] | (b[i + 1] << 8);
    const le24 = (i) => b[i] | (b[i + 1] << 8) | (b[i + 2] << 16);
    const be32 = (i) => b[i] * 0x1000000 + ((b[i + 1] << 16) | (b[i + 2] << 8) | b[i + 3]);
    const tag = (i) => String.fromCharCode(b[i], b[i + 1], b[i + 2], b[i + 3]);
    const out = (format, width, height) => (width > 0 && height > 0 ? { format, width, height } : null);

    if (b.length >= 24 && b[0] === 0x89 && tag(1) === 'PNG\r' && b[5] === 0x0a && b[6] === 0x1a && b[7] === 0x0a)
        return tag(12) === 'IHDR' ? out('png', be32(16), be32(20)) : null;
    if (tag(0) === 'GIF8' && (b[4] === 0x37 || b[4] === 0x39) && b[5] === 0x61)
        return out('gif', le16(6), le16(8));
    if (b[0] === 0xff && b[1] === 0xd8) {
        // Start of frame: every 0xC0..0xCF except DHT (C4), JPG (C8) and DAC (CC).
        const isSof = (m) => m >= 0xc0 && m <= 0xcf && m !== 0xc4 && m !== 0xc8 && m !== 0xcc;
        // [width, height] of a frame header at i that a decoder would accept
        // (a length that matches the component count, inside the buffer), or null.
        const frame = (i) => {
            if (i + 10 > b.length) return null;
            const len = be16(i + 2);
            const nf = b[i + 9];
            if (nf < 1 || len !== 8 + 3 * nf || i + 2 + len > b.length || b[i + 4] < 1 || b[i + 4] > 16) return null;
            const w = be16(i + 7);
            const h = be16(i + 5);
            return w > 0 && h > 0 ? [w, h] : null;
        };
        // A strict walk to the first frame header. libjpeg skips junk between
        // markers (FF 00 among it), so a file could hide its real frame header
        // behind a fake one; anything but well formed segments is refused. The
        // first frame header sits well inside the first 64 KiB of a real file,
        // and a fill-byte flood stops there.
        const end = Math.min(b.length, JPEG_SCAN_BYTES);
        let i = 2;
        let first = null;
        while (i + 3 < end) {
            if (b[i] !== 0xff) return null;
            const m = b[i + 1];
            if (m === 0xff) {
                i += 1; // fill byte
                continue;
            }
            // Junk, TEM, RSTn, a second SOI, image end or scan data before a frame header.
            if (m === 0x00 || m === 0x01 || (m >= 0xd0 && m <= 0xda)) return null;
            const len = be16(i + 2);
            if (len < 2 || i + 2 + len > b.length) return null;
            if (isSof(m)) {
                first = frame(i);
                break;
            }
            i += 2 + len;
        }
        if (!first) return null;
        // Decoders differ in which frame header they use, so every one in the
        // file counts and the largest is the size. The scan is bounded by
        // ART_MAX_BYTES, the most any load reads. A plain loop: indexOf(0xff)
        // costs a call per FF and took 90 to 130 ms on 5 MB of FF 00 pairs,
        // this loop at most about 15 ms on every pattern measured in gjs.
        let [w, h] = first;
        const stop = Math.min(b.length, ART_MAX_BYTES) - 9;
        for (let j = i + 2; j < stop; j++) {
            if (b[j] !== 0xff) continue;
            const m = b[j + 1];
            if (m < 0xc0 || m > 0xcf || m === 0xc4 || m === 0xc8 || m === 0xcc) continue;
            // frame(j), inline: a call per candidate doubled the worst case in gjs.
            const nf = b[j + 9];
            if (nf < 1 || b[j + 2] !== (8 + 3 * nf) >> 8 || b[j + 3] !== ((8 + 3 * nf) & 0xff)) continue;
            if (b[j + 4] < 1 || b[j + 4] > 16 || j + 10 + 3 * nf > b.length) continue;
            const fw = (b[j + 7] << 8) | b[j + 8];
            const fh = (b[j + 5] << 8) | b[j + 6];
            if (fw * fh > w * h) {
                w = fw;
                h = fh;
            }
        }
        return out('jpeg', w, h);
    }
    if (b.length >= 30 && tag(0) === 'RIFF' && tag(8) === 'WEBP') {
        const kind = tag(12);
        if (kind === 'VP8 ') return out('webp', le16(26) & 0x3fff, le16(28) & 0x3fff);
        if (kind === 'VP8L') {
            if (b[20] !== 0x2f) return null;
            const bits = (b[21] | (b[22] << 8) | (b[23] << 16) | (b[24] << 24)) >>> 0;
            return out('webp', (bits & 0x3fff) + 1, ((bits >>> 14) & 0x3fff) + 1);
        }
        if (kind === 'VP8X') return out('webp', le24(24) + 1, le24(27) + 1);
    }
    return null;
}

// The decode size for a w x h image shown in a `target` pixel square: the short
// side becomes `target` and the square crops the rest. Never scales up.
export function artDecodeSize(w, h, target) {
    const s = Math.min(1, target / Math.min(w, h));
    return [Math.max(1, Math.round(w * s)), Math.max(1, Math.round(h * s))];
}

// One line of label text: a string, trimmed, without line breaks, and capped.
// The string is cut before it is cleaned, so a huge one costs no more than a
// short one; the slack leaves room for whitespace the cleaning drops.
export function clampText(s) {
    if (typeof s !== 'string') return '';
    let t = s.slice(0, MAX_TEXT_CHARS * 2).replace(/[\r\n\t]+/g, ' ').trim();
    if (t.length > MAX_TEXT_CHARS) t = t.slice(0, MAX_TEXT_CHARS);
    if (/[\uD800-\uDBFF]$/.test(t)) t = t.slice(0, -1); // half a surrogate pair
    return t;
}

const NUMERIC_TYPES = new Set(['x', 't', 'i', 'u', 'n', 'q', 'd']);
export function variantNumber(v) {
    if (!v || !NUMERIC_TYPES.has(v.get_type_string())) return null;
    let n = v.unpack();
    if (typeof n === 'bigint') n = Number(n);
    return typeof n === 'number' && Number.isFinite(n) ? n : null;
}

// The Player interface properties from a proxy's cache. A missing or mistyped
// value takes a default: controls on (the old panel always showed them),
// seeking off.
export function readPlayerPropsFromLookup(GLib, lookup) {
    const get = (name, type) => {
        const v = lookup(name);
        return v && v.get_type_string() === type ? v : null;
    };
    const bool = (name, dflt) => {
        const v = get(name, 'b');
        return v ? v.get_boolean() : dflt;
    };
    const st = get('PlaybackStatus', 's')?.get_string()[0];
    const rate = variantNumber(lookup('Rate'));
    const meta = get('Metadata', 'a{sv}');
    const field = (key) => meta?.lookup_value(key, null) ?? null;
    const text = (key) => {
        const v = field(key);
        return v && v.get_type_string() === 's' ? clampText(v.get_string()[0]) : '';
    };
    let artists = '';
    const a = field('xesam:artist');
    if (a?.get_type_string() === 'as') {
        // Only the first MAX_ARTISTS names are unpacked, however long the list.
        const names = [];
        for (let i = 0; i < Math.min(a.n_children(), MAX_ARTISTS); i++) names.push(clampText(a.get_child_value(i).get_string()[0]));
        artists = clampText(names.filter(Boolean).join(', '));
    }
    else if (a?.get_type_string() === 's') artists = clampText(a.get_string()[0]);
    let trackId = null;
    const tv = field('mpris:trackid');
    const tid = tv && (tv.get_type_string() === 'o' || tv.get_type_string() === 's') ? tv.get_string()[0] : null;
    if (tid && tid !== NO_TRACK && GLib.Variant.is_object_path(tid)) trackId = tid;
    const len = variantNumber(field('mpris:length'));
    const art = field('mpris:artUrl');
    const artUrl = art?.get_type_string() === 's' ? art.get_string()[0] : '';
    const canControl = bool('CanControl', true);
    return {
        status: st === 'Playing' || st === 'Paused' ? st : 'Stopped',
        hasMetadata: (meta?.n_children() ?? 0) > (tid === NO_TRACK ? 1 : 0),
        // MPRIS allows a negative Rate for players that play backwards.
        rate: rate !== null && rate >= -64 && rate <= 64 ? rate : 1,
        title: text('xesam:title'),
        artists,
        trackId,
        length: len !== null && len > 0 && len < MAX_LENGTH_US ? Math.round(len) : 0,
        artUrl: artUrlScheme(artUrl) ? artUrl : '',
        canControl,
        canPlay: canControl && bool('CanPlay', !!(st || meta)),
        canPause: canControl && bool('CanPause', true),
        canGoNext: canControl && bool('CanGoNext', true),
        canGoPrevious: canControl && bool('CanGoPrevious', true),
        canSeek: canControl && bool('CanSeek', false),
    };
}

function readPlayerProps(GLib, proxy) {
    return readPlayerPropsFromLookup(GLib, (name) => proxy.get_cached_property(name));
}

// A Promise for one Gio async call: start(cb) begins it, and cb(finish) makes
// the callback that resolves with finish(source, result) or rejects with its error.
const gioAsync = (start) => new Promise((resolve, reject) => {
    try {
        start((finish) => (src, res) => {
            try {
                resolve(finish(src, res));
            } catch (e) {
                reject(e);
            }
        });
    } catch (e) {
        reject(e);
    }
});

function busConnectionPid({ Gio, GLib }, life, unique) {
    return gioAsync((cb) => Gio.DBus.session.call('org.freedesktop.DBus', '/org/freedesktop/DBus',
        'org.freedesktop.DBus', 'GetConnectionUnixProcessID', new GLib.Variant('(s)', [unique]),
        new GLib.VariantType('(u)'), Gio.DBusCallFlags.NONE, MPRIS_CALL_MS, life.cancel,
        cb((c, r) => c.call_finish(r).get_child_value(0).get_uint32())));
}

// Returns check(uniqueName), a Promise of true when the process behind that bus
// connection is not in a Flatpak or Snap sandbox (see webArtAllowed), false
// when it is or when any read fails. Everything is async and runs once per
// player. The PID is asked for again after the /proc reads: an answer that
// still matches means the connection was alive after the reads, so the PID had
// not been given to another process. One race is left: a process that hands its
// bus socket to a child and exits, after which a host process gets its PID.
// That is accepted. `procDir` exists for the tests.
export function sandboxCheck(ctx, life, procDir = '/proc') {
    const { Gio, GLib } = ctx;
    const quiet = (pr) => pr.catch(() => null);
    const pidOf = (unique) => busConnectionPid(ctx, life, unique);
    const query = (path, attr, flags = Gio.FileQueryInfoFlags.NONE) => gioAsync((cb) => Gio.File.new_for_path(path)
        .query_info_async(attr, flags, GLib.PRIORITY_LOW, life.cancel, cb((f, r) => f.query_info_finish(r))));
    const rootId = (path) => quiet(query(path, 'id::file').then((i) => i.get_attribute_string('id::file')));
    const nsLink = (path) => quiet(query(path, 'standard::symlink-target', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS)
        .then((i) => i.get_symlink_target()));
    const flatpakInfo = (path) => query(path, 'standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS)
        .then(() => 'present', (e) => (e?.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND) ? 'absent' : null));
    const readSmall = async (path) => {
        const stream = await gioAsync((cb) => Gio.File.new_for_path(path).read_async(GLib.PRIORITY_LOW, life.cancel,
            cb((f, r) => f.read_finish(r))));
        try {
            const parts = [];
            let total = 0;
            for (;;) {
                const b = await gioAsync((cb) => stream.read_bytes_async(4096, GLib.PRIORITY_LOW, life.cancel,
                    cb((s, r) => s.read_bytes_finish(r))));
                if (b.get_size() === 0) break;
                total += b.get_size();
                if (total > CGROUP_MAX_BYTES) return null;
                parts.push(b.toArray());
            }
            const out = new Uint8Array(total);
            let o = 0;
            for (const part of parts) {
                out.set(part, o);
                o += part.length;
            }
            return new TextDecoder().decode(out);
        } finally {
            try {
                stream.close_async(GLib.PRIORITY_LOW, null, (s, r) => {
                    try {
                        s.close_finish(r);
                    } catch (e) { /* already closed */ }
                });
            } catch (e) { /* already closed */ }
        }
    };
    let ownRoot = null; // the bar's own root id, kept once read
    let ownMnt = null; // the bar's own mount namespace, kept once read
    let ownNet = null; // the bar's own network namespace, kept once read
    return async (unique) => {
        if (!unique) return false;
        const pid = await quiet(pidOf(unique));
        if (!life.alive() || !Number.isInteger(pid) || pid <= 0) return false;
        const dir = `${procDir}/${pid}`;
        const [own, ownNs, ownNetNs, root, ns, netNs, fp, cgroup] = await Promise.all([
            ownRoot ?? rootId(`${procDir}/self/root`),
            ownMnt ?? nsLink(`${procDir}/self/ns/mnt`),
            ownNet ?? nsLink(`${procDir}/self/ns/net`),
            rootId(`${dir}/root`),
            nsLink(`${dir}/ns/mnt`),
            nsLink(`${dir}/ns/net`),
            flatpakInfo(`${dir}/root/.flatpak-info`),
            quiet(readSmall(`${dir}/cgroup`)),
        ]);
        if (own) ownRoot = own;
        if (ownNs) ownMnt = ownNs;
        if (ownNetNs) ownNet = ownNetNs;
        if (!life.alive()) return false;
        const pidAfter = await quiet(pidOf(unique));
        return webArtAllowed({ pid, pidAfter, root, ownRoot: own, mntNs: ns, ownMntNs: ownNs, netNs, ownNetNs,
            flatpakInfo: fp, cgroup });
    };
}

// Tracks the session's MPRIS players and calls on.added(p), on.changed(p) and
// on.removed(p) with one handle per player. A handle carries the type checked
// state (see readPlayerProps, plus identity, desktopEntry and canRaise from the
// root interface) and the actions call, activate, raise, seekTo and refreshPosition.
//
// Each player costs one Gio.DBusProxy on the Player interface. The root
// interface is read with GetAll, so it adds no match rule. Handlers are
// connected directly and disconnected when the player leaves: ctx.connect
// would keep the proxy and its match rules until the next reload.
//
// MPRIS does not signal Position. p.position() extrapolates from the last read
// and the rate; refreshPosition() reads it again. The view calls that when the
// panel opens; a Seeked signal sets it directly.
//
// p.webArt says whether http(s) art may be fetched for the player: null while
// sandboxCheck runs, then true or false for as long as the player stays.
export function watchMpris(ctx, life, on, { procDir = '/proc', retryDelays = PROBE_RETRY_MS } = {}) {
    const { Gio, GLib } = ctx;
    const conn = Gio.DBus.session;
    const notSandboxed = sandboxCheck(ctx, life, procDir);
    const players = new Map(); // busName -> handle
    const pending = new Map(); // busName -> token while its proxy is being made
    const waiting = new Set(); // names past MAX_PLAYERS, oldest first
    const queued = new Set(); // NameOwnerChanged additions waiting out a burst
    let queueId = 0;
    let seq = 0;
    const now = () => GLib.get_monotonic_time();
    const safe = (fn, what) => {
        try {
            fn();
        } catch (e) {
            ctx.logError(e, `[system-control] MPRIS ${what}`);
        }
    };
    const timingChanged = (a, b) => a.status !== b.status || a.rate !== b.rate;
    // A new trackid or title is a new track. A length alone can arrive late for the same one.
    const trackChanged = (a, b) => a.trackId !== b.trackId || a.title !== b.title;

    const makeHandle = (busName, proxy) => {
        const hids = [];
        const owner = proxy.get_name_owner();
        let retryId = 0;
        let rootReady = false;
        let propsReady = !!proxy.get_cached_property_names()?.length;
        const stopRetry = () => {
            if (!retryId) return;
            GLib.source_remove(retryId);
            retryId = 0;
        };
        const p = {
            busName,
            seq: ++seq,
            gone: false,
            identity: '',
            desktopEntry: '',
            canRaise: false,
            webArt: null,
            ...readPlayerProps(GLib, proxy),
            pos: 0,
            at: now(),
            posKnown: false, // false until a Position read or a Seeked
            posGen: 0,
            posBusy: false,
            posAgain: false,
        };
        const setPos = (us, known = p.posKnown) => {
            p.pos = us;
            p.at = now();
            p.posKnown = known;
            p.posGen++;
        };
        p.position = (t = now()) =>
            extrapolatePosition({ pos: p.pos, at: p.at, rate: p.rate, playing: p.status === 'Playing', length: p.length }, t);
        p.refreshPosition = () => {
            if (p.gone) return;
            if (p.posBusy) {
                p.posAgain = true;
                return;
            }
            p.posBusy = true;
            const gen = p.posGen;
            conn.call(busName, MPRIS_PATH, PROPS_IFACE, 'Get', new GLib.Variant('(ss)', [PLAYER_IFACE, 'Position']),
                new GLib.VariantType('(v)'), Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, life.cancel, (c, res) => {
                    if (!life.alive() || p.gone) return;
                    p.posBusy = false;
                    let v = null;
                    try {
                        v = variantNumber(c.call_finish(res).get_child_value(0).get_variant());
                    } catch (e) {
                        v = null; // no Position (allowed) or the player left
                    }
                    // A Seeked or a status change since the request is newer than this answer.
                    if (v !== null && p.posGen === gen) {
                        setPos(Math.max(0, v), true);
                        safe(() => on.changed(p), 'position');
                    }
                    if (p.posAgain) {
                        p.posAgain = false;
                        p.refreshPosition();
                    }
                });
        };
        // `onError` runs when the call fails.
        p.call = (method, params = null, onError = null) => {
            if (p.gone) return;
            const failed = (e) => {
                ctx.logError(e, `MPRIS ${method}`);
                if (onError) safe(onError, method);
            };
            try {
                proxy.call(method, params, Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, life.cancel, (px, res) => {
                    if (!life.alive()) return;
                    try {
                        px.call_finish(res);
                    } catch (e) {
                        failed(e);
                    }
                });
            } catch (e) {
                failed(e);
            }
        };
        p.raise = () => {
            if (p.gone || !p.canRaise || !owner) return;
            conn.call(owner, MPRIS_PATH, ROOT_IFACE, 'Raise', null, null, Gio.DBusCallFlags.NO_AUTO_START,
                MPRIS_CALL_MS, life.cancel, (c, res) => {
                    if (!life.alive()) return;
                    try {
                        c.call_finish(res);
                    } catch (e) {
                        ctx.logError(e, 'MPRIS Raise');
                    }
                });
        };
        p.activate = async () => {
            if (p.gone || !owner) return;
            try {
                if (await focusPlayerWindow(ctx, life, p, owner)) return;
            } catch (e) { /* The compositor may not be available. */ }
            if (life.alive() && !p.gone) p.raise();
        };
        // SetPosition names the track, so a seek cannot land in the next one.
        // Without a usable trackid there is no seeking: a relative Seek could
        // move the next track. A failed seek reads Position again, unless a
        // newer seek, a Seeked or a track change came first.
        p.seekTo = (us) => {
            if (p.gone || !p.canSeek || !(p.length > 0) || !p.trackId || !Number.isFinite(us)) return;
            const target = Math.round(Math.min(Math.max(0, us), p.length));
            setPos(target, true);
            const gen = p.posGen;
            p.call('SetPosition', new GLib.Variant('(ox)', [p.trackId, target]), () => {
                if (!p.gone && p.posGen === gen) p.refreshPosition();
            });
        };

        const update = () => {
            if (p.gone) return;
            const wasWaiting = !propsReady && !!proxy.get_cached_property_names()?.length;
            if (wasWaiting) {
                propsReady = true;
                stopRetry();
                if (!rootReady && owner) readRoot();
            }
            const before = { status: p.status, rate: p.rate, trackId: p.trackId, title: p.title, length: p.length };
            const next = readPlayerProps(GLib, proxy);
            // Re-base at the moment of the change, so a pause stops the bar where it was.
            if (timingChanged(before, next)) setPos(p.position());
            Object.assign(p, next);
            if (trackChanged(before, next)) setPos(0, false);
            const reread = timingChanged(before, next) || trackChanged(before, next) || before.length !== next.length;
            if ((reread && life.isOpen()) || (wasWaiting && !p.posBusy)) p.refreshPosition();
            on.changed(p);
        };
        hids.push(proxy.connect('g-properties-changed', () => safe(update, 'update')));
        hids.push(proxy.connect('g-signal', (_px, _sender, name, params) => safe(() => {
            if (p.gone || name !== 'Seeked' || params?.get_type_string() !== '(x)') return;
            const v = variantNumber(params.get_child_value(0));
            if (v === null) return;
            setPos(Math.max(0, v), true);
            on.changed(p);
        }, 'Seeked')));
        p.dispose = () => {
            p.gone = true;
            stopRetry();
            for (const id of hids) {
                try {
                    proxy.disconnect(id);
                } catch (e) { /* already gone */ }
            }
            hids.length = 0;
        };

        // The root interface: the app name, its desktop file id and whether it can raise.
        const readRoot = () => conn.call(owner, MPRIS_PATH, PROPS_IFACE, 'GetAll', new GLib.Variant('(s)', [ROOT_IFACE]),
            new GLib.VariantType('(a{sv})'), Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, life.cancel, (c, res) => {
                if (!life.alive() || p.gone) return;
                let all = null;
                try {
                    all = c.call_finish(res).get_child_value(0);
                } catch (e) {
                    return; // no root interface: keep the defaults
                }
                safe(() => {
                    rootReady = all.n_children() > 0;
                    const str = (k) => clampText(all.lookup_value(k, new GLib.VariantType('s'))?.get_string()[0]);
                    p.identity = str('Identity');
                    p.desktopEntry = str('DesktopEntry');
                    p.canRaise = all.lookup_value('CanRaise', new GLib.VariantType('b'))?.get_boolean() ?? false;
                    on.changed(p);
                }, 'root properties');
            });
        // A name can appear before GetAll has any properties. Try again for a
        // few seconds so a player can become visible without a later signal.
        const retryProperties = (attempt) => {
            if (attempt >= retryDelays.length || propsReady) return;
            retryId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, retryDelays[attempt], () => {
                retryId = 0;
                if (!life.alive() || p.gone || propsReady) return GLib.SOURCE_REMOVE;
                conn.call(owner, MPRIS_PATH, PROPS_IFACE, 'GetAll', new GLib.Variant('(s)', [PLAYER_IFACE]),
                    new GLib.VariantType('(a{sv})'), Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, life.cancel, (c, res) => {
                        if (!life.alive() || p.gone || propsReady) return;
                        let props;
                        try {
                            [props] = c.call_finish(res).deepUnpack();
                        } catch (e) { /* the object may still be missing */ }
                        for (const [k, v] of Object.entries(props ?? {})) {
                            if (!proxy.get_cached_property(k)) proxy.set_cached_property(k, v);
                        }
                        if (!proxy.get_cached_property_names()?.length) {
                            retryProperties(attempt + 1);
                            return;
                        }
                        safe(update, 'initial properties');
                    });
                return GLib.SOURCE_REMOVE;
            });
        };
        if (owner) {
            readRoot();
            if (propsReady) p.refreshPosition();
            else retryProperties(0);
        }
        notSandboxed(owner).catch(() => false).then((yes) => {
            if (!life.alive() || p.gone) return;
            p.webArt = yes === true;
            safe(() => on.changed(p), 'sandbox check');
        });
        return p;
    };

    const promote = () => {
        for (const n of waiting) {
            if (players.size + pending.size >= MAX_PLAYERS) break;
            waiting.delete(n);
            add(n);
        }
    };
    const add = (busName) => {
        queued.delete(busName);
        if (players.has(busName) || pending.has(busName)) return;
        if (players.size + pending.size >= MAX_PLAYERS) {
            if (waiting.size < MAX_WAITING) waiting.add(busName);
            return;
        }
        // Its own Cancellable, so a name that leaves mid-creation stops the proxy too.
        const token = new Gio.Cancellable();
        const onReload = life.cancel.connect(() => token.cancel());
        pending.set(busName, token);
        Gio.DBusProxy.new(conn, Gio.DBusProxyFlags.DO_NOT_AUTO_START | Gio.DBusProxyFlags.GET_INVALIDATED_PROPERTIES,
            null, busName, MPRIS_PATH, PLAYER_IFACE, token, (o, res) => {
                life.cancel.disconnect(onReload);
                // Finish first, as GIO expects even for a cancelled call; a stale
                // answer (the name left, or a newer creation replaced this one)
                // then just drops the proxy.
                let proxy = null;
                try {
                    proxy = Gio.DBusProxy.new_finish(res);
                } catch (e) {
                    proxy = null;
                }
                if (!life.alive() || pending.get(busName) !== token) return;
                pending.delete(busName);
                let owner = null;
                try {
                    owner = proxy?.get_name_owner() ?? null;
                } catch (e) {
                    owner = null;
                }
                if (!owner) {
                    promote();
                    return;
                }
                let p = null;
                try {
                    p = makeHandle(busName, proxy);
                } catch (e) {
                    p = null;
                }
                if (!p) {
                    promote();
                    return;
                }
                players.set(busName, p);
                safe(() => on.added(p), 'add');
            });
    };
    const flushQueued = () => {
        queueId = 0;
        if (!life.alive()) return GLib.SOURCE_REMOVE;
        const names = [...queued];
        queued.clear();
        for (const n of names) add(n);
        return GLib.SOURCE_REMOVE;
    };
    const queueAdd = (busName) => {
        if (players.has(busName) || pending.has(busName) || queued.has(busName)) return;
        if (queued.size >= MAX_PLAYERS + MAX_WAITING) return;
        queued.add(busName);
        if (!queueId) queueId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, NAME_COALESCE_MS, flushQueued);
    };
    const remove = (busName) => {
        queued.delete(busName);
        waiting.delete(busName);
        const making = pending.get(busName);
        if (making) {
            pending.delete(busName);
            making.cancel();
            promote();
            return;
        }
        const p = players.get(busName);
        if (!p) return;
        players.delete(busName);
        p.dispose();
        safe(() => on.removed(p), 'remove');
        promote();
    };

    // Subscribe first, then list, so a player that appears in between is not missed.
    const watchId = conn.signal_subscribe(
        'org.freedesktop.DBus',
        'org.freedesktop.DBus',
        'NameOwnerChanged',
        '/org/freedesktop/DBus',
        MPRIS_NS, // namespace prefix, NO trailing dot, or MATCH_ARG0_NAMESPACE never fires
        Gio.DBusSignalFlags.MATCH_ARG0_NAMESPACE,
        (_c, _sender, _path, _iface, _signal, params) => safe(() => {
            if (!life.alive() || params?.get_type_string() !== '(sss)') return;
            const [name, oldOwner, newOwner] = params.deepUnpack();
            if (!name.startsWith(MPRIS_PREFIX)) return; // the bare 'org.mpris.MediaPlayer2'
            if (oldOwner) remove(name); // gone, or a new process took the name: start fresh
            if (newOwner) queueAdd(name);
        }, 'NameOwnerChanged')
    );
    conn.call('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ListNames', null,
        new GLib.VariantType('(as)'), Gio.DBusCallFlags.NONE, -1, life.cancel, (c, res) => {
            if (!life.alive()) return;
            try {
                const [names] = c.call_finish(res).deepUnpack();
                for (const n of names) if (n.startsWith(MPRIS_PREFIX)) add(n);
            } catch (e) {
                ctx.logError(e, 'MPRIS ListNames');
            }
        });
    life.onCleanup(() => {
        try {
            conn.signal_unsubscribe(watchId);
        } catch (e) { /* connection gone */ }
        if (queueId) GLib.source_remove(queueId);
        queueId = 0;
        queued.clear();
        for (const p of players.values()) p.dispose();
        players.clear();
        for (const c of pending.values()) c.cancel();
        pending.clear();
        waiting.clear();
    });
    return {
        players,
        refreshPositions: () => {
            for (const p of players.values()) if (p.length > 0) p.refreshPosition();
        },
    };
}

// Album art as small textures, loaded off the main loop: file and http(s) URLs
// only, at most ART_MAX_BYTES read, ART_DEADLINE_MS per load, and the header
// checked against ART_MAX_PIXELS before a decoder runs. The decoder may build
// the whole image before it scales to the thumbnail, so one image decodes at a
// time. The last ART_CACHE_ENTRIES results (a failure caches as null) are kept
// per URL and scale. Soup is loaded with the first http(s) URL; without
// libsoup 3, http(s) art falls back to the app icon. Exported for the tests;
// `remoteConnectable` sends every connection to one address and
// `proxyResolver` replaces the system one, for the tests only.
export function artLoader(ctx, life, { remoteConnectable = null, proxyResolver = null } = {}) {
    const { Gio, GLib, Gdk } = ctx;
    const cache = new LruCache(ART_CACHE_ENTRIES);
    const loads = new Set(); // Cancellables of the loads in flight
    const dropped = new WeakSet(); // cancelled loads whose card went away or hid
    let Soup = null;
    let session = null;
    let soupTried = null; // the Promise of the one Soup import
    let GdkPixbuf = null;
    let pixbufTried = null;
    let System = null;
    let decodeTail = Promise.resolve(); // the last decode queued
    let gcPixels = 0; // pixels decoded since the last collection
    let gcIdle = 0; // the idle source of a pending collection
    let gcDone = null; // resolves the pending collection's Promise
    let overdue = 0; // decodes still running past their load's deadline
    const overdueWaiting = []; // resolvers of decodes waiting for overdue to drop
    let fileSlots = ART_FILE_SLOTS; // free file read slots
    const fileWaiting = []; // { resolve } of file loads waiting for a slot
    life.onCleanup(() => {
        for (const c of loads) c.cancel();
        loads.clear();
        for (const w of fileWaiting.splice(0)) w.resolve(false);
        for (const r of overdueWaiting.splice(0)) r();
        if (gcIdle) GLib.source_remove(gcIdle);
        gcIdle = 0;
        gcDone?.();
        gcDone = null;
        cache.clear();
        try {
            session?.abort();
        } catch (e) { /* nothing in flight */ }
        session = null;
    });

    const gio = gioAsync;
    const closeQuietly = (stream) => {
        try {
            stream.close_async(GLib.PRIORITY_LOW, null, (s, r) => {
                try {
                    s.close_finish(r);
                } catch (e) { /* closing a cancelled stream */ }
            });
        } catch (e) { /* already closed */ }
    };
    const readCapped = async (stream, cancel) => {
        const parts = [];
        let total = 0;
        for (;;) {
            const bytes = await gio((cb) => stream.read_bytes_async(65536, GLib.PRIORITY_LOW, cancel,
                cb((s, r) => s.read_bytes_finish(r))));
            const n = bytes.get_size();
            if (n === 0) break;
            total += n;
            if (total > ART_MAX_BYTES) return null;
            parts.push(bytes.toArray());
        }
        const out = new Uint8Array(total);
        let o = 0;
        for (const part of parts) {
            out.set(part, o);
            o += part.length;
        }
        return out;
    };
    const readFile = async (url, cancel) => {
        const file = Gio.File.new_for_uri(url);
        const attrs = 'standard::type,standard::size';
        const regular = (info) => info.get_file_type() === Gio.FileType.REGULAR && info.get_size() <= ART_MAX_BYTES;
        // Checked before opening (a FIFO would block the open) and again on the open file.
        const info = await gio((cb) => file.query_info_async(attrs, Gio.FileQueryInfoFlags.NONE, GLib.PRIORITY_LOW,
            cancel, cb((f, r) => f.query_info_finish(r))));
        if (!regular(info)) return null;
        const stream = await gio((cb) => file.read_async(GLib.PRIORITY_LOW, cancel, cb((f, r) => f.read_finish(r))));
        try {
            const opened = await gio((cb) => stream.query_info_async(attrs, GLib.PRIORITY_LOW, cancel,
                cb((s, r) => s.query_info_finish(r))));
            return regular(opened) ? await readCapped(stream, cancel) : null;
        } finally {
            closeQuietly(stream);
        }
    };
    // Two file reads at a time; later ones wait for a slot, in order. A path
    // swapped for a FIFO after the type check blocks a GIO worker thread in
    // open() until a writer comes, and cancelling does not free the thread, so
    // such a read keeps its slot. At worst two threads are stuck and file art
    // waits. A load whose deadline passes or whose caller cancels (`left`
    // resolves) leaves the queue at once.
    const takeFileSlot = (left) => new Promise((resolve) => {
        if (fileSlots > 0) {
            fileSlots--;
            resolve(true);
            return;
        }
        const w = { resolve };
        fileWaiting.push(w);
        left.then(() => {
            const i = fileWaiting.indexOf(w);
            if (i >= 0) {
                fileWaiting.splice(i, 1);
                resolve(false);
            }
        });
    });
    const releaseFileSlot = () => {
        const next = fileWaiting.shift();
        if (next) next.resolve(true);
        else fileSlots++;
    };
    const readFileGated = async (url, cancel, left) => {
        if (!(await takeFileSlot(left))) return null;
        try {
            return cancel.is_cancelled() ? null : await readFile(url, cancel);
        } finally {
            releaseFileSlot();
        }
    };
    const getSession = async () => {
        soupTried ??= import('gi://Soup?version=3.0').then((m) => {
            Soup = m.default;
        }, () => {
            Soup = null;
        });
        await soupTried;
        if (!Soup || !life.alive()) return null;
        if (!session) {
            // No cookie jar is added, and the auth manager goes: a 401 fails
            // instead of answering with stored credentials. No proxy either
            // (see readHttp), so every connection goes to the origin.
            const props = { timeout: 10, idle_timeout: 30, max_conns: 4, max_conns_per_host: 2, user_agent: ART_USER_AGENT,
                proxy_resolver: null };
            if (remoteConnectable) props.remote_connectable = remoteConnectable;
            session = new Soup.Session(props);
            try {
                session.remove_feature_by_type(Soup.AuthManager.$gtype);
            } catch (e) { /* not present */ }
        }
        return session;
    };
    const readHttp = async (url, cancel, fail) => {
        const s = await getSession();
        if (!s) return null;
        // Every connection is checked where it landed: never a link-local,
        // unspecified or multicast address, and a loopback or private one only
        // when the first URL named the local network itself (a LAN server). A
        // public URL cannot reach the LAN by a redirect or by DNS rebinding.
        // The session uses no proxy, so this is the origin's address. A new
        // connection per hop, since a reused one sends no network-event.
        const lanOk = artUrlHostIsLocal(url);
        for (let hop = 0; hop <= ART_MAX_REDIRECTS; hop++) {
            // Behind a proxy the connection check would see the proxy's address,
            // not the origin's, and going around the proxy would leak the user's
            // address to the art host. So a URL the system would send through a
            // proxy is not fetched at all, and neither is such a redirect.
            const resolver = proxyResolver ?? Gio.ProxyResolver.get_default();
            const target = url;
            const via = await gio((cb) => resolver.lookup_async(target, cancel, cb((r, res) => r.lookup_finish(res))));
            if (!Array.isArray(via) || via.length === 0 || !via.every((v) => v === 'direct://') || !life.alive()) return null;
            const msg = Soup.Message.new('GET', url);
            if (!msg) return null;
            msg.get_request_headers().append('Accept', 'image/*');
            msg.set_flags(msg.get_flags() | Soup.MessageFlags.NEW_CONNECTION | Soup.MessageFlags.NO_REDIRECT);
            msg.connect('network-event', (_m, event, conn) => {
                if (event !== Gio.SocketClientEvent.CONNECTED) return;
                try {
                    const kind = artAddressClass(conn.get_remote_address().get_address().to_string());
                    if (kind === 'blocked' || (kind === 'local' && !lanOk)) fail();
                } catch (e) {
                    fail();
                }
            });
            const stream = await gio((cb) => s.send_async(msg, GLib.PRIORITY_LOW, cancel, cb((ss, r) => ss.send_finish(r))));
            try {
                const headers = msg.get_response_headers();
                if (ART_REDIRECTS.includes(msg.get_status())) {
                    url = artRedirect(GLib, url, headers.get_one('Location'));
                    if (!url) return null;
                    continue;
                }
                if (msg.get_status() !== Soup.Status.OK) return null;
                if (headers.get_content_length() > ART_MAX_BYTES) return null;
                return await readCapped(stream, cancel);
            } finally {
                closeQuietly(stream);
            }
        }
        return null;
    };
    // `dims` is sniffImageSize(bytes), read once by the caller.
    const decode = async (bytes, dims, px, cancel) => {
        if (!dims || dims.width * dims.height > ART_MAX_PIXELS) return null;
        pixbufTried ??= Promise.all([
            import('gi://GdkPixbuf?version=2.0').then((m) => {
                GdkPixbuf = m.default;
            }, () => {
                GdkPixbuf = null;
            }),
            import('system').then((m) => {
                System = m.default;
            }, () => {
                System = null;
            }),
        ]);
        await pixbufTried;
        if (!GdkPixbuf || !life.alive()) return null;
        const [w, h] = artDecodeSize(dims.width, dims.height, px);
        const stream = Gio.MemoryInputStream.new_from_bytes(new GLib.Bytes(bytes));
        const pb = await gio((cb) => GdkPixbuf.Pixbuf.new_from_stream_at_scale_async(stream, w, h, true, cancel,
            cb((_o, r) => GdkPixbuf.Pixbuf.new_from_stream_finish(r))));
        if (!pb || pb.get_bits_per_sample() !== 8) return null;
        const pw = pb.get_width();
        const ph = pb.get_height();
        const side = Math.min(pw, ph);
        // A centered square, copied so the texture does not hold the wider decode.
        const sq = pw === ph ? pb : pb.new_subpixbuf(Math.floor((pw - side) / 2), Math.floor((ph - side) / 2), side, side).copy();
        const fmt = sq.get_has_alpha() ? Gdk.MemoryFormat.R8G8B8A8 : Gdk.MemoryFormat.R8G8B8;
        return Gdk.MemoryTexture.new(side, side, fmt, sq.read_pixel_bytes(), sq.get_rowstride());
    };
    // A full collection from a low priority idle, so frames and input go first.
    const collect = () => new Promise((resolve) => {
        gcDone = resolve;
        gcIdle = GLib.idle_add(GLib.PRIORITY_LOW, () => {
            gcIdle = 0;
            gcDone = null;
            try {
                if (life.alive()) System?.gc();
            } catch (e) { /* nothing to collect with */ }
            resolve();
            return GLib.SOURCE_REMOVE;
        });
    });
    // One decode at a time. A load cancelled while it waits is skipped, and a
    // load whose deadline passes (`stopped` resolves) answers null at once and
    // lets the queue move on, even when its decode never calls back. The async
    // decode keeps its full-size buffer until the JS GC frees the GTask behind
    // it (measured: 12 MB per 2048 x 2048 PNG, freed only by a collection). A
    // full collection costs about 10 ms at 50 MB of live JS, so it runs only
    // once the decodes since the last one pass ART_GC_BUDGET_PIXELS (or before a
    // decode that would pass it), and the next decode waits for it.
    const decodeQueued = (bytes, px, cancel, stopped) => {
        const dims = sniffImageSize(bytes);
        const pixels = dims && dims.width * dims.height <= ART_MAX_PIXELS ? dims.width * dims.height : 0;
        let ran = false;
        const run = decodeTail.then(async () => {
            if (!life.alive() || cancel.is_cancelled()) return null;
            // Collect BEFORE a decode that would cross the budget, so the buffers
            // still held from earlier decodes and this one never add up: the peak
            // stays at about one decode.
            if (gcPixels > 0 && gcPixels + pixels > ART_GC_BUDGET_PIXELS) {
                gcPixels = 0;
                await collect();
                if (!life.alive() || cancel.is_cancelled()) return null;
            }
            // A decode that outlives its deadline still holds its buffers, so
            // no new decode starts while ART_OVERDUE_DECODES of them run. A
            // waiting load gives up at its own deadline.
            while (overdue >= ART_OVERDUE_DECODES) {
                const gaveUp = await Promise.race([new Promise((r) => overdueWaiting.push(r)), stopped.then(() => true)]);
                if (gaveUp || !life.alive() || cancel.is_cancelled()) return null;
            }
            ran = true;
            let settled = false;
            let late = false;
            const work = decode(bytes, dims, px, cancel);
            work.catch(() => null).then(() => {
                settled = true;
                if (!late) return;
                overdue--;
                for (const r of overdueWaiting.splice(0)) r();
            });
            stopped.then(() => {
                if (settled) return;
                late = true;
                overdue++;
            });
            return Promise.race([work, stopped]);
        });
        decodeTail = run.catch(() => null).then(() => {
            if (!ran || !life.alive()) return null;
            gcPixels += pixels;
            if (gcPixels < ART_GC_BUDGET_PIXELS) return null;
            gcPixels = 0;
            return collect();
        });
        return Promise.race([run, stopped]);
    };

    // Loads `url` for a `px` square under cache key `key` and calls done(texture
    // or null), unless the caller cancels the returned Cancellable first.
    const load = (url, px, key, done) => {
        const cancel = new Gio.Cancellable();
        loads.add(cancel);
        // Cancelling stops the load either way; these say whether this loader
        // did it (a refused redirect, the deadline), so the card still gets an answer.
        let failed = false;
        let timedOut = false;
        // `stopped`: this loader gave up (deadline, refused redirect); the
        // decode queue moves on. `left`: that, or the caller cancelled (the
        // panel closed); a load waiting for a file slot leaves at once.
        // Cancelling a running decode does not move the queue, so two decodes
        // never overlap.
        let stop;
        const stopped = new Promise((resolve) => {
            stop = () => resolve(null);
        });
        let leave;
        const left = new Promise((resolve) => {
            leave = () => resolve(null);
        });
        stopped.then(leave);
        let callerGone = false; // the caller cancelled before this loader failed
        const cancelId = cancel.connect(() => {
            if (!failed) callerGone = true;
            leave();
        });
        const fail = () => {
            failed = true;
            cancel.cancel();
            stop();
        };
        const deadline = ctx.timeoutAdd(ART_DEADLINE_MS, () => {
            timedOut = true;
            fail();
            return GLib.SOURCE_REMOVE;
        });
        const scheme = artUrlScheme(url);
        const read = scheme === 'file' ? readFileGated : scheme === 'http' ? readHttp : async () => null;
        // The deadline answers the card even while a read is stuck; a stuck
        // file read keeps its slot until it returns (see readFileGated).
        Promise.race([read(url, cancel, scheme === 'file' ? left : fail), stopped])
            .then((bytes) => (bytes && life.alive() && !cancel.is_cancelled() ? decodeQueued(bytes, px, cancel, stopped) : null))
            .catch(() => null)
            .then((tex) => {
                loads.delete(cancel);
                ctx.timeoutRemove(deadline);
                if (cancelId) cancel.disconnect(cancelId);
                if (!life.alive()) return;
                // A finished decode is kept on panel close so a quick reopen
                // finds it, but dropped when the card hid or went away.
                if (tex && !dropped.has(cancel)) cache.set(key, tex);
                // The card moved on. A deadline that fires after the cancel
                // must not answer it either: a newer load may own the key.
                if (callerGone) return;
                // A timeout may be a slow network, so it is not remembered. A
                // failure never replaces a texture another load put there.
                if (!tex && !timedOut && !cache.get(key)) cache.set(key, null);
                try {
                    done(tex || null);
                } catch (e) {
                    ctx.logError(e, '[system-control] media art');
                }
            });
        return cancel;
    };
    const drop = (cancel) => {
        if (!cancel) return;
        dropped.add(cancel);
        cancel.cancel();
    };
    return { cache, load, drop };
}

export function playerBusId(p) {
    return p.busName.slice(MPRIS_PREFIX.length).replace(/\.instance[-_]?\d+$/, '');
}

export function playerAppInfo({ Gio }, p, cache = null) {
    let store = cache;
    if (!store) {
        store = desktopInfoCaches.get(Gio);
        if (!store) {
            store = new LruCache(DESKTOP_INFO_CACHE_ENTRIES);
            desktopInfoCaches.set(Gio, store);
        }
    }
    // Keep the full reverse-DNS id for Flatpaks with no DesktopEntry.
    const busId = playerBusId(p);
    const ids = [p.desktopEntry.replace(/\.desktop$/, ''), busId, busId.split('.')[0]];
    const tried = new Set();
    for (const id of ids) {
        if (!DESKTOP_ID_RE.test(id)) continue;
        for (const cand of [id, id.toLowerCase()]) {
            if (tried.has(cand)) continue;
            tried.add(cand);
            let info = store.get(cand);
            if (info === undefined) {
                try {
                    info = Gio.DesktopAppInfo.new(`${cand}.desktop`) || null;
                } catch (e) {
                    info = null;
                }
                store.set(cand, info);
            }
            if (info) return info;
        }
    }
    return null;
}

// Read the compositor's window list on click. Only focus windows from the
// player's bus PID. DesktopEntry alone lets any player name another app.
export async function focusPlayerWindow(ctx, life, p, owner) {
    const { Gio, GLib } = ctx;
    const path = '/org/workspacedesktop/Windows';
    const iface = 'org.workspacedesktop.Windows1';
    const call = (interfaceName, method, params, type) => gioAsync((cb) => Gio.DBus.session.call(
        'org.workspacedesktop.Core', path, interfaceName, method, params, type, Gio.DBusCallFlags.NO_AUTO_START,
        MPRIS_CALL_MS, life.cancel, cb((c, r) => c.call_finish(r))));
    const [pid, reply] = await Promise.all([
        busConnectionPid(ctx, life, owner),
        call(PROPS_IFACE, 'Get', new GLib.Variant('(ss)', [iface, 'Windows']), new GLib.VariantType('(v)')),
    ]);
    if (!life.alive() || p.gone || !pid) return false;
    const windows = reply.get_child_value(0).get_variant();
    if (windows.get_type_string() !== 'aa{sv}') return false;
    const u = new GLib.VariantType('u');
    const b = new GLib.VariantType('b');
    let id = 0;
    for (let i = 0; i < windows.n_children(); i++) {
        const w = windows.get_child_value(i);
        if (w.lookup_value('pid', u)?.get_uint32() !== pid) continue;
        const windowId = w.lookup_value('id', u)?.get_uint32();
        if (!windowId) continue;
        if (w.lookup_value('focused', b)?.get_boolean()) {
            id = windowId;
            break;
        }
        id ||= windowId;
    }
    if (!id) return false;
    await call(iface, 'Activate', new GLib.Variant('(uu)', [id, 0]), new GLib.VariantType('()'));
    return true;
}

function setLabelText(Gtk, label, s) {
    if (label instanceof Gtk.Inscription) {
        if (label.get_text() !== s) label.set_text(s);
    } else if (label.get_label() !== s) label.set_label(s);
}

function makeTextLabel(Gtk, cls) {
    const l = new Gtk.Label({ xalign: 0, ellipsize: 3 /* Pango.EllipsizeMode.END */, single_line_mode: true, max_width_chars: 1, hexpand: true });
    if (cls) l.add_css_class(cls);
    return l;
}

export function buildMediaCard(ctx, life, p, { art, appInfoCache, dropUnusedArt, logTag = '[system-control]', pinAction = null }) {
    const { Gtk, GLib } = ctx;
    // Direct connections, disconnected when the card goes (see watchMpris).
    const hids = [];
    const wire = (obj, sig, cb) => hids.push({
        obj,
        id: obj.connect(sig, (...a) => {
            try {
                return cb(...a);
            } catch (e) {
                ctx.logError(e, `${logTag} media card`);
                return false;
            }
        }),
    });
    const setText = (label, s) => setLabelText(Gtk, label, s);
    const textLabel = (cls) => makeTextLabel(Gtk, cls);

    const card = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, visible: false });
    card.add_css_class('qs-media-card');

    // Artwork and text share one flat button that shows the player.
    const head = new Gtk.Button({ has_frame: false });
    head.add_css_class('qs-media-head');
    const headBox = new Gtk.Box({ spacing: 12 });
    const frame = new Gtk.Box({ overflow: Gtk.Overflow.HIDDEN, valign: Gtk.Align.CENTER, halign: Gtk.Align.START, hexpand: false });
    frame.set_size_request(ART_SIZE, ART_SIZE);
    frame.add_css_class('qs-media-art');
    const image = new Gtk.Image({ hexpand: false, halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER });
    image.set_size_request(ART_SIZE, ART_SIZE);
    frame.append(image);
    const text = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 1, valign: Gtk.Align.CENTER, hexpand: true });
    const title = textLabel('qs-media-title');
    const artist = textLabel(null);
    const app = textLabel('qs-media-app');
    text.append(title);
    text.append(artist);
    text.append(app);
    headBox.append(frame);
    headBox.append(text);
    head.set_child(headBox);

    let pinBtn = null;
    if (pinAction) {
        const headRow = new Gtk.Box({ spacing: 4, valign: Gtk.Align.CENTER });
        headRow.add_css_class('qs-media-head-row');
        head.set_hexpand(true);
        pinBtn = new Gtk.Button({
            icon_name: 'view-pin-symbolic',
            has_frame: false,
            valign: Gtk.Align.START,
            visible: false,
        });
        pinBtn.add_css_class('qs-media-pin');
        wire(pinBtn, 'clicked', () => pinAction.toggle());
        headRow.append(head);
        headRow.append(pinBtn);
        card.append(headRow);
    } else {
        card.append(head);
    }
    wire(head, 'clicked', () => {
        life.close();
        p.activate();
    });

    // Seek bar with elapsed and total time. Display only unless CanSeek.
    const seekRow = new Gtk.Box({ spacing: 8, visible: false });
    // Gtk.Inscription, not Gtk.Label: a label queues a resize of the whole
    // popover on every text change, and the elapsed time changes every second.
    const timeLabel = (xalign) => {
        const l = new Gtk.Inscription({ text: '0:00', min_chars: 4, nat_chars: 4, xalign });
        l.add_css_class('qs-media-time');
        return l;
    };
    // Each time sits against the bar.
    const elapsed = timeLabel(1);
    const total = timeLabel(0);
    const adj = new Gtk.Adjustment({ lower: 0, upper: 1, step_increment: 5, page_increment: 30 });
    const scale = new Gtk.Scale({ orientation: Gtk.Orientation.HORIZONTAL, adjustment: adj, hexpand: true, draw_value: false });
    scale.add_css_class('qs-media-seek');
    seekRow.append(elapsed);
    seekRow.append(scale);
    seekRow.append(total);
    card.append(seekRow);
    const seekable = () => p.canSeek && p.length > 0 && !!p.trackId;
    // The track the last render showed. A drag belongs to it, even if the
    // player has already moved on and the next render has not run yet.
    let shownTrack = null;
    let shownTitle = null;
    let seekId = 0;
    let seekTo = -1; // seconds the user dragged to, until the debounce sends it
    wire(scale, 'change-value', (_s, _scroll, value) => {
        if (!seekable()) return true; // display only: keep the bar where it is
        seekTo = Math.min(Math.max(0, value), p.length / 1e6);
        setText(elapsed, fmtMediaTime(seekTo * 1e6));
        if (seekId) ctx.timeoutRemove(seekId);
        // The track the user dragged on. If the player moves to another track
        // before the debounce fires, the seek is dropped: the time belongs to
        // the old track, and SetPosition would take the new trackid.
        const track = shownTrack;
        const trackTitle = shownTitle;
        seekId = ctx.timeoutAdd(200, () => {
            seekId = 0;
            const to = seekTo;
            seekTo = -1;
            const sameTrack = p.trackId === track && p.title === trackTitle;
            if (life.alive() && !p.gone && sameTrack) p.seekTo(to * 1e6);
            return GLib.SOURCE_REMOVE;
        });
        return false;
    });

    // Transport buttons; the play button is the round, filled one.
    const controls = new Gtk.Box({ spacing: 14, halign: Gtk.Align.CENTER });
    const mk = (icon, label, cls) => {
        const b = new Gtk.Button({ icon_name: icon, has_frame: false, tooltip_text: label, valign: Gtk.Align.CENTER });
        b.add_css_class(cls);
        b.update_property([Gtk.AccessibleProperty.LABEL], [label]);
        return b;
    };
    const prev = mk('media-skip-backward-symbolic', 'Previous track', 'qs-media-ctl');
    const play = mk('media-playback-start-symbolic', 'Play', 'qs-media-play');
    const next = mk('media-skip-forward-symbolic', 'Next track', 'qs-media-ctl');
    controls.append(prev);
    controls.append(play);
    controls.append(next);
    card.append(controls);
    wire(prev, 'clicked', () => p.call('Previous'));
    wire(next, 'clicked', () => p.call('Next'));
    wire(play, 'clicked', () => p.call(p.status === 'Playing' ? 'Pause' : 'Play'));

    // Artwork. The old image stays up while the next one loads, so a track
    // change does not flash the icon; a load for a previous track is
    // cancelled and its result never reaches this card.
    let artKey = null;
    let shownArtKey = null;
    let artCancel = null;
    let artRetry = false; // the last answer was null and not cached
    let desktopEntry = null;
    let shownAccent = null;
    let desktopName = '';
    let appIcon = null;
    const showIcon = () => {
        shownArtKey = null;
        if (appIcon) image.set_from_gicon(appIcon);
        else image.set_from_icon_name('audio-x-generic-symbolic');
        image.set_pixel_size(appIcon ? 36 : 24);
        frame.add_css_class('fallback');
    };
    const showArt = (tex, key) => {
        shownArtKey = key;
        image.set_from_paintable(tex);
        image.set_pixel_size(ART_SIZE);
        frame.remove_css_class('fallback');
    };
    const loadArt = () => {
        if (!card.get_visible()) return; // a hidden card loads nothing
        const sf = Math.min(4, Math.max(1, card.get_scale_factor() || 1));
        const url = mediaArtUrl(p);
        const key = url ? `${sf}|${url}` : '';
        if (key === artKey) return;
        artCancel?.cancel();
        artCancel = null;
        artKey = key;
        artRetry = false;
        const cached = key ? art.cache.get(key) : null;
        if (cached) {
            showArt(cached, key);
            return;
        }
        if (!key || cached === null) {
            showIcon();
            return;
        }
        if (image.get_storage_type() !== Gtk.ImageType.PAINTABLE) showIcon();
        artCancel = art.load(url, ART_SIZE * sf, key, (tex) => {
            if (artKey !== key || p.gone) return;
            artCancel = null;
            // A timeout is not cached; the next panel open tries again.
            artRetry = !tex && art.cache.get(key) === undefined;
            if (tex) showArt(tex, key);
            else showIcon();
        });
    };
    // Stops a load in flight, and forgets an answer that was not cached.
    // The next loadArt starts the load again.
    const stopArt = () => {
        if (!artCancel && !artRetry) return;
        artCancel?.cancel();
        artCancel = null;
        artRetry = false;
        artKey = null;
    };
    // Releases the paintable and drops unshared art when the card hides or leaves.
    const clearArt = () => {
        const keys = [artKey, shownArtKey];
        art.drop(artCancel);
        artCancel = null;
        artRetry = false;
        artKey = null;
        shownArtKey = null;
        image.clear();
        dropUnusedArt(...keys);
    };
    wire(card, 'notify::scale-factor', () => {
        if (life.isOpen()) loadArt();
    });

    let lastTickPos = -1;
    const tick = () => {
        if (!(p.length > 0) || seekTo >= 0) return;
        const pos = p.position();
        lastTickPos = pos;
        adj.set_value(pos / 1e6);
        setText(elapsed, fmtMediaTime(pos));
    };
    const render = () => {
        shownTrack = p.trackId;
        shownTitle = p.title;
        const accent = currentAccentName();
        if (desktopEntry !== p.desktopEntry || shownAccent !== accent) {
            desktopEntry = p.desktopEntry;
            shownAccent = accent;
            const info = playerAppInfo(ctx, p, appInfoCache);
            desktopName = clampText(info?.get_display_name());
            appIcon = desktopAppIconWith(ctx.Gio, info, accent);
            if (image.get_storage_type() !== Gtk.ImageType.PAINTABLE) showIcon();
        }
        const name = desktopName || p.identity || playerBusId(p);
        setText(title, p.title || name);
        setText(artist, p.artists);
        artist.set_visible(!!p.artists);
        setText(app, name);
        app.set_visible(!!p.title && !!name);
        head.set_tooltip_text(`Show ${name}`);

        if (pinBtn) {
            const pinned = pinAction.isPinned();
            pinBtn.set_visible(pinAction.visible());
            const tip = pinned ? 'Unpin player' : 'Pin player';
            if (pinBtn.get_tooltip_text() !== tip) {
                pinBtn.set_tooltip_text(tip);
                pinBtn.update_property([Gtk.AccessibleProperty.LABEL], [tip]);
            }
            if (pinned) pinBtn.add_css_class('pinned');
            else pinBtn.remove_css_class('pinned');
        }

        controls.set_visible(p.canControl);
        const playing = p.status === 'Playing';
        const label = playing ? 'Pause' : 'Play';
        play.set_icon_name(playing ? 'media-playback-pause-symbolic' : 'media-playback-start-symbolic');
        if (play.get_tooltip_text() !== label) {
            play.set_tooltip_text(label);
            play.update_property([Gtk.AccessibleProperty.LABEL], [label]);
        }
        play.set_sensitive(playing ? p.canPause : p.canPlay);
        prev.set_sensitive(p.canGoPrevious);
        next.set_sensitive(p.canGoNext);

        const showSeek = p.length > 0 && p.posKnown;
        seekRow.set_visible(showSeek);
        if (showSeek) {
            if (adj.get_upper() !== p.length / 1e6) adj.set_upper(p.length / 1e6);
            const len = fmtMediaTime(p.length);
            setText(total, len);
            // Both times as wide as the longest one, so the bar does not jump at 10:00.
            for (const l of [elapsed, total]) {
                if (l.get_min_chars() !== len.length) l.set_min_chars(len.length);
                if (l.get_nat_chars() !== len.length) l.set_nat_chars(len.length);
            }
            const ro = !seekable();
            scale.set_can_target(!ro);
            scale.set_focusable(!ro);
            if (ro) scale.add_css_class('ro');
            else scale.remove_css_class('ro');
            tick();
        }
        card.set_visible(playerHasContent(p));
        // Art loads only while someone can see it; opening the panel or
        // showing the card again catches up.
        if (!card.get_visible()) clearArt();
        else if (life.isOpen()) loadArt();
    };
    const ticking = () => {
        if (p.status !== 'Playing' || !(p.length > 0) || !p.posKnown || !card.get_visible() || p.rate === 0) return false;
        return p.rate > 0 ? lastTickPos < p.length : lastTickPos > 0;
    };
    const stopAccent = onAccentChange(() => {
        if (life.alive() && life.isOpen()) render();
    });
    const dispose = () => {
        stopAccent();
        if (seekId) ctx.timeoutRemove(seekId);
        seekId = 0;
        for (const { obj, id } of hids) {
            try {
                obj.disconnect(id);
            } catch (e) { /* already gone */ }
        }
        hids.length = 0;
        clearArt();
    };
    if (life.isOpen()) render();
    return {
        p, widget: card, render, tick, ticking, loadArt, stopArt, dispose,
        usesArt: (key) => artKey === key || shownArtKey === key,
    };
}

export function buildMedia(ctx, life) {
    const { Gtk, GLib } = ctx;
    const box = section(ctx);
    box.append(sectionHeading(ctx, 'Media'));
    const stack = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
    // Up to MAX_PLAYERS cards: past about two and a half they scroll, so the
    // controls of the lower ones stay reachable on a short screen.
    const scroll = new Gtk.ScrolledWindow({ hscrollbar_policy: Gtk.PolicyType.NEVER, propagate_natural_height: true,
        max_content_height: 380, child: stack });
    box.append(scroll);
    const art = artLoader(ctx, life);
    const appInfoCache = new LruCache(DESKTOP_INFO_CACHE_ENTRIES);
    const cards = new Map(); // busName -> card
    let order = '';
    let tickId = 0;
    const dirty = new Set(); // busNames with a change not rendered yet
    let flushId = 0;

    const stopFlush = () => {
        if (flushId) ctx.timeoutRemove(flushId);
        flushId = 0;
        dirty.clear();
    };
    const dropUnusedArt = (...keys) => {
        for (const key of keys) {
            if (!key) continue;
            let shared = false;
            for (const o of cards.values()) {
                if (o.usesArt(key)) {
                    shared = true;
                    break;
                }
            }
            if (!shared) art.cache.delete(key);
        }
    };
    const anyTicking = () => {
        for (const c of cards.values()) if (c.ticking()) return true;
        return false;
    };
    // The 1 s position tick runs only while the panel is open and a shown player
    // with a known length is playing and can still advance.
    const syncTick = () => {
        const want = life.alive() && life.isOpen() && anyTicking();
        if (want && !tickId) {
            tickId = ctx.timeoutAdd(1000, () => {
                try {
                    if (life.alive() && life.isOpen() && anyTicking()) {
                        for (const c of cards.values()) if (c.ticking()) c.tick();
                        if (anyTicking()) return GLib.SOURCE_CONTINUE;
                    }
                } catch (e) {
                    ctx.logError(e, '[system-control] media tick');
                }
                tickId = 0;
                return GLib.SOURCE_REMOVE;
            });
        } else if (!want && tickId) {
            ctx.timeoutRemove(tickId);
            tickId = 0;
        }
    };
    const relayout = () => {
        const sorted = orderPlayers([...cards.values()].map((c) => c.p));
        const key = sorted.map((p) => p.busName).join('\n');
        if (key !== order) {
            let prev = null;
            for (const p of sorted) {
                const w = cards.get(p.busName).widget;
                stack.reorder_child_after(w, prev);
                prev = w;
            }
            order = key;
        }
        box.set_visible(sorted.some((p) => playerHasContent(p)));
        syncTick();
    };

    const buildCard = (p) => buildMediaCard(ctx, life, p, { art, appInfoCache, dropUnusedArt });

    const watch = watchMpris(ctx, life, {
        added: (p) => {
            const c = buildCard(p);
            cards.set(p.busName, c);
            stack.append(c.widget);
            if (life.isOpen()) relayout();
            else order = '';
        },
        // Nothing renders while the panel is closed (opening renders every
        // card), and while open the changes of one main loop pass coalesce
        // into one render, so a player that floods PropertiesChanged costs a
        // render per 50 ms at most.
        changed: (p) => {
            if (!cards.has(p.busName) || !life.isOpen()) return;
            dirty.add(p.busName);
            if (flushId) return;
            flushId = ctx.timeoutAdd(50, () => {
                flushId = 0;
                const names = [...dirty];
                dirty.clear();
                if (!life.alive() || !life.isOpen()) return GLib.SOURCE_REMOVE;
                try {
                    for (const n of names) cards.get(n)?.render();
                    relayout();
                } catch (e) {
                    ctx.logError(e, '[system-control] media render');
                }
                return GLib.SOURCE_REMOVE;
            });
        },
        removed: (p) => {
            const c = cards.get(p.busName);
            if (!c) return;
            cards.delete(p.busName);
            c.dispose();
            stack.remove(c.widget);
            if (life.isOpen()) relayout();
            else order = '';
        },
    });
    life.onOpen(() => {
        watch.refreshPositions();
        for (const c of cards.values()) {
            c.render();
            c.loadArt();
        }
        relayout();
    });
    life.onClose(() => {
        stopFlush();
        for (const c of cards.values()) c.stopArt();
        syncTick();
    });
    life.onCleanup(() => {
        stopFlush();
        if (tickId) ctx.timeoutRemove(tickId);
        tickId = 0;
        for (const c of cards.values()) c.dispose();
        cards.clear();
        appInfoCache.clear();
    });

    return box;
}

export { PROPS_IFACE };
