// Appearance: style (theme picker with color swatches, color scheme, accent
// color), translucency, wallpaper preview and grid, desktop icons, and window
// styling. Writes the same hot-reloaded files as before: theme.css and
// config.json.

import Cairo from 'cairo';
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import { imagePixels } from '../lib/image.js';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import GObject from 'gi://GObject';
import Graphene from 'gi://Graphene';
import Gsk from 'gi://Gsk?version=4.0';

import {
    page, group, row, comboRow, switchRow, spinRow, sliderRow, dim, readFile, writeConfigPatch, mutateConfig, ROOT,
    debounce, shellConfig, patchShell, watchBlurActive, activeConfig, segmentedControl, addRow, clearCard, isPlainObject, saveGuard,
} from '../lib/widgets.js';
import { ACCENT_MARK, DEFAULT_ACCENT, accentIsThemes, shellForTheme } from '../../workspace-theme/accent.js';
import { bundledThemeFile, THEME_ACCENTS } from '../../workspace-theme/bundled.js';
import { MAX_TRANSPARENCY, MIN_STRENGTH, MAX_STRENGTH, mergeShell, shellTranslucency } from '../../workspace-theme/translucency.js';
import { curveFromConfig } from '../../workspace-theme/easing.js';
import { changeLook, switchStyle } from '../../workspace-theme/style-switch.js';
import { gtkRow, qtRow } from '../../workspace-theme/app-styles.js';
import { findConflicts } from '../../workspace-theme/app-styles-io.js';
import { holdClicks } from '../../workspace-theme/clicks.js';
import { BUTTON_SETS, LAYOUT_KEY, changeLayout, layoutChoice, layoutSettings } from '../../workspace-theme/window-buttons.js';
import { pathTip } from '../../workspace-theme/tooltip.js';
import { trialApply } from '../lib/trial.js';
import { writeSettings } from '../../workspace-theme/config-path.js';
import { packLabels, showsPlain, unpickedPictures, wallpaperPacks } from '../../workspace-theme/wallpapers.js';
import { modePick, modeTag, plainDesktop, themedPair, withPick } from '../lib/mode-pick.js';

/**
 * The `wallpaper.folder` value after "Choose Folder" picks `path` for both themes.
 * The slideshow settings (rotation, interval, fade) live in the same object, and
 * patchWp merges only the top level of `wallpaper`, so they have to be carried over
 * here or the pick resets them. A legacy string folder has none to keep.
 */
export function folderWithPath(current, path) {
    const keep = current && typeof current === 'object' && !Array.isArray(current) ? current : {};
    return { ...keep, light: path, dark: path };
}

const obj = (v) => (isPlainObject(v) ? v : {});

/**
 * The wallpaper that light and dark mode use in one scope (screen connector or null
 * for all, 0-based workspace index or null for all). Both are null when there is none.
 */
export function currentWallpapers(wpConfig, { screen = null, workspace = null } = {}) {
    const w = obj(wpConfig);
    // Global folder mode draws from a folder rather than a single image.
    // Per-workspace overrides still win over folder mode.
    if (workspace === null && w.source === 'folder') return { light: null, dark: null };
    const scope = workspace === null ? w : obj(obj(w.workspaces)[String(workspace)]);
    return themedPair(screen === null ? scope.default : obj(scope.outputs)[screen]);
}

/**
 * The wallpaper that light and dark mode show in one scope. A scope without a picture of
 * its own takes the next one the desktop asks: the workspace, the screen, every screen,
 * and last `unpicked`, what unpickedPictures() says for this config.
 */
export function shownWallpapers(wpConfig, { screen = null, workspace = null } = {}, unpicked = null) {
    const scopes = [{ screen }, {}];
    if (workspace !== null) scopes.unshift({ screen, workspace }, { workspace });
    return scopes.map((scope) => currentWallpapers(wpConfig, scope)).find((now) => now.light)
        ?? unpicked ?? { light: null, dark: null };
}

/**
 * The wallpaper config without the picture of one screen. If the other screens only kept
 * the picture of a package meanwhile (`from_package`), nobody has picked one any more.
 */
export function withoutScreen(wpConfig, screen) {
    const w = obj(wpConfig);
    const outputs = { ...obj(w.outputs) };
    delete outputs[screen];
    // patchWp merges, so a key that goes has to be there without a value.
    if (Object.keys(outputs).length) return { ...w, outputs };
    const all = themedPair(w.default);
    const pack = themedPair(w.from_package);
    const kept = w.source === 'image' && pack.light && all.light === pack.light && all.dark === pack.dark;
    return { ...w, outputs: undefined, ...(kept ? { source: undefined, default: undefined, from_package: undefined } : {}) };
}

/**
 * Every image path the wallpaper config names, in any scope and either mode.
 */
export function configuredWallpaperPaths(wpConfig) {
    const out = new Set();
    const add = (entry) => {
        if (typeof entry === 'string') {
            if (entry) out.add(entry);
            return;
        }
        for (const k of ['light', 'dark']) {
            const v = obj(entry)[k];
            if (typeof v === 'string' && v) out.add(v);
        }
    };
    const scope = (sc) => {
        add(obj(sc).default);
        for (const v of Object.values(obj(obj(sc).outputs))) add(v);
    };
    const w = obj(wpConfig);
    scope(w);
    for (const sc of Object.values(obj(w.workspaces))) scope(sc);
    return out;
}

/** How many unused out-of-scan wallpaper tiles the grid keeps. */
const EXTRA_TILE_LIMIT = 8;

/**
 * Which out-of-scan tiles to drop. `order` lists their paths, least recently used
 * first. Paths in `keep` (the ones the config uses) always stay and do not count
 * toward `limit`. Of the rest, the `limit` most recent stay.
 */
export function extraTilesToEvict(order, keep, limit = EXTRA_TILE_LIMIT) {
    const evict = [];
    let kept = 0;
    for (let i = order.length - 1; i >= 0; i--) {
        const path = order[i];
        if (keep.has(path)) continue;
        if (kept < limit) kept++;
        else evict.push(path);
    }
    return evict;
}

const THEME_TARGET =
    GLib.getenv('WORKSPACE_THEME') ||
    GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'theme.css']);

// Accent palette loaded from config/ so Settings and the first-run wizard offer the same colors.
const ACCENT_FALLBACK = [
    ['#3584e4', 'Blue'], ['#9141ac', 'Purple'], ['#3a944a', 'Green'], ['#ed5b00', 'Orange'],
];
function loadAccents(raw) {
    try {
        const data = raw ? JSON.parse(raw) : null;
        const list = data && Array.isArray(data.accents) ? data.accents : [];
        const clean = list
            .filter((a) => a && typeof a.hex === 'string' && /^#[0-9a-fA-F]{6}$/.test(a.hex))
            .map((a) => [a.hex, typeof a.name === 'string' && a.name ? a.name : a.hex]);
        if (clean.length) return clean;
    } catch (e) {
        // Unreadable or not JSON. Fall through to the built-in list rather than
        // leaving the page with no colours at all.
    }
    return ACCENT_FALLBACK;
}

/**
 * The text colour for an accent fill: white, unless white has less than 3:1 WCAG
 * contrast on `hex`, then black. Picking whichever contrasts more would turn the
 * text on the stock blue and orange black, so white stays while it is readable.
 * On a pale accent such as #ffffff, white text would disappear.
 */
export function accentForeground(hex) {
    if (typeof hex !== 'string' || !/^#[0-9a-fA-F]{6}$/.test(hex)) return '#ffffff';
    const lin = (i) => {
        const c = parseInt(hex.slice(i, i + 2), 16) / 255;
        return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
    };
    const l = 0.2126 * lin(1) + 0.7152 * lin(3) + 0.0722 * lin(5);
    return 1.05 / (l + 0.05) >= 3 ? '#ffffff' : '#000000';
}

export async function croppedTextureAsync(path, w, h, cancellable = null, { maxDecode = 1024 } = {}) {
    const width = Math.max(1, Math.round(w));
    const height = Math.max(1, Math.round(h));
    const bytes = await imagePixels(path, width, height, cancellable, maxDecode);
    return Gdk.MemoryTexture.new(width, height, Gdk.MemoryFormat.R8G8B8A8, bytes, width * 4);
}

/**
 * The connectors we can set a wallpaper for, in layout order.
 *
 * Reads the Core's Outputs1.GetState asynchronously so opening Appearance
 * never waits on D-Bus. Mirrors are dropped because setting a wallpaper on a
 * mirror targets the screen it mirrors.
 */
function listScreensAsync(cancellable = null) {
    return new Promise((resolve) => {
        try {
            Gio.DBus.session.call(
                'org.workspacedesktop.Core', '/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1',
                'GetState', null, new GLib.VariantType('(s)'),
                Gio.DBusCallFlags.NO_AUTO_START, 3000, cancellable,
                (bus, res) => {
                    try {
                        const [json] = bus.call_finish(res).deep_unpack();
                        const state = JSON.parse(json);
                        const out = (state.outputs || [])
                            .filter((o) => o && o.name && o.enabled !== false && !o.mirror_of)
                            .sort((a, b) => (a.x || 0) - (b.x || 0) || (a.y || 0) - (b.y || 0))
                            .map((o) => ({
                                name: o.name,
                                label: [o.make, o.model].filter(Boolean).join(' ').trim() || o.name,
                            }));
                        resolve(out);
                    } catch (e) {
                        resolve([]);
                    }
                });
        } catch (e) {
            resolve([]);
        }
    });
}

/** How many workspaces exist, queried asynchronously so the picker offers the real ones. */
function workspaceCountAsync(cancellable = null) {
    return new Promise((resolve) => {
        try {
            Gio.DBus.session.call(
                'org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces', 'org.freedesktop.DBus.Properties',
                'Get', new GLib.Variant('(ss)', ['org.workspacedesktop.Workspaces1', 'WorkspaceCount']),
                new GLib.VariantType('(v)'),
                Gio.DBusCallFlags.NO_AUTO_START, 2000, cancellable,
                (bus, res) => {
                    try {
                        const n = bus.call_finish(res).deep_unpack()[0].deep_unpack();
                        resolve(Number.isFinite(n) && n > 0 ? Math.min(n, 32) : 0);
                    } catch (e) {
                        resolve(0);
                    }
                });
        } catch (e) {
            resolve(0);
        }
    });
}

const IMG_EXTS = ['.jpg', '.jpeg', '.png', '.webp'];
const MAX_WALLPAPERS = 60;

function enumerateDirAsync(dir, cancellable) {
    return new Promise((resolve) => {
        if (cancellable?.is_cancelled()) {
            resolve([]);
            return;
        }
        const file = Gio.File.new_for_path(dir);
        file.enumerate_children_async(
            'standard::name,standard::type', Gio.FileQueryInfoFlags.NONE,
            GLib.PRIORITY_DEFAULT_IDLE, cancellable,
            (f, res) => {
                let en;
                try {
                    en = f.enumerate_children_finish(res);
                } catch (e) {
                    resolve([]);
                    return;
                }
                const entries = [];
                const nextBatch = () => {
                    if (cancellable?.is_cancelled()) {
                        try { en.close_async(GLib.PRIORITY_LOW, null, null); } catch (_ce) { /* ignore */ }
                        resolve(entries);
                        return;
                    }
                    en.next_files_async(64, GLib.PRIORITY_DEFAULT_IDLE, cancellable, (eObj, r2) => {
                        let list;
                        try {
                            list = eObj.next_files_finish(r2);
                        } catch (err) {
                            // Close even when next_files fails mid-walk, or the handle leaks.
                            try { en.close_async(GLib.PRIORITY_LOW, null, null); } catch (_ce) { /* ignore */ }
                            resolve(entries);
                            return;
                        }
                        if (!list || list.length === 0) {
                            try { en.close_async(GLib.PRIORITY_LOW, null, null); } catch (_ce) { /* ignore */ }
                            resolve(entries);
                            return;
                        }
                        for (const info of list) {
                            // get_name() throws on a filename that is not valid
                            // UTF-8. Skip that entry; a throw here would leave the
                            // promise unsettled and the whole grid empty.
                            try {
                                entries.push({ name: info.get_name(), type: info.get_file_type() });
                            } catch (_ne) { /* unreadable name: skip */ }
                        }
                        try {
                            nextBatch();
                        } catch (_be) {
                            try { en.close_async(GLib.PRIORITY_LOW, null, null); } catch (_ce) { /* ignore */ }
                            resolve(entries);
                        }
                    });
                };
                nextBatch();
            });
    });
}

export async function listWallpapersAsync(dirs, cancellable = null, { max = MAX_WALLPAPERS, skip = null } = {}) {
    const MAX = Math.max(0, max);
    const out = [];
    const seen = new Set();

    const scanDir = async (dir, depth) => {
        // Depth 1 recursion: distros keep images in subdirs of
        // /usr/share/backgrounds (gnome/, archlinux/, ...). A flat scan finds
        // nothing on a stock install.
        if (out.length >= MAX || cancellable?.is_cancelled()) return;
        const entries = await enumerateDirAsync(dir, cancellable);
        entries.sort((a, b) => a.name.localeCompare(b.name));
        const subdirs = [];
        for (const entry of entries) {
            if (out.length >= MAX || cancellable?.is_cancelled()) return;
            if (entry.type === Gio.FileType.DIRECTORY && depth > 0) {
                subdirs.push(GLib.build_filenamev([dir, entry.name]));
            } else if (entry.type === Gio.FileType.REGULAR
                && IMG_EXTS.some((ext) => entry.name.toLowerCase().endsWith(ext))) {
                const full = GLib.build_filenamev([dir, entry.name]);
                if (seen.has(full)) continue;
                seen.add(full);
                if (!await skip?.(full, cancellable)) out.push(full);
            }
        }
        for (const sub of subdirs) {
            if (out.length >= MAX || cancellable?.is_cancelled()) return;
            await scanDir(sub, depth - 1);
        }
    };

    for (const dir of dirs) {
        if (out.length >= MAX || cancellable?.is_cancelled()) break;
        await scanDir(dir, 1);
    }
    return out;
}

// Folder-name variants people use (Wallpaper vs Wallpapers vs lowercase) all count;
// an empty grid because of an 's' is a bug report. The first setup reads these too.
const SYSTEM_WP_DIRS = ['/usr/share/backgrounds'];
const USER_WP_DIRS = ['Wallpapers', 'Wallpaper', 'wallpapers', 'wallpaper', 'wallpaper-dark']
    .map((d) => GLib.build_filenamev([GLib.get_home_dir(), 'Pictures', d]));

// A picture of the system is a wallpaper from this many pixels on its larger side.
const SMALLEST = 640;

/**
 * Whether a picture is only a small pattern, such as GNOME's 256 pixels wide "vnc-l.png".
 * A PNG file has its size in the first 24 bytes. Other formats need a decoder, which takes
 * a tenth of a second for each file on some systems, so they count as pictures.
 */
function isPattern(path, cancellable) {
    if (!path.toLowerCase().endsWith('.png')) return false;
    return new Promise((resolve) => Gio.File.new_for_path(path).read_async(GLib.PRIORITY_DEFAULT, cancellable, (file, opened) => {
        try {
            const stream = file.read_finish(opened);
            stream.read_bytes_async(24, GLib.PRIORITY_DEFAULT, cancellable, (_src, res) => {
                try {
                    const head = stream.read_bytes_finish(res).toArray();
                    const view = new DataView(head.buffer, head.byteOffset, head.byteLength);
                    // The four letters "\x89PNG", then width and height.
                    resolve(view.getUint32(0) === 0x89504e47 && Math.max(view.getUint32(16), view.getUint32(20)) < SMALLEST);
                } catch (e) {
                    resolve(false); // the tile finds out whether it can be read
                }
                stream.close_async(GLib.PRIORITY_LOW, null, null);
            });
        } catch (e) {
            resolve(false);
        }
    }));
}

/**
 * Scan the user's wallpaper folders and the system ones, within one limit of `max`
 * images, and return system images first, then the user's. Small patterns of the system
 * are left out.
 *
 * The user's folders are scanned first. A distro that ships more than `max`
 * backgrounds would otherwise fill the limit before ~/Pictures/Wallpapers is read,
 * and the pictures the user put there on purpose would never appear.
 */
export async function scanWallpaperDirsAsync(userDirs, systemDirs, cancellable = null, max = MAX_WALLPAPERS) {
    const user = await listWallpapersAsync(userDirs, cancellable, { max });
    const userSet = new Set(user);
    const system = await listWallpapersAsync(systemDirs, cancellable, { max: max - user.length, skip: isPattern });
    return [...system.filter((p) => !userSet.has(p)), ...user];
}

/** The pictures to choose from. Those of the wallpaper packages come first and take at most half of `max`. */
export async function offeredWallpapers(packs, cancellable = null, max = MAX_WALLPAPERS) {
    const packed = [...new Set(packs.flatMap((p) => p.pictures.map((w) => w.path)))].slice(0, Math.ceil(max / 2));
    const found = await scanWallpaperDirsAsync(USER_WP_DIRS, SYSTEM_WP_DIRS, cancellable, max - packed.length);
    return [...new Set([...packed, ...found])];
}

/**
 * The shape of the screen, as a width/height ratio.
 *
 * Wallpaper thumbnails and the preview are drawn at this ratio so they are small
 * pictures of the desktop. Showing the same image as a square in one place and a
 * sliver in another is showing two different crops and calling both the wallpaper.
 *
 * "The screen" means the one this window is on. That cannot be known until the window
 * is mapped, so the page is built against the largest monitor (the desk's main screen,
 * near enough) and re-shaped on map. Taking monitor zero instead looked right until it
 * met a three-monitor desk with a portrait panel first in the list, and shaped every
 * thumbnail 9:16.
 */
const DEFAULT_ASPECT = 16 / 9;
function monitorList() {
    try {
        const display = Gdk.Display.get_default();
        const monitors = display ? display.get_monitors() : null;
        const n = monitors ? monitors.get_n_items() : 0;
        const out = [];
        for (let i = 0; i < n; i++) {
            const geo = monitors.get_item(i).get_geometry();
            if (geo && geo.width > 0 && geo.height > 0) out.push(geo);
        }
        return out;
    } catch (e) {
        return [];
    }
}
function screenAspect() {
    let best = null;
    for (const geo of monitorList()) {
        if (!best || geo.width * geo.height > best.width * best.height) best = geo;
    }
    return best ? best.width / best.height : DEFAULT_ASPECT;
}
/** The ratio of the monitor `widget` is displayed on, or null while it is on none. */
function aspectUnder(widget) {
    try {
        const root = widget ? widget.get_root() : null;
        const surface = root ? root.get_surface() : null;
        const display = Gdk.Display.get_default();
        if (!surface || !display) return null;
        const geo = display.get_monitor_at_surface(surface)?.get_geometry();
        return geo && geo.width > 0 && geo.height > 0 ? geo.width / geo.height : null;
    } catch (e) {
        return null;
    }
}

/**
 * Layout manager that keeps a wallpaper tile at a fixed width/height ratio
 * without letting a HiDPI texture's pixel dimensions inflate the cell's natural
 * width. Gtk.FlowBox decides column count from each child's natural width, so
 * pinning natural width in logical pixels keeps 3 to 5 columns across scale
 * factors and while textures load.
 */
const TILE_MIN_W = 88;
const TILE_NAT_W = 118;
const TileAspectLayout = GObject.registerClass(class WallpaperTileAspectLayout extends Gtk.LayoutManager {
    _init(aspect, minW = TILE_MIN_W, natW = TILE_NAT_W) {
        super._init();
        this._aspect = aspect;
        this._minW = minW;
        this._natW = natW;
    }

    setAspect(aspect) {
        if (Math.abs(aspect - this._aspect) < 0.001) return;
        this._aspect = aspect;
        this.layout_changed();
    }

    vfunc_get_request_mode(_widget) {
        return Gtk.SizeRequestMode.HEIGHT_FOR_WIDTH;
    }

    vfunc_measure(widget, orientation, forSize) {
        const child = widget.get_first_child();
        if (orientation === Gtk.Orientation.HORIZONTAL) {
            let childMin = 0;
            if (child && child.should_layout()) {
                [childMin] = child.measure(Gtk.Orientation.HORIZONTAL, -1);
            }
            const min = Math.max(this._minW, childMin);
            const nat = Math.max(min, this._natW);
            return [min, nat, -1, -1];
        }
        const w = forSize >= 0 ? forSize : this._natW;
        const targetH = Math.max(1, Math.round(w / this._aspect));
        let childMinH = 0;
        if (child && child.should_layout()) {
            [childMinH] = child.measure(Gtk.Orientation.VERTICAL, w);
        }
        const h = Math.max(targetH, childMinH);
        return [h, h, -1, -1];
    }

    vfunc_allocate(widget, width, height, baseline) {
        const child = widget.get_first_child();
        if (child && child.should_layout()) {
            child.allocate(width, height, baseline, null);
        }
    }
});

/**
 * Layout manager for the main wallpaper preview: fills the card width at the
 * screen aspect ratio up to `maxH`, and centers horizontally on portrait
 * screens. Reserves the exact final size while the async decode runs so the
 * page does not jump when the image arrives.
 */
const PREVIEW_H = 190;
const PREVIEW_MAX_H = 365;
const PREVIEW_MAX_W = 648;
const PreviewAspectLayout = GObject.registerClass(class WallpaperPreviewAspectLayout extends Gtk.LayoutManager {
    _init(aspect) {
        super._init();
        this._aspect = aspect;
    }

    setAspect(aspect) {
        if (Math.abs(aspect - this._aspect) < 0.001) return;
        this._aspect = aspect;
        this.layout_changed();
    }

    vfunc_get_request_mode(_widget) {
        return Gtk.SizeRequestMode.HEIGHT_FOR_WIDTH;
    }

    vfunc_measure(widget, orientation, forSize) {
        const child = widget.get_first_child();
        if (orientation === Gtk.Orientation.HORIZONTAL) {
            if (child && child.should_layout()) child.measure(Gtk.Orientation.HORIZONTAL, -1);
            return [200, PREVIEW_MAX_W, -1, -1];
        }
        const w = forSize >= 0 ? forSize : PREVIEW_MAX_W;
        const h = Math.max(PREVIEW_H, Math.min(PREVIEW_MAX_H, Math.round(w / this._aspect)));
        if (child && child.should_layout()) child.measure(Gtk.Orientation.VERTICAL, w);
        return [h, h, -1, -1];
    }

    vfunc_allocate(widget, width, height, baseline) {
        const child = widget.get_first_child();
        if (!child || !child.should_layout()) return;
        const cw = Math.max(1, Math.min(width, Math.round(height * this._aspect)));
        const ch = Math.max(1, Math.min(height, Math.round(cw / this._aspect)));
        const x = Math.max(0, Math.floor((width - cw) / 2));
        const y = Math.max(0, Math.floor((height - ch) / 2));
        const t = new Gsk.Transform().translate(new Graphene.Point({ x, y }));
        child.allocate(cw, ch, baseline, t);
    }
});

// Shipped themes + swatch colors for the preview cards: background, accent and
// text, then the bar and its text if the bar has colors of its own. A theme
// without `dark` looks the same in both color schemes, and `always` says how.
export const THEMES = [
    { id: 'workspace', name: 'Workspace', desc: 'Layered glass', file: 'config/themes/workspace.css',
        sw: ['#fafafa', null, '#171717'], dark: ['#13151b', null, '#ededed'] },
    { id: 'stock', name: 'Stock', desc: 'No theme file', always: 'dark', file: null, sw: ['#241f31', DEFAULT_ACCENT, '#ffffff'] },
    { id: 'garden', name: 'Garden', desc: 'Soft, round buttons', file: 'config/themes/garden.css',
        sw: ['#ffffff', null, '#191919'], dark: ['#303030', null, '#ffffff'] },
    { id: 'nord', name: 'Nord', desc: 'Arctic blue palette', always: 'dark', file: 'config/themes/nord.css', sw: ['#2e3440', '#88c0d0', '#eceff4'] },
    { id: 'sunset', name: 'Sunset', desc: 'Warm gradients', always: 'dark', file: 'config/themes/sunset.css', sw: ['#2a1a2e', '#ff7e79', '#ffe8d6'] },
    { id: 'mono', name: 'Mono', desc: 'Near black', always: 'dark', file: 'config/themes/mono.css', sw: ['#101014', '#e0e0e0', '#ffffff'] },
    { id: 'example', name: 'Starter', desc: 'Starter CSS', always: 'dark', file: 'config/theme.example.css', sw: ['#1e1e26', '#7aa2f7', '#e6e6f0'] },
    { id: 'river', name: 'River', desc: 'Yellow and teal', always: 'light', file: 'config/themes/river.css', sw: ['#ffffea', '#55aaaa', '#000000'] },
    { id: 'meadow', name: 'Meadow', desc: 'Glossy blue', file: 'config/themes/meadow.css',
        accent: THEME_ACCENTS['themes/meadow.css'],
        sw: ['#ffffff', '#386bd4', '#14213d', '#2b61cd', '#ffffff'], dark: ['#1a2336', '#386bd4', '#e8eefb', '#1c3f86', '#ffffff'] },
    { id: 'olive', name: 'Olive', desc: 'Glossy olive green', file: 'config/themes/olive.css',
        accent: THEME_ACCENTS['themes/olive.css'],
        sw: ['#fffffb', '#68783a', '#262b14', '#5c6a34', '#ffffff'], dark: ['#21251a', '#68783a', '#f0f2e4', '#434e27', '#ffffff'] },
    { id: 'silver', name: 'Silver', desc: 'Glossy silver grey', file: 'config/themes/silver.css',
        accent: THEME_ACCENTS['themes/silver.css'],
        sw: ['#ffffff', '#6a719c', '#1f2230', '#c9ccda', '#1f2230'], dark: ['#22242d', '#6a719c', '#eeeff6', '#3b3e4d', '#ffffff'] },
];
const _themeSourceCache = new Map();
const themeSource = (t) => {
    if (!t.file) return '';
    if (!_themeSourceCache.has(t.file)) {
        _themeSourceCache.set(t.file, readFile(GLib.build_filenamev([ROOT, t.file])));
    }
    return _themeSourceCache.get(t.file);
};

// The shipped files may still be cold when Settings is already running.
async function readStyles(cancel) {
    const read = path => new Promise(resolve => {
        Gio.File.new_for_path(path).load_contents_async(cancel, (file, result) => {
            try {
                const [, bytes] = file.load_contents_finish(result);
                resolve(new TextDecoder().decode(bytes));
            } catch (_e) {
                resolve(null);
            }
        });
    });
    const files = THEMES.filter(t => t.file && !_themeSourceCache.has(t.file));
    const [theme, palette, ...sources] = await Promise.all([
        read(THEME_TARGET),
        read(GLib.build_filenamev([ROOT, 'config', 'palette.json'])),
        ...files.map(t => read(GLib.build_filenamev([ROOT, t.file]))),
    ]);
    if (!cancel.is_cancelled()) files.forEach((t, i) => _themeSourceCache.set(t.file, sources[i]));
    return { theme, palette };
}

export function currentThemeId(cur = readFile(THEME_TARGET)) {
    if (cur === null || cur.trim() === '') return 'stock';
    for (const t of THEMES) {
        if (t.file && themeSource(t) === cur) return t.id;
    }
    // A copy of an earlier version, which the theme loader shows as the current one.
    const file = bundledThemeFile(cur, (text) => GLib.compute_checksum_for_string(GLib.ChecksumType.SHA256, text, -1));
    return THEMES.find((t) => file && t.file === `config/${file}`)?.id ?? 'custom';
}

/**
 * Set the accent that theme `t` brings, or give back the user's own for a theme without one.
 * Returns a function that undoes it, or null when config.json could not be written. The undo
 * returns false when it could not write. An accent picked since stays.
 */
export function applyThemeAccent(t) {
    let before = {};
    let after = {};
    let same = false;
    const key = ({ accent, [ACCENT_MARK]: mark }) => JSON.stringify([accent, Boolean(mark), mark?.value, mark?.previous]);
    const ok = mutateConfig((cfg) => {
        before = obj(cfg.shell);
        after = shellForTheme(before, t.accent ?? null);
        same = key(before) === key(after);
        if (same) return false;
        cfg.shell = after;
        return true;
    });
    if (same) return () => true;
    if (!ok) return null;
    return () => {
        let picked = false;
        const undone = mutateConfig((cfg) => {
            const shell = { ...obj(cfg.shell) };
            picked = key(shell) !== key(after); // the record goes with a pick of the very same color
            if (picked) return false;
            for (const k of ['accent', ACCENT_MARK]) {
                if (before[k] === undefined) delete shell[k];
                else shell[k] = before[k];
            }
            cfg.shell = shell;
            return true;
        });
        return picked || undone;
    };
}

/** Said when the undo of applyThemeAccent failed. */
export const ACCENT_STAYS = 'Your earlier accent color could not be put back in config.json. Pick it again on the Appearance page.';

/** Whether this theme file gives the accent color a value of its own. */
export const setsAccent = (css) => /--workspace-accent\s*:/.test(css ?? '');

export function applyTheme(t) {
    try {
        // An empty theme file IS stock: keeps the watch + the user's place.
        const src = themeSource(t);
        return src !== null && writeSettings(THEME_TARGET, src);
    } catch (e) {
        logError(e, 'workspace-settings: could not write theme.css');
        return false;
    }
}

// The cards share the page's scheme and accent listeners. Only the miniature
// desktop is drawn here, so no theme installs a second provider on Settings.
function drawTheme(cr, w, h, t, themePreview) {
    const hex = (s) => [1, 3, 5].map(i => parseInt(s.slice(i, i + 2), 16) / 255);
    const colors = themePreview.dark && t.dark ? t.dark : t.sw;
    const [bg, accent, fg, bar = bg, barFg = fg] = colors.map(c => hex(c ?? themePreview.accent));
    const glass = t.id === 'workspace';
    const radius = t.id === 'river' ? 0 : t.id === 'garden' ? 7 : 4;
    const rect = (x, y, width, height, r, color, alpha = 1) => {
        if (r) {
            cr.newSubPath();
            cr.arc(x + width - r, y + r, r, -Math.PI / 2, 0);
            cr.arc(x + width - r, y + height - r, r, 0, Math.PI / 2);
            cr.arc(x + r, y + height - r, r, Math.PI / 2, Math.PI);
            cr.arc(x + r, y + r, r, Math.PI, 1.5 * Math.PI);
            cr.closePath();
        } else cr.rectangle(x, y, width, height);
        if (Array.isArray(color)) cr.setSourceRGBA(...color, alpha);
        else cr.setSource(color);
        cr.fill();
    };
    rect(0, 0, w, h, 8, bg);
    rect(0, 0, w, h, 8, accent, 0.26);
    rect(4, 4, w - 8, 11, 4, bar);
    rect(10, 8, 12, 3, 1, barFg, 0.8);
    rect(w / 2 - 9, 8, 18, 3, 1, barFg, 0.8);
    for (let i = 0; i < 3; i++) rect(w - 13 - i * 6, 8, 3, 3, 1.5, barFg, 0.8);
    rect(14, 19, w - 28, h - 24, radius, bg);
    if (glass) {
        const panel = new Cairo.LinearGradient(14, 19, 32, h - 5);
        panel.addColorStopRGBA(0, ...fg, 0.18);
        panel.addColorStopRGBA(0.65, ...accent, 0.07);
        panel.addColorStopRGBA(1, ...fg, 0.04);
        rect(14, 19, w - 28, h - 24, radius, panel);
    }
    rect(22, 26, (w - 44) * 0.5, 4, 2, fg, 0.85);
    rect(22, 34, w - 44, 3, 1.5, fg, 0.42);
    const width = (w - 50) / 2;
    const y = h - 27;
    for (const [x, primary] of [[22, false], [w / 2 + 3, true]]) {
        rect(x, y, width, 15, radius, primary ? accent : fg, primary ? 1 : 0.16);
        if (glass) {
            const grad = new Cairo.LinearGradient(0, y, 0, y + 15);
            grad.addColorStopRGBA(0, 1, 1, 1, 0.4);
            grad.addColorStopRGBA(0.1, 1, 1, 1, 0.14);
            grad.addColorStopRGBA(1, 1, 1, 1, 0);
            rect(x, y, width, 15, radius, grad);
        }
    }
}

function themeCard(t, isCurrent, themePreview, onPick) {
    const btn = new Gtk.Button();
    btn.add_css_class('flat');
    btn.add_css_class('theme-card');
    if (isCurrent) btn.add_css_class('selected');
    const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
    // Swatch: a mini "window" drawn from the theme's colors.
    const swatch = new Gtk.DrawingArea({ content_width: 120, content_height: 72 });
    swatch.add_css_class('theme-swatch');
    swatch.set_draw_func((_a, cr, w, h) => drawTheme(cr, w, h, t, themePreview));
    if (t.dark) themePreview.adaptive.push(swatch);
    v.append(swatch);
    const name = new Gtk.Label({ label: t.name });
    v.append(name);
    const d = new Gtk.Label({ label: t.desc });
    d.add_css_class('dim-label');
    d.add_css_class('settings-row-subtitle');
    v.append(d);
    const looks = new Gtk.Label({ label: t.dark ? 'Light and dark' : `Always ${t.always}` });
    looks.add_css_class('dim-label');
    looks.add_css_class('settings-row-subtitle');
    v.append(looks);
    btn.set_child(v);
    btn.connect('clicked', () => onPick(t));
    return btn;
}

// --- Intro (config `shell.intro`) -----------------------------------------------------

// The word the compositor plays once at login (desktop/workspace-core/src/intro.rs). The
// first entry of each list is the default, the same as the Core's.
const INTRO_STYLES = [['sweep', 'Sweep'], ['wordmark', 'Wordmark'], ['letters', 'Letters'], ['switcher', 'Switcher']];
const INTRO_TIMINGS = [['after-wake', 'After the screen wakes'], ['immediate', 'Immediately'], ['none', 'Off']];

/** `shell.intro` as the Core reads it: a wrong or missing key is its default. */
export function introCfg(raw) {
    const i = isPlainObject(raw) ? raw : {};
    const pick = (list, v) => (list.some(([k]) => k === v) ? v : list[0][0]);
    return { style: pick(INTRO_STYLES, i.style), timing: pick(INTRO_TIMINGS, i.timing) };
}

/** `shell.intro` with `patch` applied, keeping every other key it has. */
export function withIntro(raw, patch) {
    return { ...(isPlainObject(raw) ? raw : {}), ...patch };
}

/**
 * Why a finished intro preview failed, or null when it closed normally. The
 * caller asks only about the preview it still owns: one it killed to replace it
 * or at teardown is not a failure.
 */
export function previewFailure(proc) {
    if (proc.get_successful())
        return null;
    if (proc.get_if_signaled())
        return `it was stopped by signal ${proc.get_term_sig()}`;
    return `it exited with status ${proc.get_exit_status()}`;
}

/**
 * "Intro": when the login animation plays and which one. The Core reads it
 * once per session, so a change shows at the next login; Preview plays the
 * selected style in a window now (desktop/workspace-intro).
 */
function introGroup(ctx) {
    const failed = 'Could not save settings. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.';
    const current = () => introCfg(shellConfig().intro);
    const init = current();
    let reverting = false;
    const write = (patch) => mutateConfig((cfg) => {
        cfg.shell = mergeShell(cfg.shell, { intro: withIntro(isPlainObject(cfg.shell) ? cfg.shell.intro : null, patch) });
    });
    const index = (list, v) => Math.max(0, list.findIndex(([k]) => k === v));

    const styleDd = Gtk.DropDown.new_from_strings(INTRO_STYLES.map(([, label]) => label));
    styleDd.set_selected(index(INTRO_STYLES, init.style));
    let preview = null;
    const previewBtn = new Gtk.Button({ label: 'Preview', valign: Gtk.Align.CENTER });
    previewBtn.set_tooltip_text('Play the selected intro in a window');
    previewBtn.connect('clicked', () => {
        // One preview at a time: a second click restarts it with the current style.
        try { preview?.force_exit(); } catch (e) { /* already gone */ }
        const style = INTRO_STYLES[styleDd.get_selected()]?.[0] ?? INTRO_STYLES[0][0];
        const script = GLib.build_filenamev([ROOT, 'workspace-intro', 'run-intro.sh']);
        try {
            const proc = Gio.Subprocess.new([script, '--style', style], Gio.SubprocessFlags.NONE);
            preview = proc;
            proc.wait_async(null, (_p, res) => {
                // A preview replaced by a new click, or killed at teardown, is
                // no longer `preview`: its exit is not reported.
                if (preview !== proc) return;
                preview = null;
                let why;
                try {
                    proc.wait_finish(res);
                    why = previewFailure(proc);
                } catch (e) {
                    why = e.message;
                }
                if (why) ctx.oops(`Could not start the intro preview: ${why}`);
            });
        } catch (e) {
            preview = null;
            ctx.oops(`Could not start the intro preview: ${e.message}`);
        }
    });
    const styleBox = new Gtk.Box({ spacing: 8, valign: Gtk.Align.CENTER });
    styleBox.append(styleDd);
    styleBox.append(previewBtn);
    const styleR = row('Style', 'Plays on the primary screen', styleBox);
    styleR._dropdown = styleDd;

    const timingR = comboRow('Play', 'The Workspace animation at login. Changes apply at the next login',
        INTRO_TIMINGS.map(([, label]) => label), index(INTRO_TIMINGS, init.timing), (i, dd) => {
            if (reverting) return;
            const timing = INTRO_TIMINGS[i]?.[0];
            if (!timing) return;
            if (!write({ timing })) {
                reverting = true;
                dd.set_selected(index(INTRO_TIMINGS, current().timing));
                reverting = false;
                ctx.oops(failed);
            }
            styleR.set_visible(current().timing !== 'none');
        });
    let styleReady = false;
    styleDd.connect('notify::selected', () => {
        if (!styleReady || reverting) return;
        const style = INTRO_STYLES[styleDd.get_selected()]?.[0];
        if (!style) return;
        if (!write({ style })) {
            reverting = true;
            styleDd.set_selected(index(INTRO_STYLES, current().style));
            reverting = false;
            ctx.oops(failed);
        }
    });
    styleReady = true;
    styleR.set_visible(init.timing !== 'none');

    ctx.onTeardown(() => {
        try { preview?.force_exit(); } catch (e) { /* already gone */ }
        preview = null;
    });

    const g = group('Intro', [timingR, styleR]);
    // Show the saved values each time the group is shown again (a profile or
    // a hand edit may have changed them); the update itself writes nothing.
    g.connect('map', () => {
        if (activeConfig() === 'corrupt') return;
        const cur = current();
        reverting = true;
        timingR._dropdown.set_selected(index(INTRO_TIMINGS, cur.timing));
        styleDd.set_selected(index(INTRO_STYLES, cur.style));
        reverting = false;
        styleR.set_visible(cur.timing !== 'none');
    });
    return g;
}

/**
 * "Transparency and blur": config.json `shell.blur`, `shell.blurStrength` and
 * `shell.transparency`. Every shell process watches the file, so a write
 * applies live. The sliders write through a debounce: one write when the
 * value rests, not one per drag step.
 */
function translucencyGroup(ctx) {
    const current = () => shellTranslucency(shellConfig());
    const init = shellTranslucency(shellConfig());
    const failed = 'Could not save settings. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.';
    let reverting = false;

    let blurActive = false;
    const note = dim('Blur is off right now. The compositor disables it on software rendering '
        + 'or when the GPU cannot keep up, so shell surfaces stay nearly opaque.');
    const syncNote = (cur = current()) => note.set_visible(cur.blur && !blurActive);

    const strengthR = sliderRow('Blur strength', 'Strength of the background blur behind shell surfaces',
        init.blurStrength, (v) => { if (!reverting) strengthWrite.call(Math.round(v)); },
        { min: MIN_STRENGTH, max: MAX_STRENGTH, step: 1, snap: true });
    strengthR._scale.set_draw_value(true);
    strengthR._scale.set_value_pos(Gtk.PositionType.LEFT);
    strengthR._scale.set_format_value_func((_s, v) => `${Math.round(v)}`);
    const strengthWrite = debounce((v) => {
        if (patchShell({ blurStrength: v })) return;
        reverting = true;
        strengthR._scale.set_value(current().blurStrength);
        reverting = false;
        ctx.oops(failed);
    });

    const blurR = switchRow('Blur', 'Blur behind bars, menus, notifications, launcher, and app grid',
        init.blur, (on, sw) => {
            if (reverting) return;
            if (!patchShell({ blur: on })) {
                reverting = true;
                sw.set_active(current().blur);
                reverting = false;
                ctx.oops(failed);
            }
            const cur = current();
            strengthR.set_sensitive(cur.blur);
            syncNote(cur);
        });
    strengthR.set_sensitive(init.blur);

    const pct = (v) => Math.round(v * 100);
    const transR = sliderRow('Transparency', 'How much background shows through shell surfaces',
        pct(init.transparency), (v) => { if (!reverting) transWrite.call(Math.round(v) / 100); },
        { min: 0, max: pct(MAX_TRANSPARENCY), step: 5, snap: true });
    transR._scale.set_draw_value(true);
    transR._scale.set_value_pos(Gtk.PositionType.LEFT);
    transR._scale.set_format_value_func((_s, v) => `${Math.round(v)}%`);
    const transWrite = debounce((v) => {
        if (patchShell({ transparency: v })) return;
        reverting = true;
        transR._scale.set_value(pct(current().transparency));
        reverting = false;
        ctx.oops(failed);
    });

    let stopWatch = null;
    syncNote(init);
    ctx.onTeardown(() => {
        strengthWrite.flush();
        transWrite.flush();
        stopWatch?.();
    });

    const g = group('Transparency and blur', [blurR, strengthR, transR]);
    g.append(note);
    g.connect('unmap', () => {
        stopWatch?.();
        stopWatch = null;
        strengthWrite.flush();
        transWrite.flush();
    });
    // Pages stay alive in the settings stack, and a profile or a hand edit can
    // change `shell` meanwhile: show the saved values each time the group is
    // shown again. Pending slider writes land first; the update itself writes
    // nothing (the handlers skip while `reverting` is set).
    g.connect('map', () => {
        stopWatch = watchBlurActive(Gio, (v) => {
            blurActive = v;
            syncNote();
        });
        strengthWrite.flush();
        transWrite.flush();
        // A corrupt or half-written file keeps what the controls show.
        if (activeConfig() === 'corrupt') return;
        const cur = current();
        reverting = true;
        blurR._switch.set_active(cur.blur);
        strengthR._scale.set_value(cur.blurStrength);
        transR._scale.set_value(pct(cur.transparency));
        reverting = false;
        strengthR.set_sensitive(cur.blur);
        syncNote(cur);
    });
    return g;
}

// The buttons in title bars, in GNOME's key, where GTK apps, Firefox and Chromium read
// them too. No rows without that key. A mix of buttons that is not on the list gets an
// entry of its own while it is set, and stays until somebody picks another.
export function titleBarRows(ctx) {
    const settings = layoutSettings(Gio);
    if (!settings) return [];
    const text = () => settings.get_string(LAYOUT_KEY);
    const change = (what) => {
        if (!settings.set_string(LAYOUT_KEY, changeLayout(text(), what)))
            ctx.oops('Could not change the title bar buttons. The setting is locked by the system.');
        sync();
    };
    const buttons = comboRow('Title bar buttons', 'For Workspace, GTK apps, Firefox and Chromium. Other apps may show their own',
        ['Close only', 'Minimise and close', 'Minimise, maximise and close'], 0, (i) => {
            if (BUTTON_SETS[i] && i !== layoutChoice(text()).set) change({ buttons: BUTTON_SETS[i] });
        });
    const side = row('Side of the buttons', 'Where the buttons are in the title bar');
    const sideControl = segmentedControl([{ label: 'Left', value: 'left' }, { label: 'Right', value: 'right' }],
        { labelWidget: side._title, onSelect: (value) => change({ side: value }) });
    side.append(sideControl.widget);
    const sync = () => {
        const now = layoutChoice(text());
        const { model } = buttons._dropdown;
        const other = BUTTON_SETS.length;
        if (now.set < 0 && model.get_n_items() === other) model.append('Another mix');
        buttons._dropdown.set_selected(now.set < 0 ? other : now.set);
        if (now.set >= 0 && model.get_n_items() > other) model.remove(other);
        sideControl.setValue(now.side);
    };
    const watch = settings.connect(`changed::${LAYOUT_KEY}`, sync);
    ctx.onTeardown?.(() => settings.disconnect(watch));
    sync();
    return [buttons, side];
}

// --- Other apps ---
// `shell.styleGtkApps` and `shell.styleQtApps`, both off unless true. This page
// only saves the switch; workspace-portal writes the files and takes them away. A row
// whose place is already taken by the user's own files is disabled and says so,
// unless it is on, because it must always be possible to turn it off.
export function otherAppsGroup(ctx) {
    const schemas = Gio.SettingsSchemaSource.get_default();
    const setting = (id) => (schemas?.lookup(id, true) ? Gio.Settings.new(id) : null);
    const iface = setting('org.gnome.desktop.interface');
    const a11y = setting('org.gnome.desktop.a11y.interface');
    let syncing = false;
    const styleRow = (title, key) => {
        const r = switchRow(title, ' ', false, (on, sw) => {
            if (syncing) return;
            if (!patchShell({ [key]: on })) ctx.oops('Could not save config.json. Check permissions and disk space.');
            sync();
        });
        r._switch.update_property([Gtk.AccessibleProperty.LABEL], [title]);
        return r;
    };
    const gtk = styleRow('Style GTK apps', 'styleGtkApps');
    const qt = styleRow('Style Qt apps', 'styleQtApps');
    const sync = () => {
        const shell = shellConfig();
        const found = findConflicts(undefined, { gtkTheme: iface?.get_string('gtk-theme') ?? null });
        syncing = true;
        for (const [r, on, says] of [
            [gtk, shell.styleGtkApps === true, gtkRow(found, { highContrast: a11y?.get_boolean('high-contrast') })],
            [qt, shell.styleQtApps === true, qtRow(found)],
        ]) {
            r._switch.set_active(on);
            r._switch.set_sensitive(on || !says.blocked);
            r._subtitle.set_label(says.text);
        }
        syncing = false;
    };
    sync();
    const g = group('Other apps', [gtk, qt], 'Give other apps the colors of your theme, light or dark, and your accent.');
    // The files, the config and qt6ct can change while the page is kept.
    g.connect('map', sync);
    return g;
}

function build(ctx) {
    const { widget, box } = page('Appearance',
        'Try a theme for 30 seconds. Keep it or let your previous theme return.');

    const styleGroup = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, margin_top: 8 });
    const gt = new Gtk.Label({ label: 'Style', xalign: 0 });
    gt.add_css_class('settings-group-title');
    styleGroup.add_css_class('settings-style');
    styleGroup.append(gt);
    box.append(styleGroup);

    let tick = 0;
    let sections;
    let loading = null;
    let pictures = null;
    const resume = () => {
        let first = true;
        tick = widget.add_tick_callback(() => {
            if (first) {
                first = false;
                return GLib.SOURCE_CONTINUE;
            }
            try {
                const until = GLib.get_monotonic_time() + 2200;
                let step;
                do {
                    step = sections.next();
                } while (!step.done && step.value !== 'paint' && GLib.get_monotonic_time() < until);
                if (!step.done) return GLib.SOURCE_CONTINUE;
                pictures = step.value;
                pictures.start();
            } catch (e) {
                logError(e, 'workspace-settings: Appearance failed to load');
                box.append(dim('Could not load Appearance. Close Settings and try again.'));
            }
            sections = null;
            tick = 0;
            return GLib.SOURCE_REMOVE;
        });
    };
    widget.connect('map', () => {
        if (sections === null) pictures?.start();
        else if (sections) resume();
        else {
            const cancel = new Gio.Cancellable();
            loading = cancel;
            readStyles(cancel).then(styles => {
                if (cancel.is_cancelled()) return;
                loading = null;
                sections = buildSections(ctx, widget, box, styleGroup, styles);
                resume();
            });
        }
    });
    const pause = () => {
        loading?.cancel();
        loading = null;
        if (tick) widget.remove_tick_callback(tick);
        tick = 0;
        pictures?.stop();
    };
    widget.connect('unmap', pause);
    ctx.onTeardown(pause);
    return widget;
}

// Append from the top down so later sections never move earlier controls.
function* buildSections(ctx, widget, box, styleGroup, styles) {
    // Read config once for initial widget state; live callbacks still read activeConfig().

    let tornDown = false;
    // Start the decoders only after the controls have been built.
    let pageActive = false;

    // --- Style ---
    let ifaceSettings = null;
    try {
        const src = Gio.SettingsSchemaSource.get_default();
        if (src && src.lookup('org.gnome.desktop.interface', true)) {
            ifaceSettings = Gio.Settings.new('org.gnome.desktop.interface');
        }
    } catch (e) { /* schema absent in bare test env: control disables below */ }

    const themePreview = {
        dark: ifaceSettings?.get_string('color-scheme') === 'prefer-dark',
        accent: DEFAULT_ACCENT,
        adaptive: [],
    };
    const cards = new Gtk.FlowBox({
        selection_mode: Gtk.SelectionMode.NONE,
        max_children_per_line: 4,
        min_children_per_line: 2,
        column_spacing: 8,
        row_spacing: 8,
        homogeneous: true,
    });
    const customNote = dim('A custom theme.css is active. Picking a theme above replaces it.');
    const oneLookNote = dim('');
    const accentNote = new Gtk.Label({ xalign: 0, wrap: true, visible: false });
    let syncAccent = () => {};
    let syncWallpaper = () => {};
    let shownTheme = null;
    let themesTried = 0;
    const rebuildCards = (cur = currentThemeId()) => {
        shownTheme = cur;
        themePreview.adaptive.length = 0;
        clearCard(cards);
        customNote.set_visible(cur === 'custom');
        const oneLook = THEMES.find((t) => t.id === cur && t.always);
        oneLookNote.set_visible(Boolean(oneLook));
        if (oneLook) {
            oneLookNote.set_label(`The ${oneLook.name} theme is always ${oneLook.always}. `
                + 'The color scheme still changes your apps and the wallpaper.');
        }
        for (const t of THEMES) {
            if (t.file && themeSource(t) === null) continue; // not shipped here
            cards.append(themeCard(t, t.id === cur, themePreview, (picked) => {
                if (picked.id === currentThemeId()) return; // already on it: nothing to try
                let undoAccent = null;
                const err = trialApply(ctx, {
                    reason: 'pre-theme',
                    what: `the ${picked.name} theme`,
                    apply: () => {
                        undoAccent = applyThemeAccent(picked);
                        if (!undoAccent) return 'Could not save config.json. Check permissions and disk space.';
                        if (applyTheme(picked)) {
                            themesTried++;
                            return null;
                        }
                        return `Could not write ${THEME_TARGET}. Check permissions and disk space.${undoAccent() ? '' : ` ${ACCENT_STAYS}`}`;
                    },
                    onRevert: () => {
                        if (!undoAccent()) ctx.oops(ACCENT_STAYS);
                        rebuildCards();
                        syncAccent();
                        syncWallpaper();
                    },
                    files: ['theme.css'],
                });
                if (err) ctx.oops(err);
                else rebuildCards();
                syncAccent();
                syncWallpaper();
            }));
        }
    };
    rebuildCards(currentThemeId(styles.theme));
    cards.add_css_class('settings-previews');
    styleGroup.append(cards);
    styleGroup.append(customNote);
    // GTK still has to measure and draw the theme cards after this callback.
    yield 'paint';

    // --- Color scheme (Light / Dark) ---
    // Writes the standard org.gnome.desktop.interface color-scheme key: the
    // wallpaper daemon's theme:'auto' follows it, and GTK/libadwaita apps read
    // the same key via the settings portal.
    const schemeRow = new Gtk.Box({ spacing: 8, margin_top: 8 });
    const schemeLabel = new Gtk.Label({ label: 'Color scheme', xalign: 0, hexpand: true });
    schemeRow.append(schemeLabel);
    const schemeControl = segmentedControl(
        [{ label: 'Light', value: 'default' }, { label: 'Dark', value: 'prefer-dark' }],
        {
            labelWidget: schemeLabel,
            onSelect: (value) => {
                if (!ifaceSettings) return;
                switchStyle({ Gio, GLib }, ifaceSettings, value).then(ok => {
                    if (ok || tornDown) return;
                    // The key is locked (dconf lockdown) or the write failed. Never
                    // show a scheme that is not in effect.
                    syncScheme();
                    ctx.oops('Could not change the color scheme. The setting is locked by the system.');
                }).catch(logError);
            },
        });
    const syncScheme = () => {
        const dark = ifaceSettings?.get_string('color-scheme') === 'prefer-dark';
        if (themePreview.dark !== dark) {
            themePreview.dark = dark;
            for (const area of themePreview.adaptive) area.queue_draw();
        }
        schemeControl.setValue(dark ? 'prefer-dark' : 'default');
        schemeControl.setSensitive(Boolean(ifaceSettings?.is_writable('color-scheme')));
    };
    const schemeSigIds = [];
    schemeRow.connect('map', () => {
        if (!ifaceSettings) return;
        syncScheme();
        // Follow external flips (quick settings, gsettings) and lock changes while
        // the page is open.
        schemeSigIds.push(ifaceSettings.connect('changed::color-scheme', syncScheme));
        schemeSigIds.push(ifaceSettings.connect('writable-changed::color-scheme', syncScheme));
    });
    if (!ifaceSettings) {
        schemeControl.setValue('default');
        schemeControl.setSensitive(false);
    }
    const stopScheme = () => {
        if (ifaceSettings) for (const id of schemeSigIds) ifaceSettings.disconnect(id);
        schemeSigIds.length = 0;
    };
    schemeRow.connect('unmap', stopScheme);
    ctx.onTeardown(stopScheme);
    schemeRow.append(schemeControl.widget);
    styleGroup.append(schemeRow);
    styleGroup.append(oneLookNote);

    // --- Accent color ---
    // Stored as `shell.accent` in config.json; every shell surface follows it
    // live. workspace-portal hands it to other apps (see "Apply appearance to apps").
    const ACCENTS = loadAccents(styles.palette);
    const accentRow = new Gtk.Box({ spacing: 10, margin_top: 8 });
    accentRow.append(new Gtk.Label({ label: 'Accent color', xalign: 0, hexpand: true }));
    {
        const pageCss = new Gtk.CssProvider();
        const swatchCss = (name, hex) =>
            `.accent-sw-${name} { background: ${hex}; border-radius: 99px; min-width: 22px; min-height: 22px; padding: 0; border: 2px solid transparent; }\n`
            + `.accent-sw-${name}.selected { border-color: #ffffff; box-shadow: 0 0 0 2px ${hex}; }`;
        const swatchCssBase = ACCENTS.map(([hex], i) => swatchCss(i, hex)).join('\n');
        // The accent-filled controls (segmented, wallpaper tiles, check badge)
        // read @workspace_accent from style.css, which workspace-theme keeps current.
        // This page adds only the swatches.
        pageCss.load_from_string(swatchCssBase);

        const swBtns = [];
        const save = (write) => {
            // The write waits for the fade. A theme chosen in the meantime wins.
            const tried = themesTried;
            changeLook({ Gio, GLib }, () => tried !== themesTried || write()).then((ok) => {
                if (tornDown) return;
                if (!ok) ctx.oops('Could not save config.json. Check permissions and disk space.');
                syncAccent();
            }).catch(logError);
        };
        // The color of a theme that brings one is not among the others.
        const themeCss = new Gtk.CssProvider();
        const themeBtn = new Gtk.Button({ valign: Gtk.Align.CENTER, visible: false, css_classes: ['accent-sw-theme', 'flat'] });
        themeBtn.get_style_context().add_provider(themeCss, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
        let brings = null;
        themeBtn.connect('clicked', () => {
            const theme = brings;
            if (theme && shellConfig().accent !== theme.accent) save(() => applyThemeAccent(theme) !== null);
        });
        accentRow.append(themeBtn);
        const syncTheme = (cfg) => {
            const theme = THEMES.find((t) => t.id === shownTheme);
            if (brings !== (theme?.accent ? theme : null)) {
                brings = theme?.accent ? theme : null;
                themeBtn.set_visible(brings !== null);
                if (brings) {
                    themeCss.load_from_string(swatchCss('theme', brings.accent));
                    themeBtn.set_tooltip_text(`${brings.name} theme`);
                }
            }
            if (cfg.accent === brings?.accent) themeBtn.add_css_class('selected');
            else themeBtn.remove_css_class('selected');
            let note = '';
            if (brings && cfg.accent === brings.accent && accentIsThemes(cfg)) {
                note = `The ${brings.name} theme set this color. Pick another one to replace it.`;
                if (cfg[ACCENT_MARK].previous) note += ' If you don\'t, your earlier color comes back with the next theme that has no color of its own.';
            } else if (shownTheme === 'custom' && setsAccent(readFile(THEME_TARGET))) {
                note = 'Your theme.css has its own accent color for Workspace. The one you pick here still goes '
                    + 'to the overview, the lock screen and other apps.';
            }
            accentNote.set_label(note);
            accentNote.set_visible(note !== '');
        };
        syncAccent = (cfg = shellConfig()) => {
            syncTheme(cfg);
            const cur = cfg.accent || DEFAULT_ACCENT;
            // The other themes come with the user's own accent.
            const own = shellForTheme(cfg, null).accent;
            const accent = /^#[0-9a-f]{6}$/i.test(own) ? own : DEFAULT_ACCENT;
            if (themePreview.accent !== accent) {
                themePreview.accent = accent;
                for (const area of themePreview.adaptive) area.queue_draw();
            }
            swBtns.forEach(([b, hex]) => {
                if (hex === cur) b.add_css_class('selected');
                else b.remove_css_class('selected');
            });
        };
        ACCENTS.forEach(([hex, name], i) => {
            const b = new Gtk.Button({ tooltip_text: name, valign: Gtk.Align.CENTER });
            b.get_style_context().add_provider(pageCss, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION + 1);
            b.add_css_class(`accent-sw-${i}`);
            b.add_css_class('flat');
            b.connect('clicked', () => {
                if (shellConfig().accent === hex) return;
                save(() => patchShell({ accent: hex }));
            });
            swBtns.push([b, hex]);
            accentRow.append(b);
        });
        syncAccent(shellConfig());
    }
    styleGroup.append(accentRow);
    styleGroup.append(accentNote);

    // --- Apply appearance to apps ---
    // `shell.applyAppearanceToApps`, on unless it is false. While on, workspace-portal
    // serves the accent to apps through the settings portal and writes its
    // nearest GNOME name into org.gnome.desktop.interface accent-color. Off is
    // for someone who sets GNOME's accent by hand: workspace-portal then writes
    // nothing and serves GNOME's own accent.
    const appsOn = (cfg) => cfg.applyAppearanceToApps !== false;
    const appsRow = new Gtk.Box({ spacing: 10, margin_top: 8 });
    {
        const text = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true, valign: Gtk.Align.CENTER });
        const title = new Gtk.Label({ label: 'Apply appearance to apps', xalign: 0, wrap: true });
        const sub = new Gtk.Label({
            label: 'Share the accent color with apps that follow the system setting.',
            xalign: 0, wrap: true,
        });
        sub.add_css_class('dim-label');
        sub.add_css_class('settings-row-subtitle');
        text.append(title);
        text.append(sub);
        const sw = new Gtk.Switch({ active: appsOn(shellConfig()), valign: Gtk.Align.CENTER });
        sw.update_property([Gtk.AccessibleProperty.LABEL], ['Apply appearance to apps']);
        sw.connect('notify::active', () => {
            const on = sw.get_active();
            if (appsOn(shellConfig()) === on) return; // a sync from the config, not the user
            if (!patchShell({ applyAppearanceToApps: on })) {
                ctx.oops('Could not save config.json. Check permissions and disk space.');
                sw.set_active(!on);
            }
        });
        appsRow.append(text);
        appsRow.append(sw);
        const syncAccentOnly = syncAccent;
        syncAccent = (cfg = shellConfig()) => {
            syncAccentOnly(cfg);
            if (sw.get_active() !== appsOn(cfg)) sw.set_active(appsOn(cfg));
        };
    }
    styleGroup.append(appsRow);
    box.append(otherAppsGroup(ctx));
    yield;
    box.append(translucencyGroup(ctx));
    yield;

    // --- Wallpaper ---
    const wp = () => {
        const c = activeConfig();
        const w = c !== 'corrupt' && c && typeof c === 'object' ? c.wallpaper : null;
        return w && typeof w === 'object' ? w : {};
    };
    let syncWallSelection = () => {};
    const patchWp = (patch) => {
        // Any change made here is the user's own choice, so clear the marker that says
        // the current wallpaper was supplied by a profile. Applying a shell profile
        // consults it: a profile may replace a wallpaper it (or a preset) put there,
        // and must never replace one the user picked. This is the single funnel for
        // every wallpaper edit in Settings, so clearing it here covers all of them.
        const next = { ...wp(), ...patch };
        delete next.from_profile;
        const ok = writeConfigPatch({ wallpaper: next });
        if (!ok) ctx.oops('Could not save config.json. Check permissions and disk space.');
        syncPreview();
        syncWallSelection();
        return ok;
    };

    // Shared file chooser used by both "Choose image..." and the grid's "Add picture" tile.
    //
    // The chosen file is decoded before anything is saved. The dialog accepts any
    // file, and saving a text file as the wallpaper would leave the desktop blank
    // while Settings showed it as current. The decode makes the tile's thumbnail,
    // so a valid pick costs no extra work.
    let pickCancel = null;
    const openWallpaperFileDialog = (onPicked) => {
        const images = new Gtk.FileFilter({ name: 'Images' });
        images.add_pixbuf_formats();
        const filters = new Gio.ListStore({ item_type: Gtk.FileFilter });
        filters.append(images);
        const dialog = new Gtk.FileDialog({
            title: 'Choose wallpaper image', filters, default_filter: images,
        });
        dialog.open(ctx.getWindow(), null, (d, res) => {
            let path = null;
            try {
                path = d.open_finish(res)?.get_path() ?? null;
            } catch (e) { /* dismissed */ }
            if (!path || tornDown || !pageActive) return;
            pickCancel?.cancel();
            const cancel = new Gio.Cancellable();
            pickCancel = cancel;
            const [texW, texH, key] = thumbTargetSize();
            croppedTextureAsync(path, texW, texH, cancel, { maxDecode: 768 })
                .then((tex) => {
                    if (pickCancel === cancel) pickCancel = null;
                    if (tornDown || cancel.is_cancelled()) return;
                    onPicked(path, { tex, key });
                })
                .catch((err) => {
                    if (pickCancel === cancel) pickCancel = null;
                    if (tornDown || err?.cancelled) return;
                    printerr(`workspace-settings: ${path} is not a readable image: ${err}`);
                    ctx.oops(`"${GLib.path_get_basename(path)}" could not be opened as an image. `
                        + 'The wallpaper was not changed.');
                });
        });
    };

    const packs = wallpaperPacks();
    const labels = packLabels(packs);

    // Screen aspect ratio and scale factor drive both the preview and grid tiles.
    // Updated on map and notify::scale-factor once the window has a screen.
    let ASPECT = screenAspect();
    const currentScale = () => Math.max(1, widget.get_scale_factor() || 1);
    let lastScale = currentScale();

    const previewLayout = new PreviewAspectLayout(ASPECT);
    const previewBox = new Gtk.Box({ homogeneous: true, spacing: 3 });
    previewBox.add_css_class('wp-preview-frame');
    previewBox.set_overflow(Gtk.Overflow.HIDDEN);
    const previewFrame = new Gtk.Box();
    previewFrame.set_layout_manager(previewLayout);
    previewFrame.append(previewBox);
    const previewNote = dim('');

    // One picture when both modes share it, two halves when they do not.
    const previews = ['light', 'dark'].map((mode) => {
        const pic = new Gtk.Picture({
            can_shrink: true,
            content_fit: Gtk.ContentFit.COVER,
            hexpand: true,
            vexpand: true,
        });
        pic.add_css_class('wp-preview-pic');
        const tag = modeTag(mode);
        const half = new Gtk.Overlay({ child: pic });
        half.add_overlay(tag);
        previewBox.append(half);
        let cancel = null;
        let shown = null; // the picture and size on screen or on its way
        const clear = () => {
            cancel?.cancel();
            cancel = null;
            shown = null;
        };
        const load = (path, w, h, onFail) => {
            const key = `${path}|${w}x${h}`;
            if (shown === key) return;
            clear();
            shown = key;
            const mine = cancel = new Gio.Cancellable();
            // Clear any previous image so a slow decode shows the quiet placeholder
            // instead of leaving an outdated wallpaper visible.
            pic.set_paintable(null);
            croppedTextureAsync(path, w, h, mine, { maxDecode: 1600 })
                .then((tex) => {
                    if (mine.is_cancelled()) return;
                    cancel = null;
                    pic.set_paintable(tex);
                })
                .catch((err) => {
                    if (mine.is_cancelled() || err?.cancelled) return;
                    cancel = null;
                    shown = null;
                    // Never fall back to set_filename(): that decodes the full
                    // image synchronously on the main thread and keeps a full-size
                    // texture in memory.
                    onFail();
                });
        };
        return {
            mode, half, tag, load,
            // A decode that was stopped has to start again when the page comes back.
            stop: () => { if (cancel) clear(); },
            forget: clear,
            empty: () => { clear(); pic.set_paintable(null); },
        };
    });

    const previewPlain = plainDesktop();
    previewPlain.set_visible(false);
    previewBox.append(previewPlain);

    const previewTargetSize = () => {
        const scale = currentScale();
        const allocW = previewFrame.get_width();
        const logicalW = allocW > 120 ? Math.min(allocW, PREVIEW_MAX_W) : PREVIEW_MAX_W;
        const logicalH = Math.max(PREVIEW_H, Math.min(PREVIEW_MAX_H, Math.round(logicalW / ASPECT)));
        const fitW = Math.min(logicalW, Math.round(logicalH * ASPECT));
        return [Math.max(1, Math.round(fitW * scale)), Math.max(1, Math.round(logicalH * scale))];
    };

    const syncPreview = (cfg = null) => {
        const c = cfg ?? wp();
        const now = shownWallpapers(c, {}, unpickedPictures(c, packs));
        const img = now.light;
        if (img) {
            const split = now.light !== now.dark;
            previewFrame.set_visible(true);
            previewPlain.set_visible(false);
            const note = (bad = null) => previewNote.set_label((split ? ['light', 'dark'] : [null]).map((mode) =>
                `${mode === null ? 'Light and dark mode' : mode === 'light' ? 'Light mode' : 'Dark mode'}: ${labels.get(now[mode ?? 'light']) ?? now[mode ?? 'light']}`
                + (bad === (mode ?? 'light') ? ' (file missing or unreadable)' : '')).join('\n'));
            note();
            for (const p of previews) {
                p.half.set_visible(split || p.mode === 'light');
                p.tag.set_visible(split);
            }
            if (!pageActive || tornDown) return;
            const [texW, texH] = previewTargetSize();
            for (const p of previews) {
                if (!split && p.mode === 'dark') p.empty();
                else p.load(now[p.mode], split ? Math.ceil(texW / 2) : texW, texH, () => {
                    note(p.mode);
                    if (!split) previewFrame.set_visible(false);
                });
            }
            return;
        }
        const plain = showsPlain(c, packs);
        for (const p of previews) {
            p.empty();
            p.half.set_visible(false);
        }
        previewPlain.set_visible(plain);
        previewFrame.set_visible(plain);
        if (c.source === 'folder') {
            const f = typeof c.folder === 'string' ? c.folder : (c.folder?.light || c.folder?.dark || '-');
            // Rotation lives inside the folder object (workspace-wallpaper's contract).
            const rotation = (typeof c.folder === 'object' && c.folder?.rotation) || 'slideshow';
            previewNote.set_label(`Folder: ${f}   ·   ${rotation}`);
            return;
        }
        // Mirrors the daemon's resolveSource: explicit image mode or any configured
        // image keeps the daemon in image mode even when the global file is missing;
        // only an unset config falls back to the folder rotation.
        const outputs = c.outputs && typeof c.outputs === 'object' ? c.outputs : {};
        previewNote.set_label(Object.keys(outputs).length > 0 ? 'Per-monitor images configured.'
            : plain ? 'No picture. The desktop shows your accent color, or what your theme paints.'
            : 'Rotating through your wallpaper folders (default).');
    };

    syncWallpaper = () => { syncPreview(); syncWallSelection(); };

    let ensureTileForPath = () => {};
    const pickImage = new Gtk.Button({ label: 'Choose image…' });
    pickImage.connect('clicked', () => {
        openWallpaperFileDialog((path, thumb) => {
            ensureTileForPath(path, thumb);
            patchWp({ source: 'image', default: path, from_package: undefined });
        });
    });
    const pickFolder = new Gtk.Button({ label: 'Choose folder…' });
    pickFolder.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Choose wallpaper folder' });
        dialog.select_folder(ctx.getWindow(), null, (d, res) => {
            try {
                const path = d.select_folder_finish(res)?.get_path();
                if (path && pageActive) patchWp({ source: 'folder', folder: folderWithPath(wp().folder, path), from_package: undefined });
            } catch (e) { /* dismissed */ }
        });
    });
    const btns = new Gtk.Box({ spacing: 8 });
    btns.append(pickImage);
    btns.append(pickFolder);

    const modes = ['cover', 'contain', 'center', 'stretch', 'tile'];
    const modeLabels = ['Zoom (cover)', 'Fit (contain)', 'Center', 'Stretch', 'Tile'];
    const g = group('Wallpaper', [
        row('Preview', null, null),
    ]);
    // Replace the placeholder row content with the preview stack.
    const card = g._card;
    clearCard(card);
    const pv = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
    pv.add_css_class('settings-row');
    pv.append(previewFrame);
    pv.append(previewNote);
    pv.append(btns);
    card.append(pv);
    const modeR = comboRow('Scaling', 'How images fill the screen', modeLabels,
        Math.max(0, modes.indexOf(wp().mode || 'cover')),
        (idx) => patchWp({ mode: modes[idx] }));
    addRow(card, modeR);
    box.append(g);
    syncPreview(wp());

    yield;

    // --- Wallpaper browser ---
    // Thumbnails of what is on this machine: distro backgrounds plus the user's
    // wallpaper folders. Clicking a picture sets it for both modes, and the sun and
    // the moon on it set it for one (the daemon's default: { light, dark }).
    const howR = row('A wallpaper for each mode',
        'Click a picture to use it in light and dark mode. Click its sun or moon to use it in one.', null);

    // --- WHERE a picked wallpaper lands ------------------------------------------
    //
    // The daemon already resolves a (monitor, workspace) pair through four levels:
    //   workspaces.<ws>.outputs.<connector> -> workspaces.<ws>.default
    //   -> outputs.<connector>              -> default
    // These two pickers choose which of the four a click writes to, so the UI offers
    // exactly what the config has always supported and nothing it does not.
    // Populated asynchronously once the Core's D-Bus reads finish.
    let screens = [];
    let wsCount = 0;
    let pickScreen = 0;    // 0 = every screen
    let pickWorkspace = 0; // 0 = every workspace
    const scopeExtraBox = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, visible: false });

    /** What the pickers name now: a connector or null for every screen, an index or null for every workspace. */
    const scopeNow = () => ({
        screen: pickScreen === 0 ? null : screens[pickScreen - 1].name,
        workspace: pickWorkspace === 0 ? null : String(pickWorkspace - 1),
    });

    /** Merge `patch` into one scope, without disturbing the others. */
    const patchScope = (patch, { screen, workspace }) => {
        const root = { ...wp() };
        const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? { ...v } : {});
        if (workspace === null && screen === null) {
            Object.assign(root, patch, { from_package: undefined });
        } else if (workspace === null) {
            const outputs = obj(root.outputs);
            outputs[screen] = patch.default;
            root.outputs = outputs;
        } else {
            const all = obj(root.workspaces);
            const one = obj(all[workspace]);
            if (screen === null) {
                one.default = patch.default;
            } else {
                const outputs = obj(one.outputs);
                outputs[screen] = patch.default;
                one.outputs = outputs;
            }
            all[workspace] = one;
            root.workspaces = all;
        }
        // `source` is global, so only a change to the global default may set it.
        //
        // Setting it from a scoped write turned the folder slideshow off everywhere to
        // put one image on one screen, and clearing that override afterwards left
        // folder mode off because nothing turned it back on. A per-workspace entry
        // already overrides folder mode on its own (see CONFIG.md), so it needs no help.
        if (patch.source && workspace === null && screen === null) root.source = patch.source;
        if (patch.theme) root.theme = patch.theme;
        return patchWp(root);
    };

    const applyWall = (path, mode = null, scope = scopeNow()) => {
        const unpicked = unpickedPictures(wp(), packs);
        const packed = scope.workspace === null ? unpicked : null;
        // A pick for one mode keeps what the grid marks for the other.
        const next = withPick(shownWallpapers(wp(), scope, unpicked), path, mode);
        // A per-monitor override does nothing while the folder slideshow is running:
        // resolveSource is global, so folder mode draws from the folder on every screen
        // and never consults `outputs`. Rather than silently do nothing, or silently
        // switch the whole desktop to image mode to make it work, tell the user. (A
        // per-workspace override is different: it wins over folder mode by design.)
        // Ask the same question the daemon asks, not just the explicit setting: `source`
        // unset means "image if one is configured anywhere, otherwise the folder", so a
        // fresh config with pictures in ~/Pictures/wallpaper is running the slideshow
        // while `source === 'folder'` is false. Checking only the explicit value let a
        // per-monitor image through, flipping the global resolver to image mode and
        // stopping the slideshow on every screen. Mirrors resolveSource/anyConfiguredImage
        // in workspace-wallpaper.
        const resolvesToFolder = () => {
            const w = wp();
            if (w.source === 'folder') return true;
            if (w.source === 'image') return false;
            const themed = (v) => (typeof v === 'string' ? v : (v?.light || v?.dark || null));
            if (themed(w.default)) return false;
            const outs = w.outputs && typeof w.outputs === 'object' ? w.outputs : {};
            return !Object.keys(outs).some((k) => themed(outs[k]));
        };
        const folderMode = !packed && resolvesToFolder();
        if (folderMode && scope.screen !== null && scope.workspace === null) {
            ctx.oops(
                'Per-monitor wallpapers require image mode. Folder slideshow uses the '
                + 'same folder on every screen. Pick a single image first, '
                + 'or set a wallpaper for a workspace instead.');
            return;
        }
        // A wallpaper that is fixed to one mode would never show the other's picture.
        const fixed = mode && ['light', 'dark'].includes(wp().theme);
        const patch = { source: 'image', default: next, ...(fixed ? { theme: 'auto' } : {}) };
        // The other screens keep the picture of the package. `from_package` says that nobody picked it.
        if (packed && scope.screen !== null) {
            patchWp({ ...patch, default: packed, from_package: packed, outputs: { [scope.screen]: next } });
        }
        else patchScope(patch, scope);
        refreshOverrides();
    };

    // --- Wallpaper grid (3 to 5 homogeneous screen-shaped columns + Add picture tile) ---
    // No inner ScrolledWindow: nested scrolling squeezed the browser into a
    // ~2-row sliver (live finding). The FlowBox takes its natural height and
    // the page's own scroll does the scrolling, GNOME-style.
    const wallFlow = new Gtk.FlowBox({
        selection_mode: Gtk.SelectionMode.NONE,
        activate_on_single_click: true,
        min_children_per_line: 3,
        max_children_per_line: 5,
        column_spacing: 8,
        row_spacing: 8,
        homogeneous: true,
        margin_top: 8,
        margin_bottom: 12,
        margin_start: 12,
        margin_end: 12,
    });
    wallFlow.add_css_class('wp-grid');
    holdClicks(Gtk, wallFlow);

    const tileLayouts = [];
    const tiles = [];
    const tileByPath = new Map();
    // Tiles for wallpapers outside the scanned folders, least recently used first.
    // Each one holds a decoded texture, so only the ones the config uses and the
    // last EXTRA_TILE_LIMIT others stay. The rest go when a new one is added.
    const extraOrder = [];
    let scannedPaths = null; // Set once the scan finishes

    // The first tile is the desktop without a picture. The config can say that only for
    // every screen and workspace at once.
    const plainLayout = new TileAspectLayout(ASPECT, TILE_MIN_W, TILE_NAT_W);
    tileLayouts.push(plainLayout);
    const plainSurface = plainDesktop();
    plainSurface.add_css_class('wp-tile-surface');
    plainSurface.set_overflow(Gtk.Overflow.HIDDEN);
    const plainHolder = new Gtk.Box({ overflow: Gtk.Overflow.HIDDEN });
    plainHolder.set_layout_manager(plainLayout);
    plainHolder.append(plainSurface);
    const plainChild = new Gtk.FlowBoxChild({ child: plainHolder, tooltip_text: 'No picture, only a color' });
    plainChild.add_css_class('wp-tile');
    wallFlow.append(plainChild);

    // "Add picture" tile stays permanently at the end of the grid.
    const addLayout = new TileAspectLayout(ASPECT, TILE_MIN_W, TILE_NAT_W);
    tileLayouts.push(addLayout);
    const addInner = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 4,
        halign: Gtk.Align.CENTER,
        valign: Gtk.Align.CENTER,
    });
    const addIcon = Gtk.Image.new_from_icon_name('list-add-symbolic');
    addIcon.set_pixel_size(20);
    const addLabel = new Gtk.Label({ label: 'Add picture', ellipsize: 3 });
    addLabel.add_css_class('wp-add-label');
    addInner.append(addIcon);
    addInner.append(addLabel);
    const addSurface = new Gtk.Box({
        halign: Gtk.Align.FILL,
        valign: Gtk.Align.FILL,
        hexpand: true,
        vexpand: true,
    });
    addSurface.add_css_class('wp-add-surface');
    addSurface.append(addInner);
    addInner.set_hexpand(true);
    addInner.set_vexpand(true);
    const addHolder = new Gtk.Box();
    addHolder.set_layout_manager(addLayout);
    addHolder.set_overflow(Gtk.Overflow.HIDDEN);
    addHolder.append(addSurface);
    const addChild = new Gtk.FlowBoxChild({
        child: addHolder,
        tooltip_text: 'Add a wallpaper image from your files',
    });
    addChild.add_css_class('wp-tile');
    addChild.add_css_class('wp-add-tile');
    addChild.update_property([Gtk.AccessibleProperty.LABEL], ['Add picture']);
    addChild._isAddTile = true;
    wallFlow.append(addChild);

    // Logical target width covers cells at 3, 4, and 5 columns without upscaling.
    const THUMB_LOGICAL_W = 152;
    const thumbTargetSize = () => {
        const scale = currentScale();
        const w = Math.max(1, Math.round(THUMB_LOGICAL_W * scale));
        const h = Math.max(1, Math.round(w / ASPECT));
        return [w, h, `${w}x${h}`];
    };

    // One decoder at a time bounds peak memory even for 8K originals.
    let thumbIdleId = 0;
    let thumbTick = 0;
    let thumbCancel = null;
    // Pictures that failed to decode. The config can still name them.
    const unreadable = new Set();
    const stopThumbLoader = () => {
        if (thumbIdleId) GLib.source_remove(thumbIdleId);
        thumbIdleId = 0;
        if (thumbTick) widget.remove_tick_callback(thumbTick);
        thumbTick = 0;
        thumbCancel?.cancel();
        thumbCancel = null;
    };

    const removeTile = (tile) => {
        tile.cancel?.cancel();
        tile.pic.set_paintable(null);
        const at = extraOrder.indexOf(tile.path);
        if (at >= 0) extraOrder.splice(at, 1);
        tileByPath.delete(tile.path);
        const idx = tiles.indexOf(tile);
        if (idx >= 0) tiles.splice(idx, 1);
        const lIdx = tileLayouts.indexOf(tile.layout);
        if (lIdx >= 0) tileLayouts.splice(lIdx, 1);
        if (tile.flowChild.get_parent() === wallFlow) wallFlow.remove(tile.flowChild);
    };

    // The adjustment changes before GtkViewport moves its child. Measure
    // tiles in content coordinates and compare against the new scroll value.
    const scroll = widget.get_vadjustment();
    const nearViewport = (tile) => {
        const h = tile.flowChild.get_height();
        if (!h) return false;
        const content = widget.get_child().get_child();
        const [ok, , y] = tile.flowChild.translate_coordinates(content, 0, 0);
        const top = scroll.get_value();
        return ok && y + 2 * h >= top && y <= top + scroll.get_page_size() + h;
    };
    const enqueueMissingThumbs = () => {
        if (tornDown || !pageActive || thumbIdleId || thumbCancel) return;
        thumbIdleId = GLib.idle_add(GLib.PRIORITY_LOW, () => {
            thumbIdleId = 0;
            const [texW, texH, key] = thumbTargetSize();
            const tile = tiles.find(t => t.loadedKey !== key && nearViewport(t));
            if (!tile) {
                // A tile added to a finished row has no height until the next
                // layout, and no scroll event follows to ask again.
                if (!thumbTick && tiles.some(t => t.loadedKey !== key && !t.flowChild.get_height())) {
                    thumbTick = widget.add_tick_callback(() => {
                        thumbTick = 0;
                        enqueueMissingThumbs();
                        return GLib.SOURCE_REMOVE;
                    });
                }
                return GLib.SOURCE_REMOVE;
            }
            const cancel = new Gio.Cancellable();
            thumbCancel = tile.cancel = cancel;
            croppedTextureAsync(tile.path, texW, texH, cancel, { maxDecode: 768 })
                .then((tex) => {
                    if (cancel.is_cancelled()) return;
                    tile.loadedKey = key;
                    tile.pic.set_paintable(tex);
                })
                .catch((err) => {
                    if (cancel.is_cancelled()) return;
                    printerr(`workspace-settings: could not read ${tile.path}: ${err}`);
                    unreadable.add(tile.path);
                    removeTile(tile);
                })
                .finally(() => {
                    if (tile.cancel === cancel) tile.cancel = null;
                    if (thumbCancel === cancel) {
                        thumbCancel = null;
                        enqueueMissingThumbs();
                    }
                });
            return GLib.SOURCE_REMOVE;
        });
    };

    const createWallpaperTile = (path) => {
        const layout = new TileAspectLayout(ASPECT, TILE_MIN_W, TILE_NAT_W);
        tileLayouts.push(layout);
        const pic = new Gtk.Picture({
            can_shrink: true,
            content_fit: Gtk.ContentFit.COVER,
        });
        const surface = new Gtk.Box();
        surface.add_css_class('wp-tile-surface');
        surface.set_overflow(Gtk.Overflow.HIDDEN);
        surface.append(pic);
        pic.set_hexpand(true);
        pic.set_vexpand(true);

        const name = labels.get(path) ?? GLib.path_get_basename(path);
        const pick = modePick(name, (mode) => choose(path, mode));
        const overlay = new Gtk.Overlay({ child: surface });
        overlay.add_overlay(pick.widget);

        const holder = new Gtk.Box();
        holder.set_layout_manager(layout);
        holder.set_overflow(Gtk.Overflow.HIDDEN);
        holder.append(overlay);

        const flowChild = new Gtk.FlowBoxChild({
            child: holder,
            tooltip_text: labels.get(path) ?? pathTip(path, GLib.get_home_dir()),
        });
        flowChild.add_css_class('wp-tile');
        flowChild.update_property([Gtk.AccessibleProperty.LABEL], [name]);
        flowChild._wpPath = path;

        // Insert right before the trailing "Add picture" tile.
        wallFlow.insert(flowChild, tiles.length + 1);

        const tile = {
            path,
            name,
            layout,
            pic,
            pick,
            flowChild,
            loadedKey: null,
            cancel: null,
        };
        tiles.push(tile);
        tileByPath.set(path, tile);
        return tile;
    };

    const pruneExtraTiles = () => {
        if (!scannedPaths) return;
        for (const path of extraTilesToEvict(extraOrder, configuredWallpaperPaths(wp()))) {
            extraOrder.splice(extraOrder.indexOf(path), 1);
            const tile = tileByPath.get(path);
            if (tile) removeTile(tile);
        }
    };

    ensureTileForPath = (path, thumb = null) => {
        if (!path) return;
        unreadable.delete(path);
        if (!scannedPaths?.has(path)) {
            const at = extraOrder.indexOf(path);
            if (at >= 0) extraOrder.splice(at, 1);
            extraOrder.push(path);
        }
        if (!tileByPath.has(path)) {
            const tile = createWallpaperTile(path);
            // The pick's decode is the thumbnail, unless the window changed screen or
            // scale while it ran. Then the tile gets a fresh decode at the new size.
            if (thumb && thumb.key === thumbTargetSize()[2]) {
                tile.loadedKey = thumb.key;
                tile.pic.set_paintable(thumb.tex);
            } else enqueueMissingThumbs();
        }
        pruneExtraTiles();
    };

    syncWallSelection = (cfg = null) => {
        const w = cfg ?? wp();
        const screenConn = pickScreen > 0 && screens[pickScreen - 1] ? screens[pickScreen - 1].name : null;
        const wsIdx = pickWorkspace > 0 ? pickWorkspace - 1 : null;
        const now = shownWallpapers(w, { screen: screenConn, workspace: wsIdx }, unpickedPictures(w, packs));
        // A current wallpaper outside the scanned folders has no tile, so the
        // grid would show nothing as current. Add one once the scan is done, so
        // the scanned order stays intact.
        if (scannedPaths) {
            for (const path of [now.light, now.dark]) {
                if (path && !tileByPath.has(path) && !unreadable.has(path)) {
                    ensureTileForPath(path);
                }
            }
            // A config change can free an out-of-scan tile the config no longer uses.
            pruneExtraTiles();
        }
        plainChild.set_visible(screenConn === null && wsIdx === null);
        const plain = showsPlain(w, packs);
        if (plain) plainChild.add_css_class('current');
        else plainChild.remove_css_class('current');
        plainChild.update_property([Gtk.AccessibleProperty.LABEL], [plain ? 'No picture, current wallpaper' : 'No picture']);
        plainChild.update_state([Gtk.AccessibleState.SELECTED], [plain ? 1 : 0]);
        for (const tile of tiles) {
            const used = { light: tile.path === now.light, dark: tile.path === now.dark };
            const isCurrent = used.light || used.dark;
            tile.pick.show(used);
            if (isCurrent) tile.flowChild.add_css_class('current');
            else tile.flowChild.remove_css_class('current');
            tile.flowChild.update_property([Gtk.AccessibleProperty.LABEL], [!isCurrent ? tile.name
                : `${tile.name}, current ${used.light && used.dark ? '' : used.light ? 'light ' : 'dark '}wallpaper`]);
            // SELECTED holds an int (boolean or undefined); a JS boolean is dropped.
            tile.flowChild.update_state([Gtk.AccessibleState.SELECTED], [isCurrent ? 1 : 0]);
        }
    };

    function choose(path, mode = null) {
        // Re-picking an out-of-scan tile makes it the most recently used one.
        if (extraOrder.includes(path)) ensureTileForPath(path);
        applyWall(path, mode);
    }

    wallFlow.connect('child-activated', (_fb, child) => {
        if (child._isAddTile) {
            // The picture is for what is chosen now, also when the user picks another screen meanwhile.
            const scope = scopeNow();
            openWallpaperFileDialog((path, thumb) => {
                ensureTileForPath(path, thumb);
                applyWall(path, null, scope);
            });
            return;
        }
        if (child === plainChild) patchWp({ source: 'image', default: undefined, from_package: undefined });
        else if (child._wpPath) choose(child._wpPath);
    });

    let scanTick = 0;
    let loadCancel = null;
    const addTiles = (paths) => {
        let index = 0;
        scanTick = widget.add_tick_callback(() => {
            const until = GLib.get_monotonic_time() + 2500;
            while (index < paths.length) {
                const path = paths[index++];
                if (!tileByPath.has(path)) createWallpaperTile(path);
                if (GLib.get_monotonic_time() >= until) return GLib.SOURCE_CONTINUE;
            }
            scanTick = 0;
            finishScan(paths);
            return GLib.SOURCE_REMOVE;
        });
    };
    const finishScan = (paths) => {
        scannedPaths = new Set(paths);
        // A pick made before the scan finished may turn out to be in a scanned folder.
        for (let i = extraOrder.length - 1; i >= 0; i--) {
            if (scannedPaths.has(extraOrder[i])) extraOrder.splice(i, 1);
        }
        syncWallSelection();
        enqueueMissingThumbs();
    };

    let scopesReady = false;
    const addScopes = ([sc, wc]) => {
        scopesReady = true;
        screens = sc;
        wsCount = wc;
        let added = false;
        if (screens.length > 1) {
            const sSep = new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });
            sSep.add_css_class('settings-row-sep');
            scopeExtraBox.append(sSep);
            const screenR = comboRow('Screen', 'Which monitor this wallpaper is for',
                ['All screens', ...screens.map((o) => o.label)], 0, (idx) => {
                    pickScreen = idx;
                    syncWallSelection();
                });
            scopeExtraBox.append(screenR);
            added = true;
        }
        if (wsCount > 1) {
            const wSep = new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });
            wSep.add_css_class('settings-row-sep');
            scopeExtraBox.append(wSep);
            const workspaceR = comboRow('Workspace', 'Which workspace this wallpaper is for',
                ['All workspaces', ...Array.from({ length: wsCount }, (_, i) => `Workspace ${i + 1}`)],
                0, (idx) => {
                    pickWorkspace = idx;
                    syncWallSelection();
                });
            scopeExtraBox.append(workspaceR);
            added = true;
        }
        scopeExtraBox.set_visible(added);
        refreshOverrides();
        syncWallSelection();
    };

    // --- what is currently overridden, and how to undo it ------------------------
    //
    // An override you cannot see is a trap: the wallpaper on one screen stops matching
    // the others and nothing in the UI says why or offers to undo it. Every scope that
    // holds an image is listed here with a way to clear it.
    const overrideBox = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL, spacing: 4,
        margin_start: 10, margin_end: 10, margin_bottom: 8,
    });
    const nameOfPath = (v) => {
        const one = typeof v === 'string' ? v : (v?.dark || v?.light || null);
        return one ? GLib.path_get_basename(one) : null;
    };
    const clearScope = (wsIdx, connector) => {
        const root = wsIdx === null ? withoutScreen(wp(), connector) : { ...wp() };
        const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? { ...v } : {});
        if (wsIdx !== null) {
            const all = obj(root.workspaces);
            const one = obj(all[String(wsIdx)]);
            if (connector === null) {
                delete one.default;
            } else {
                const outputs = obj(one.outputs);
                delete outputs[connector];
                if (Object.keys(outputs).length) one.outputs = outputs;
                else delete one.outputs;
            }
            // An empty scope is removed rather than left as {}: it would resolve to
            // nothing anyway, and a config full of empty objects is harder to read.
            if (Object.keys(one).length) all[String(wsIdx)] = one;
            else delete all[String(wsIdx)];
            root.workspaces = Object.keys(all).length ? all : undefined;
        }
        patchWp(root);
        refreshOverrides();
    };
    function refreshOverrides(cfg = null) {
        for (let c = overrideBox.get_first_child(); c; c = overrideBox.get_first_child()) {
            overrideBox.remove(c);
        }
        const w = cfg ?? wp();
        const obj = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});
        const labelFor = (conn) =>
            screens.find((o) => o.name === conn)?.label || conn;
        const entries = [];
        for (const [conn, v] of Object.entries(obj(w.outputs))) {
            const n = nameOfPath(v);
            if (n) entries.push({ text: `${labelFor(conn)}: ${n}`, ws: null, conn });
        }
        for (const [ws, scope] of Object.entries(obj(w.workspaces))) {
            const sc = obj(scope);
            const n = nameOfPath(sc.default);
            if (n) entries.push({ text: `Workspace ${Number(ws) + 1}: ${n}`, ws: Number(ws), conn: null });
            for (const [conn, v] of Object.entries(obj(sc.outputs))) {
                const m = nameOfPath(v);
                if (m) {
                    entries.push({
                        text: `Workspace ${Number(ws) + 1} · ${labelFor(conn)}: ${m}`,
                        ws: Number(ws),
                        conn,
                    });
                }
            }
        }
        if (!entries.length) {
            overrideBox.set_visible(false);
            return;
        }
        overrideBox.set_visible(true);
        overrideBox.append(dim('Overrides. These screens and workspaces ignore the wallpaper above'));
        for (const e of entries) {
            const line = new Gtk.Box({ spacing: 8 });
            const lbl = new Gtk.Label({ label: e.text, xalign: 0, hexpand: true, ellipsize: 3 });
            const clear = new Gtk.Button({ label: 'Clear' });
            clear.add_css_class('flat');
            clear.connect('clicked', () => clearScope(e.ws, e.conn));
            line.append(lbl);
            line.append(clear);
            overrideBox.append(line);
        }
    }

    const wg = group('Wallpapers on this system', [howR]);
    wg._card.append(scopeExtraBox);
    wg._card.append(overrideBox);
    wg._card.append(wallFlow);
    box.append(wg);
    box.append(dim('Per-screen and per-workspace wallpapers are saved in config.json.'));
    refreshOverrides(wp());

    yield;

    // --- Desktop icons ---
    // wallpaper.desktop = { icons, stacks }. Stacks depend on icons: the switch
    // greys out rather than hiding, and the stored stacks value survives an
    // icons off/on cycle (the daemon's resolver ignores stacks without icons),
    // so toggling icons back restores the user's stacks choice.
    const desk = () => {
        const d = wp().desktop;
        return d && typeof d === 'object' ? d : {};
    };
    const wpNow = wp();
    const initDesk = wpNow.desktop && typeof wpNow.desktop === 'object' ? wpNow.desktop : {};
    const patchDesktop = (patch) => patchWp({ desktop: { ...desk(), ...patch } });
    // Revert a switch to its persisted value without re-triggering onToggle.
    let reverting = false;
    const revert = (sw, value) => {
        reverting = true;
        sw.set_active(value);
        reverting = false;
    };
    const stacksR = switchRow('Use stacks', 'Group loose desktop files into stacks by kind',
        initDesk.stacks === true, (on, sw) => {
            if (reverting) return;
            if (!patchDesktop({ stacks: on })) revert(sw, desk().stacks === true);
        });
    const iconsR = switchRow('Show desktop icons', 'Show files from ~/Desktop on the wallpaper',
        initDesk.icons === true, (on, sw) => {
            if (reverting) return;
            // Only follow through on a landed write: a failed write is reverted
            // so the switch never shows an unpersisted state.
            if (patchDesktop({ icons: on })) stacksR._switch.set_sensitive(on);
            else revert(sw, desk().icons === true);
        });
    stacksR._switch.set_sensitive(initDesk.icons === true);
    box.append(group('Desktop', [iconsR, stacksR]));
    yield;

    // Windows (config `windows`): corner rounding and the open, close, and move
    // animations the compositor draws. Merged inside the config write's race
    // guard, since `windows` is written as one object.
    const parseWindows = (w) => ({
        radius: Number.isInteger(w.radius) ? Math.max(0, Math.min(64, w.radius)) : 12,
        animations: w.animations !== false,
    });
    const windowsCfg = () => {
        const c = activeConfig();
        return parseWindows(c !== 'corrupt' ? obj(c.windows) : {});
    };
    const initWindows = windowsCfg();
    const patchWindows = (patch) => mutateConfig((cfg) => {
        cfg.windows = { ...obj(cfg.windows), ...patch };
    });
    const winGuard = saveGuard(ctx, 'Could not save settings. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.');
    const radiusR = spinRow('Rounded corners', 'Corner radius of app windows in pixels. Set 0 for square corners',
        initWindows.radius, (v, spin) => {
            if (winGuard.reverting) return;
            winGuard.check(patchWindows({ radius: v }), () => spin.set_value(windowsCfg().radius));
        }, { min: 0, max: 64, step: 1 });
    const animR = switchRow('Animate windows', 'Animate windows when opening, closing, or moving',
        initWindows.animations, (on, sw) => {
            if (reverting) return;
            if (!patchWindows({ animations: on })) revert(sw, windowsCfg().animations);
        });
    // `animations.curve` (workspace-theme/easing.js): how every animation in the
    // shell speeds up and slows down. The compositor and each component pick
    // up a change when config.json is saved.
    const MOTION_CURVES = [
        ['smooth', 'Smooth'],
        ['ease-in-out', 'Ease in and out'],
        ['springy', 'Springy'],
        ['linear', 'Linear'],
    ];
    const curveNow = () => {
        const c = activeConfig();
        return curveFromConfig(c === 'corrupt' ? {} : c);
    };
    const curveIndex = (name) => Math.max(0, MOTION_CURVES.findIndex(([id]) => id === name));
    const curveR = comboRow('Motion curve', 'How windows, the overview, and the bars speed up and slow down',
        MOTION_CURVES.map(([, label]) => label), curveIndex(curveNow()), (i, dd) => {
            if (winGuard.reverting) return;
            const curve = MOTION_CURVES[i]?.[0];
            if (!curve) return;
            const ok = mutateConfig((cfg) => {
                cfg.animations = { ...obj(cfg.animations), curve };
            });
            winGuard.check(ok, () => dd.set_selected(curveIndex(curveNow())));
        });
    box.append(group('Windows', [...titleBarRows(ctx), radiusR, animR, curveR]));
    yield;
    box.append(introGroup(ctx));

    // Which screen this window is on is only knowable once it is mapped, so the
    // screen-shaped widgets are built against the largest monitor and corrected
    // here. Re-run on every map, not just the first: opening this page again
    // after dragging the window to a differently shaped monitor picks up the new
    // shape and re-crops textures asynchronously rather than showing a crop of a
    // crop. Deferring the first preview decode to map also avoids a wasted scale-1
    // decode on HiDPI displays.
    const refreshGeometryAndScale = () => {
        const nextAspect = aspectUnder(widget);
        const nextScale = currentScale();
        const aspectChanged = Boolean(nextAspect && Math.abs(nextAspect - ASPECT) >= 0.001);
        const scaleChanged = nextScale !== lastScale;
        if (aspectChanged) {
            ASPECT = nextAspect;
            previewLayout.setAspect(ASPECT);
            for (const layout of tileLayouts) layout.setAspect(ASPECT);
        }
        if (scaleChanged) lastScale = nextScale;
        if (aspectChanged || scaleChanged) {
            stopThumbLoader();
            for (const p of previews) p.forget();
        }
    };

    // Moving the window to a differently shaped monitor at the same scale changes
    // neither the page's mapping nor its scale factor, so watch the surface's
    // monitors too. Leave matters as much as enter: while the window spans two
    // monitors, the old one is still the surface's monitor until it leaves it.
    let watchedSurface = null;
    const surfaceSigIds = [];
    // The screens the window is on. On a hidden workspace it is on none, and GTK then
    // names any of them, so the pictures keep the shape they have and none is loaded.
    const shownOn = new Set();
    const onMonitorsChanged = () => {
        if (tornDown || !pageActive || shownOn.size === 0) return;
        refreshGeometryAndScale();
        syncPreview();
        enqueueMissingThumbs();
    };
    const unwatchSurface = () => {
        if (watchedSurface) {
            for (const id of surfaceSigIds) {
                try { watchedSurface.disconnect(id); } catch (_e) { /* already gone */ }
            }
        }
        surfaceSigIds.length = 0;
        shownOn.clear();
        watchedSurface = null;
    };
    const watchSurface = () => {
        const surface = widget.get_root()?.get_surface() ?? null;
        if (surface === watchedSurface) return;
        unwatchSurface();
        if (!surface) return;
        watchedSurface = surface;
        const now = Gdk.Display.get_default()?.get_monitor_at_surface(surface);
        if (now) shownOn.add(now);
        surfaceSigIds.push(surface.connect('enter-monitor', (_s, monitor) => {
            shownOn.add(monitor);
            onMonitorsChanged();
        }));
        surfaceSigIds.push(surface.connect('leave-monitor', (_s, monitor) => {
            shownOn.delete(monitor);
            if (shownOn.size === 0) stopThumbLoader();
            else onMonitorsChanged();
        }));
    };

    scroll.connect('changed', enqueueMissingThumbs);
    scroll.connect('value-changed', enqueueMissingThumbs);
    widget.connect('notify::scale-factor', onMonitorsChanged);
    ctx.onTeardown(() => { tornDown = true; });

    const start = () => {
        if (tornDown) return;
        pageActive = true;
        watchSurface();
        refreshGeometryAndScale();
        // A profile, or an edit of theme.css, may have changed the theme since.
        const theme = currentThemeId();
        if (theme !== shownTheme) rebuildCards(theme);
        syncAccent();
        syncPreview();
        syncWallSelection();
        enqueueMissingThumbs();
        const cancel = new Gio.Cancellable();
        loadCancel = cancel;
        if (!scannedPaths) {
            offeredWallpapers(packs, cancel).then((paths) => {
                if (!cancel.is_cancelled()) addTiles(paths);
            });
        }
        if (!scopesReady) {
            Promise.all([listScreensAsync(cancel), workspaceCountAsync(cancel)]).then((data) => {
                if (!cancel.is_cancelled()) addScopes(data);
            });
        }
    };
    const stop = () => {
        pageActive = false;
        loadCancel?.cancel();
        if (scanTick) widget.remove_tick_callback(scanTick);
        scanTick = 0;
        pickCancel?.cancel();
        pickCancel = null;
        unwatchSurface();
        for (const p of previews) p.stop();
        stopThumbLoader();
    };
    return { start, stop };
}

export default {
    id: 'appearance',
    staged: true,
    title: 'Appearance',
    icon: 'applications-graphics-symbolic',
    group: 'Display & shell',
    keywords: ['theme', 'style', 'wallpaper', 'background', 'color', 'dark', 'css', 'desktop', 'icons', 'stacks',
        'blur', 'transparency', 'translucent', 'opacity', 'glass', 'intro', 'login', 'animation', 'motion', 'easing'],
    sections: [
        { title: "Theme", label: "Style", keywords: ["style", "dark mode", "light mode", "css", "workspace", "garden", "bouncepad"] },
        { title: "Apply appearance to apps", keywords: ["accent", "gtk", "qt", "flatpak", "portal", "gnome", "apps"] },
        { title: "Other apps", keywords: ["gtk", "qt", "qt6ct", "kvantum", "libadwaita", "theme"] },
        { title: "Transparency and blur", keywords: ["blur", "transparent", "translucent", "opacity", "glass", "frosted"] },
        { title: "Wallpaper", keywords: ["background", "image"] },
        { title: "A wallpaper for each mode", keywords: ["background", "sun", "moon", "day", "night"] },
        { title: "Wallpaper scaling", keywords: ["zoom", "fit", "stretch", "tile"] },
        { title: "Desktop icons", keywords: ["desktop", "icons", "stacks", "files"] },
        { title: "Title bar buttons", keywords: ["minimise", "minimize", "maximise", "maximize", "buttons", "title bar", "close", "left", "right"] },
        { title: "Windows", keywords: ["corners", "radius", "animation", "motion", "curve", "easing", "smooth", "springy"] },
        { title: "Intro", keywords: ["login", "animation", "startup", "splash", "boot", "sweep", "wordmark"] },
    ],
    build,
};
