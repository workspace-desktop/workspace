// App icons for the grid, pre-scaled: one PNG per icon at the size the grid
// shows it (icon size times the screen scale), in
// $XDG_CACHE_HOME/theshell/grid/icons/. A cold start reads these instead of
// looking icons up in the icon theme: no theme index is loaded before the first
// frame, and each icon is decoded at the size shown, not at the size the app
// ships (often 256 or 512 px, a megabyte of pixels each).
//
// Per-icon PNG files rather than one atlas: an icon that changes rewrites one
// small file, a page loads only its own icons, and GTK decodes PNG itself
// (Gdk.Texture.new_from_filename) with no slicing step. 200 icons at 96 px are
// about 1.5 MB on disk.
//
// A file is named by a hash of the icon (its names or file), the icon theme
// and the pixel size, so a theme or scale change simply misses. After the first
// frame, refresh() checks each shown icon against the theme's file: a missing
// or older cache file is rendered again, for the next open.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gdk from 'gi://Gdk?version=4.0';
import Gtk from 'gi://Gtk?version=4.0';
import Graphene from 'gi://Graphene';

import { cacheDir, iconOf } from './cache-io.js';

const ICON_DIR_NAME = 'icons';
/** Cached icons rendered per idle run, so a refresh never blocks for long. */
const RENDER_BATCH = 6;
/** Larger PNGs than this are not read (a cached icon is about 10 KB). */
const MAX_ICON_BYTES = 512 * 1024;

export function iconDir() {
    return GLib.build_filenamev([cacheDir(), ICON_DIR_NAME]);
}

let themeName = null;
function currentTheme() {
    if (themeName === null) {
        themeName = Gtk.Settings.get_default()?.gtk_icon_theme_name ?? '';
        Gtk.Settings.get_default()?.connect('notify::gtk-icon-theme-name', () => {
            themeName = Gtk.Settings.get_default()?.gtk_icon_theme_name ?? '';
        });
    }
    return themeName;
}

/**
 * The scale icons are cached at: the largest screen scale, rounded up. Known
 * before the window maps, so the first frame can use the cache; a smaller
 * screen shows the icon slightly downscaled.
 */
export function iconScale() {
    const display = Gdk.Display.get_default();
    let scale = 1;
    const monitors = display?.get_monitors();
    for (let i = 0; monitors && i < monitors.get_n_items(); i++) {
        const m = monitors.get_item(i);
        const s = typeof m.get_scale === 'function' ? m.get_scale() : m.get_scale_factor();
        if (Number.isFinite(s) && s > scale) scale = s;
    }
    return Math.min(4, Math.ceil(scale));
}

function cachePathFor(entry, px) {
    const key = GLib.compute_checksum_for_string(
        GLib.ChecksumType.SHA256, `${JSON.stringify(entry)}|${currentTheme()}|${px}`, -1);
    return GLib.build_filenamev([iconDir(), `${key.slice(0, 32)}.png`]);
}

// The modification time of `path` in seconds, or -1.
function mtimeOf(path, flags = Gio.FileQueryInfoFlags.NONE) {
    try {
        return Gio.File.new_for_path(path).query_info('time::modified', flags, null)
            .get_attribute_uint64('time::modified');
    } catch (e) {
        return -1;
    }
}

/**
 * The cached texture for `icon` at `size` logical px on screens of `scale`, or
 * null when there is none yet (or it is not a plain, small file). Reads one
 * PNG; never looks at the icon theme.
 */
export function cachedTexture(icon, size, scale) {
    const entry = iconOf(icon);
    if (!entry) return null;
    const path = cachePathFor(entry, size * scale);
    try {
        const info = Gio.File.new_for_path(path).query_info(
            'standard::type,standard::size', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_size() > MAX_ICON_BYTES) return null;
        const [, bytes] = GLib.file_get_contents(path);
        // A file of another size was not written by us for this key. The size is
        // read from the header: decoding a small file can take gigabytes.
        if (isPngOfSize(bytes, size * scale)) return Gdk.Texture.new_from_bytes(bytes);
        GLib.unlink(path);
    } catch (e) {
        GLib.unlink(path); // missing, or it breaks off: refresh() writes it again
    }
    return null;
}

// Whether `b` starts as a PNG of `px` by `px`.
function isPngOfSize(b, px) {
    if (b.length < 24 || [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a].some((v, i) => b[i] !== v)) return false;
    const head = new DataView(b.buffer, b.byteOffset);
    return head.getUint32(12) === 0x49484452 && head.getUint32(16) === px && head.getUint32(20) === px;
}

// Which theme file each cached icon was rendered from, by cache file name:
// an app whose icon later appears in the theme (or moves) is rendered again
// even when the new file is older than the cached one.
function indexPath() {
    return GLib.build_filenamev([iconDir(), 'index.json']);
}
function readIndex() {
    try {
        const [, bytes] = GLib.file_get_contents(indexPath());
        if (bytes.length > MAX_ICON_BYTES * 4) return {};
        const raw = JSON.parse(new TextDecoder().decode(bytes));
        if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return {};
        const out = {};
        for (const [k, v] of Object.entries(raw)) {
            if (/^[0-9a-f]{32}\.png$/.test(k) && typeof v === 'string' && v.length <= 4096) out[k] = v;
        }
        return out;
    } catch (e) {
        return {};
    }
}

// More files than this (theme and scale changes leave old ones behind) and
// the folder is emptied; it fills again as icons are shown.
const MAX_ICON_FILES = 2000;
function pruneIfFull() {
    let en = null;
    try {
        const dir = Gio.File.new_for_path(iconDir());
        en = dir.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        const names = [];
        let fi;
        while ((fi = en.next_file(null)) !== null) {
            names.push(fi.get_name());
            if (names.length > MAX_ICON_FILES * 2) break;
        }
        if (names.length <= MAX_ICON_FILES) return false;
        for (const n of names) {
            if (/^[0-9a-f]{32}\.png$/.test(n) || n === 'index.json') GLib.unlink(dir.get_child(n).get_path());
        }
        return true;
    } catch (e) {
        return false;
    } finally {
        try {
            en?.close(null);
        } catch (e) { /* closed */ }
    }
}

/**
 * Check the cached icons for `icons` (GIcons shown at `size`): render the
 * missing ones, those older than their theme file and those whose theme file
 * changed, a few per idle run, with `renderer` (the window's). Changes only
 * the cache, for the next open.
 */
// The icons waiting for a check; one idle source works through them.
let todo = [];
const queued = new Set();
let running = false;

export function refresh(icons, size, scale, renderer) {
    const px = size * scale;
    for (const icon of icons) {
        const entry = iconOf(icon);
        if (!entry) continue;
        const path = cachePathFor(entry, px);
        if (queued.has(path)) continue;
        queued.add(path);
        todo.push({ icon, path, size, scale, px });
    }
    if (!todo.length || running) return;
    try {
        GLib.mkdir_with_parents(iconDir(), 0o700);
    } catch (e) {
        todo = [];
        queued.clear();
        return;
    }
    running = true;
    const index = pruneIfFull() ? {} : readIndex();
    let indexChanged = false;
    const theme = Gtk.IconTheme.get_for_display(Gdk.Display.get_default());
    GLib.idle_add(GLib.PRIORITY_LOW, () => {
        for (let n = 0; n < RENDER_BATCH && todo.length; n++) {
            const { icon, path, size, scale, px } = todo.shift();
            queued.delete(path);
            const name = GLib.path_get_basename(path);
            try {
                const paintable = theme.lookup_by_gicon(icon, size, scale, Gtk.TextDirection.NONE, 0);
                const source = paintable.get_file()?.get_path() ?? '';
                const cached = mtimeOf(path, Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS);
                const sourceTime = source ? mtimeOf(source) : -1;
                if (cached >= 0 && index[name] === source && sourceTime <= cached) continue;
                const snap = Gtk.Snapshot.new();
                paintable.snapshot(snap, px, px);
                const node = snap.to_node();
                if (!node) continue;
                const texture = renderer.render_texture(node, new Graphene.Rect({
                    origin: new Graphene.Point({ x: 0, y: 0 }), size: new Graphene.Size({ width: px, height: px }),
                }));
                // Without ONLY_EXISTING each new file waits for the disk. A file that a
                // power cut breaks is written again.
                GLib.file_set_contents_full(path, texture.save_to_png_bytes().toArray(),
                    GLib.FileSetContentsFlags.CONSISTENT | GLib.FileSetContentsFlags.ONLY_EXISTING, 0o600);
                index[name] = source;
                indexChanged = true;
            } catch (e) {
                // This icon stays uncached; the theme draws it on each open.
            }
        }
        if (todo.length) return GLib.SOURCE_CONTINUE;
        running = false;
        if (indexChanged) {
            try {
                GLib.file_set_contents_full(indexPath(), new TextEncoder().encode(JSON.stringify(index)),
                    GLib.FileSetContentsFlags.CONSISTENT, 0o600);
            } catch (e) { /* rendered again next time */ }
        }
        return GLib.SOURCE_REMOVE;
    });
}
