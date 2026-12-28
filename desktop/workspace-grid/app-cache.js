// The app grid's on-disk app list: what a cold start needs for its first frame
// without scanning every desktop entry. Pure (no gi imports), so node tests can
// drive it; cache-io.js does the file and GIO work.
//
// The file is JSON:
//   { "version": 2, "fingerprint": "<string>",
//     "apps": [ { "id", "name", "kind", "mtime", "icon", "search", "desktopId" | "path", "images" } ] }
// `search` holds the app's normalised search fields (workspace-launcher/app-search.js),
// so a search on a cached list does not read every desktop entry again.
// It holds no command lines. A cached desktop app launches by reading its
// desktop entry again through its desktop id, and a cached AppImage goes
// through the same checks as one found by a scan, so editing the file can at
// worst list an app wrongly, never run something the scan would not.

import { cleanSearchFields } from '../workspace-launcher/app-search.js';

export const CACHE_VERSION = 2;
/** Files larger than this are not read at all. Room for the search fields. */
export const MAX_CACHE_BYTES = 4 * 1024 * 1024;
/** More entries than this make the file invalid. */
export const MAX_APPS = 4096;

const KINDS = new Set(['app', 'native', 'flatpak', 'snap', 'appimage']);
const MAX_STR = 4096;
const MAX_NAME = 512;
const MAX_IMAGES = 16;
const MAX_ICON_NAMES = 16;
// A themed icon name or a desktop id: one file name, no folders.
const FILE_NAME = /^[^/\0\n]{1,255}$/;
const isFileName = (v) => typeof v === 'string' && FILE_NAME.test(v) && v !== '.' && v !== '..';

const isStr = (v, max = MAX_STR) => typeof v === 'string' && v.length > 0 && v.length <= max && !v.includes('\0');
const isAbs = (v) => isStr(v) && v.startsWith('/') && !v.split('/').includes('..');
const dirOf = (p) => p.slice(0, p.lastIndexOf('/')) || '/';

/**
 * The fingerprint of the app world a list was built from: every desktop-entry
 * folder and AppImage folder with its mtime (null when missing), and the
 * language, which picks the names. Any change of a folder's entries changes
 * its mtime. An entry edited in place does not, so the grid still rescans
 * after its first frame and rewrites the file when the list differs.
 */
export function fingerprintOf(dirStats, language, accent = '') {
    const parts = dirStats.map(([dir, mtime]) => `${dir}=${mtime === null ? '-' : mtime}`);
    const prefix = accent ? `${accent}|` : '';
    return `${prefix}${language || ''}|${parts.join('|')}`;
}

// The cached form of an icon: { names } for a themed icon, { file } for an
// absolute file path, or null. Anything else (an emblemed or bytes icon) is
// not cached; such an app shows the generic icon until the rescan.
export function iconEntry(icon) {
    if (!icon || typeof icon !== 'object') return null;
    if (Array.isArray(icon.names)) {
        const names = icon.names.filter(isFileName).slice(0, MAX_ICON_NAMES);
        return names.length ? { names } : null;
    }
    if (isAbs(icon.file)) return { file: icon.file };
    return null;
}

/**
 * The JSON text for `apps`, each { id, name, kind, mtime, icon: {names}|{file}|null,
 * search, desktopId?, path?, images? }, or null when one of them cannot be cached (an
 * unusual id, too many apps, a file over the size limit). A list missing an app
 * would show without it and then change after the rescan, so such a list is
 * not cached at all and every open scans, as before the cache.
 */
export function serializeCache(apps, fingerprint) {
    if (apps.length > MAX_APPS) return null;
    const out = [];
    for (const a of apps) {
        const e = cleanEntry(a, null);
        if (!e) return null;
        out.push(e);
    }
    const text = `${JSON.stringify({ version: CACHE_VERSION, fingerprint, apps: out })}\n`;
    return new TextEncoder().encode(text).length <= MAX_CACHE_BYTES ? text : null;
}

// One entry checked and copied field by field, or null. `appImageDirs`, when
// given, is where an AppImage entry's file must sit (top level).
function cleanEntry(raw, appImageDirs) {
    if (!raw || typeof raw !== 'object') return null;
    const { id, name, kind } = raw;
    if (!isStr(id) || !isStr(name, MAX_NAME) || !KINDS.has(kind)) return null;
    const mtime = Number.isFinite(raw.mtime) && raw.mtime >= 0 ? Math.floor(raw.mtime) : 0;
    const icon = raw.icon === null || raw.icon === undefined ? null : iconEntry(raw.icon);
    const search = cleanSearchFields(raw.search);
    if (!search) return null;
    if (id.startsWith('desktop:')) {
        const desktopId = id.slice('desktop:'.length);
        if (!isFileName(desktopId) || !desktopId.endsWith('.desktop')) return null;
        const images = Array.isArray(raw.images) ? raw.images.filter(isAbs).slice(0, MAX_IMAGES) : [];
        return { id, name, kind, mtime, icon, search, desktopId, images };
    }
    if (id.startsWith('appimage:')) {
        const path = id.slice('appimage:'.length);
        if (kind !== 'appimage' || !isAbs(path)) return null;
        if (appImageDirs && !appImageDirs.includes(dirOf(path))) return null;
        // ~/.local/bin holds other programs too, and a scan never lists those.
        if (!/[^/]\.appimage$/i.test(path)) return null;
        return { id, name, kind, mtime, icon, search, path };
    }
    return null;
}

/**
 * The cached app entries in `text`, or null when the text is not a valid cache
 * for `fingerprint`: unparseable, another version, another fingerprint, too
 * many entries, or any entry that fails its checks (a file with one bad entry
 * was not written by us, so none of it is trusted).
 */
export function parseCache(text, fingerprint, { appImageDirs = null } = {}) {
    if (typeof text !== 'string' || text.length > MAX_CACHE_BYTES) return null;
    let raw;
    try {
        raw = JSON.parse(text);
    } catch (e) {
        return null;
    }
    if (!raw || typeof raw !== 'object' || raw.version !== CACHE_VERSION) return null;
    if (raw.fingerprint !== fingerprint) return null;
    if (!Array.isArray(raw.apps) || raw.apps.length > MAX_APPS) return null;
    const out = [];
    const ids = new Set();
    for (const a of raw.apps) {
        const e = cleanEntry(a, appImageDirs);
        if (!e || ids.has(e.id)) return null;
        ids.add(e.id);
        out.push(e);
    }
    return out;
}

/** Whether two entry lists (as serializeCache writes them) show the same grid. */
export function sameEntries(a, b) {
    if (a.length !== b.length) return false;
    for (let i = 0; i < a.length; i++) {
        const x = a[i];
        const y = b[i];
        if (x.id !== y.id || x.name !== y.name || x.kind !== y.kind || x.mtime !== y.mtime) return false;
        if (JSON.stringify(x.icon) !== JSON.stringify(y.icon)) return false;
        if (JSON.stringify(x.images || []) !== JSON.stringify(y.images || [])) return false;
        if (JSON.stringify(x.search) !== JSON.stringify(y.search)) return false;
    }
    return true;
}
