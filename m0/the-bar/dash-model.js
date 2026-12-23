// The Dash's layout and filter rules (dash@theshell), kept apart from GTK.
//
// Pure: no gi imports, so it runs under node for tests. The extension measures
// the bar and the monitor, then asks this module how big the Dash is, where it
// attaches, how many results each section shows, and which results a filter
// keeps.

/**
 * Unity 7's Dash at scale 1, measured on a 1920x1080 screenshot of Unity 7.6:
 * seven tiles of about 152 px across, three result rows, and a sheet of about
 * 1120 x 615 px that starts at the launcher's right edge and the panel's
 * bottom edge. Unity's tiles are taller than these, so the sheet here is
 * 570 px: three rows of these tiles with their headers, the search row and
 * the lens bar. The size is the same on a larger screen; only a screen too
 * small for it gets a smaller Dash.
 */
export const DASH = Object.freeze({
    tile: 152, // width of one result tile, spacing included
    columns: 7, // tiles per row when the screen has room
    minColumns: 3, // never fewer than this, however narrow the screen
    pad: 26, // inner padding left and right of the grid
    height: 570, // sheet height when the screen has room
    rows: 3, // result rows the Home lens fills before it scrolls
    rowH: 124, // height of one row of tiles, for a Dash with a set height
    chrome: 190, // search row, lens bar and section titles, for the same
});

/**
 * Bounds for a Dash size the user sets. The smallest Dash still holds the
 * minimum columns and one row of tiles. A set size never goes past the
 * room next to the bar.
 */
export const DASH_LIMITS = Object.freeze({
    minWidth: DASH.minColumns * DASH.tile + 2 * DASH.pad,
    minHeight: DASH.chrome + DASH.rowH + 6,
    maxColumns: 12,
    maxRows: 8,
    maxPx: 8192,
});

/**
 * Size of the Dash in logical px, given the room next to the bar.
 *
 * @param availW width from the bar's far edge to the screen edge
 * @param availH height from the bar's top (or the panel's bottom) to the screen edge
 * @returns {{ width: number, height: number, columns: number }}
 */
export function dashGeometry(availW, availH) {
    const w = Number.isFinite(availW) && availW > 0 ? Math.floor(availW) : 0;
    const h = Number.isFinite(availH) && availH > 0 ? Math.floor(availH) : 0;
    const fit = Math.floor((w - 2 * DASH.pad) / DASH.tile);
    const columns = Math.max(DASH.minColumns, Math.min(DASH.columns, fit));
    const natural = columns * DASH.tile + 2 * DASH.pad;
    return {
        width: w > 0 ? Math.min(w, natural) : natural,
        height: h > 0 ? Math.min(h, DASH.height) : DASH.height,
        columns,
    };
}

/**
 * Height of the Dash's search row on a vertical bar. Unity lines the row up
 * with the launcher button, so the row is twice the button's centre. That
 * only works when the button is the bar's first item: further down the bar
 * the row would grow towards a screen tall, so it keeps `fallback`.
 *
 * @param centre the button's vertical centre, from the top of the bar surface
 * @param thickness the bar's width
 */
export function dashHeaderHeight(centre, thickness, { min = 52, fallback = 56 } = {}) {
    if (!Number.isFinite(centre) || !Number.isFinite(thickness) || centre <= 0 || centre > thickness) return fallback;
    return Math.max(min, Math.round(2 * centre));
}

/**
 * One axis of a set Dash size: a number of px, "900px", or "60%" of the room
 * next to the bar. Anything else, and zero or less, is null (no setting).
 */
export function parseLength(v) {
    if (typeof v === 'number') return Number.isFinite(v) && v > 0 ? { value: v, unit: 'px' } : null;
    if (typeof v !== 'string') return null;
    const m = /^\s*(\d+(?:\.\d+)?)\s*(px|%)?\s*$/.exec(v);
    if (!m) return null;
    const value = Number(m[1]);
    if (!(value > 0)) return null;
    return { value, unit: m[2] === '%' ? '%' : 'px' };
}

/** The config value for a length: a plain number for px, "N%" for a percentage. */
export function formatLength(value, unit) {
    const n = Math.round(Number(value) || 0);
    return unit === '%' ? `${n}%` : n;
}

// One axis: the set length in px, at least `min` and never more than the room.
// A percentage of an unknown room is no setting.
const resolveAxis = (len, avail, min) => {
    const px = len.unit === '%' ? (avail > 0 ? (avail * Math.min(len.value, 100)) / 100 : NaN) : len.value;
    if (!Number.isFinite(px)) return null;
    const v = Math.max(min, Math.min(DASH_LIMITS.maxPx, Math.round(px)));
    return avail > 0 ? Math.min(avail, v) : v;
};

/**
 * Size of the Dash with the extension's `width` and `height` settings (see
 * parseLength). An axis without a setting keeps dashGeometry's size. A
 * percentage is of the room next to the bar on the screen the Dash opens on,
 * in logical px, so the same setting fits each screen and scale.
 *
 * @returns {{ width: number, height: number, columns: number, rows: number }}
 */
export function dashSize(settings, availW, availH) {
    const g = dashGeometry(availW, availH);
    const aw = Number.isFinite(availW) && availW > 0 ? Math.floor(availW) : 0;
    const ah = Number.isFinite(availH) && availH > 0 ? Math.floor(availH) : 0;
    const out = { ...g, rows: DASH.rows };
    const w = parseLength(settings?.width);
    const width = w ? resolveAxis(w, aw, DASH_LIMITS.minWidth) : null;
    if (width !== null) {
        out.width = width;
        const fit = Math.floor((width - 2 * DASH.pad) / DASH.tile);
        out.columns = Math.max(DASH.minColumns, Math.min(DASH_LIMITS.maxColumns, fit));
    }
    const h = parseLength(settings?.height);
    const height = h ? resolveAxis(h, ah, DASH_LIMITS.minHeight) : null;
    if (height !== null) {
        out.height = height;
        const fit = Math.floor((height - DASH.chrome) / DASH.rowH);
        out.rows = Math.max(1, Math.min(DASH_LIMITS.maxRows, fit));
    }
    return out;
}

/**
 * Where the Dash attaches to its bar. The Dash's near corner sits on the
 * bar's far edge, at the end nearest the launcher button.
 * `point` names the corner
 * of the bar surface the popover points at, `position` is the
 * Gtk.PositionType name, `align` the Gtk.Align name GTK reads to line the
 * popover up with that point, and `corner` the one Dash corner that is
 * rounded (the one touching neither the bar nor a screen edge).
 */
export function dashAttach(edge, atBottom = false) {
    if (atBottom && edge === 'left')
        return { position: 'RIGHT', align: 'END', point: 'bottom-right', corner: 'top-right' };
    if (atBottom && edge === 'right')
        return { position: 'LEFT', align: 'END', point: 'bottom-left', corner: 'top-left' };
    switch (edge) {
    case 'right':
        return { position: 'LEFT', align: 'START', point: 'top-left', corner: 'bottom-left' };
    case 'top':
        return { position: 'BOTTOM', align: 'START', point: 'bottom-left', corner: 'bottom-right' };
    case 'bottom':
        return { position: 'TOP', align: 'START', point: 'top-left', corner: 'top-right' };
    default:
        return { position: 'RIGHT', align: 'START', point: 'top-right', corner: 'bottom-right' };
    }
}

/**
 * The gap between the Dash and its bar in px. A bar that touches its screen edge
 * gets 0, and the Dash is glued to it. A bar that floats gets its own distance
 * to the edge, so the Dash floats beside it in the same way.
 */
export function dashGap(margin, edge) {
    const m = Number(margin?.[edge]);
    return m > 0 ? Math.min(24, Math.max(4, Math.round(m))) : 0;
}

/**
 * How many results each section shows. Home collapses every section to one
 * row and gives the rows left over to the last section, so the three rows
 * Unity shows are always filled. A section the user expanded ("See N more
 * results") shows everything up to its limit. A lens with one section shows
 * it whole.
 *
 * @param sections [{ id, total, limit? }]
 * @param opts { columns, rows, expanded: Set<id> }
 * @returns [{ id, shown, more }]
 */
export function planSections(sections, { columns = DASH.columns, rows = DASH.rows, expanded = new Set() } = {}) {
    const cols = Math.max(1, Math.floor(columns) || 1);
    const live = sections.filter((s) => s.total > 0);
    const out = [];
    let rowsLeft = Math.max(live.length, Math.floor(rows) || 1);
    live.forEach((s, i) => {
        const cap = Number.isFinite(s.limit) && s.limit >= 0 ? Math.min(s.total, s.limit) : s.total;
        let shown;
        if (live.length === 1 || expanded.has(s.id)) {
            shown = cap;
        } else {
            const last = i === live.length - 1;
            const r = last ? Math.max(1, rowsLeft) : 1;
            rowsLeft -= r;
            shown = Math.min(cap, r * cols);
        }
        // Only count what expanding can show, so the button never promises
        // results past the section's limit.
        out.push({ id: s.id, shown, more: cap - shown });
    });
    return out;
}

/** The kind a file belongs to in the Files filter, from its MIME type. */
export function fileKind(mime) {
    const m = typeof mime === 'string' ? mime : '';
    if (m === 'inode/directory') return 'folders';
    if (m.startsWith('image/')) return 'images';
    if (m.startsWith('audio/')) return 'audio';
    if (m.startsWith('video/')) return 'videos';
    if (m.startsWith('text/')
        || m === 'application/pdf'
        || m.startsWith('application/vnd.oasis.opendocument')
        || m.startsWith('application/vnd.openxmlformats-officedocument')
        || m === 'application/msword'
        || m === 'application/rtf') return 'documents';
    return 'other';
}

/**
 * The filters each lens offers in its "Filter results" column. Unity's Home
 * filters by result type, the Applications lens by menu category, and the
 * Files lens by file kind. A lens without filters hides the link.
 */
const FILE_FILTERS = [
    { id: 'documents', label: 'Documents' },
    { id: 'folders', label: 'Folders' },
    { id: 'images', label: 'Images' },
    { id: 'audio', label: 'Audio' },
    { id: 'videos', label: 'Videos' },
    { id: 'other', label: 'Other' },
];
export const LENS_FILTERS = Object.freeze({
    home: [
        { id: 'apps', label: 'Applications' },
        { id: 'files', label: 'Files and folders' },
        { id: 'videos', label: 'Videos' },
        { id: 'music', label: 'Music' },
        { id: 'photos', label: 'Photos' },
    ],
    apps: [
        { id: 'AudioVideo', label: 'Sound and video' },
        { id: 'Development', label: 'Development' },
        { id: 'Education', label: 'Education' },
        { id: 'Game', label: 'Games' },
        { id: 'Graphics', label: 'Graphics' },
        { id: 'Network', label: 'Internet' },
        { id: 'Office', label: 'Office' },
        { id: 'Science', label: 'Science' },
        { id: 'Settings', label: 'Settings' },
        { id: 'System', label: 'System' },
        { id: 'Utility', label: 'Accessories' },
    ],
    recent: FILE_FILTERS,
    files: FILE_FILTERS,
});

/** True when an app's .desktop Categories (a "A;B;" string) pass the filter. */
export function appPassesFilter(categories, selected) {
    if (!selected || selected.size === 0) return true;
    const cats = typeof categories === 'string' ? categories.split(';') : [];
    return cats.some((c) => selected.has(c));
}

/** True when a file passes the Files filter. */
export function filePassesFilter(mime, selected) {
    return !selected || selected.size === 0 || selected.has(fileKind(mime));
}

/** The files of several lists in order, each URI once. */
export function uniqueByUri(...lists) {
    const seen = new Set();
    const out = [];
    for (const list of lists) {
        for (const f of list) {
            if (!seen.has(f.uri)) {
                seen.add(f.uri);
                out.push(f);
            }
        }
    }
    return out;
}

/**
 * The newest `limit` rows that pass `keep`. Filter first, then cut, so an
 * older file that matches the search is not cut before the search runs.
 */
export function newestMatching(rows, keep, limit) {
    return rows.filter(keep).sort((a, b) => b.modified - a.modified).slice(0, limit);
}

const MEDIA_KINDS = new Set(['images', 'audio', 'videos']);

/** True for photos, songs and videos, which Home shows in their own sections. */
export function isMedia(mime) {
    return MEDIA_KINDS.has(fileKind(mime));
}

/**
 * What Home's "Files and folders" lists: recent files, then the Documents
 * folder, without media from either source.
 */
export function homeFilesItems(recent, documents) {
    return uniqueByUri(recent, documents).filter((f) => !isMedia(f.mime));
}

/**
 * Width and height from a PNG's IHDR header, or null when the bytes are not
 * a PNG. Read before decoding, so a small file that declares a huge picture
 * is turned down without allocating it.
 */
export function pngSize(bytes) {
    const sig = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    if (!bytes || bytes.length < 24) return null;
    for (let i = 0; i < 8; i++) if (bytes[i] !== sig[i]) return null;
    if (String.fromCharCode(bytes[12], bytes[13], bytes[14], bytes[15]) !== 'IHDR') return null;
    const u32 = (o) => ((bytes[o] << 24) | (bytes[o + 1] << 16) | (bytes[o + 2] << 8) | bytes[o + 3]) >>> 0;
    return { width: u32(16), height: u32(20) };
}

/**
 * A JPEG's size from its first bytes: the marker segments are walked to the
 * first SOFn segment, which holds [precision(1) height(2) width(2)]. null if
 * `bytes` is not a JPEG or ends before a SOFn.
 */
export function jpegSize(bytes) {
    if (!bytes || bytes.length < 4 || bytes[0] !== 0xff || bytes[1] !== 0xd8 || bytes[2] !== 0xff) return null;
    const u16 = (o) => (bytes[o] << 8) | bytes[o + 1];
    let i = 2;
    while (i + 4 <= bytes.length) {
        if (bytes[i] !== 0xff) return null;
        const marker = bytes[i + 1];
        if (marker === 0xff) { i += 1; continue; } // fill byte
        if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd8)) { i += 2; continue; } // no length
        if (marker === 0xd9 || marker === 0xda) return null; // end, or scan data before any SOFn
        const len = u16(i + 2);
        if (len < 2) return null;
        // SOF0 to SOF15, except DHT (C4), JPG (C8) and DAC (CC).
        if (marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc) {
            if (i + 9 > bytes.length) return null;
            return { width: u16(i + 7), height: u16(i + 5) };
        }
        i += 2 + len;
    }
    return null;
}

/**
 * The format and size an image declares in its first bytes, for PNG and
 * JPEG only; null for anything else, or if the header is not in `bytes`.
 */
export function imageHeader(bytes) {
    const png = pngSize(bytes);
    if (png) return { format: 'png', ...png };
    const jpeg = jpegSize(bytes);
    if (jpeg) return { format: 'jpeg', ...jpeg };
    return null;
}

/**
 * What the Files lens lists: every recent file, then the Documents folder,
 * kept to the chosen types. Recent photos, songs and videos stay in, so the
 * type filters can find them.
 */
export function filesLensItems(recent, documents, selected) {
    return uniqueByUri(recent, documents).filter((f) => filePassesFilter(f.mime, selected));
}

/**
 * The sections Home shows. No filter: recent files and installed apps, as
 * Unity's Home did. With type filters on, one section per chosen type.
 */
export function homeSections(selected) {
    if (!selected || selected.size === 0) return ['recent', 'apps'];
    return ['apps', 'files', 'videos', 'music', 'photos'].filter((id) => selected.has(id));
}

/** File names a folder's album cover usually has, checked in this order. */
const COVER_NAMES = Object.freeze([
    'cover.jpg', 'cover.png', 'folder.jpg', 'folder.png', 'front.jpg', 'front.png', 'album.jpg', 'albumart.jpg',
]);

/** Pick the album cover from a folder listing, matching names without case. */
export function pickCover(names) {
    const lower = new Map();
    for (const n of names) {
        if (typeof n === 'string' && !lower.has(n.toLowerCase())) lower.set(n.toLowerCase(), n);
    }
    for (const want of COVER_NAMES) {
        if (lower.has(want)) return lower.get(want);
    }
    return null;
}

/**
 * A map that keeps at most `cap` entries, and at most `maxCost` in total when
 * a `cost(value)` function is given, and drops the least recently used first.
 * An entry that alone costs more than `maxCost` is not kept: set() returns
 * false and leaves the other entries alone.
 */
export class Lru {
    constructor(cap, { maxCost = Infinity, cost = null } = {}) {
        this.cap = Math.max(1, Math.floor(cap) || 1);
        this.maxCost = maxCost;
        this.costOf = typeof cost === 'function' ? cost : () => 0;
        this.map = new Map(); // key -> { value, cost }
        this.total = 0;
    }

    get(key) {
        const e = this.map.get(key);
        if (!e) return undefined;
        this.map.delete(key);
        this.map.set(key, e);
        return e.value;
    }

    has(key) {
        return this.map.has(key);
    }

    set(key, value) {
        this.delete(key);
        const c = Math.max(0, Number(this.costOf(value)) || 0);
        if (c > this.maxCost) return false;
        this.map.set(key, { value, cost: c });
        this.total += c;
        while (this.map.size > 1 && (this.map.size > this.cap || this.total > this.maxCost)) {
            this.delete(this.map.keys().next().value);
        }
        return true;
    }

    delete(key) {
        const e = this.map.get(key);
        if (!e) return false;
        this.total -= e.cost;
        return this.map.delete(key);
    }

    get size() {
        return this.map.size;
    }

    clear() {
        this.map.clear();
        this.total = 0;
    }
}
