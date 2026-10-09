#!/usr/bin/env -S gjs -m
//
// the-wallpaper — the desktop background(s). One wlr-layer-shell BACKGROUND surface per
// monitor (the-core renders the background layer behind all windows), showing an image
// scaled to fit. Supports dark/light variants and a per-monitor image, driven by the
// `wallpaper` section of the shell config (see ../CONFIG.md). Hot-reloads on config change.
//
// Run pointed at the Core's Wayland socket (the supervisor does this):
//   WAYLAND_DISPLAY=wayland-1 GDK_BACKEND=wayland gjs -m wallpaper.js

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import GObject from 'gi://GObject';
import Graphene from 'gi://Graphene';
import { installUserTheme } from '../the-theme/theme.js';

let _themeMonitor = null; // keeps the theme file watch alive
let _colorScheme = null; // GSettings handle for the system light/dark preference
let _lastTheme = null; // the light/dark choice the current surfaces were built with
import LayerShell from 'gi://Gtk4LayerShell';
import cairo from 'cairo';
import system from 'system';

import { attachDesktopMenu } from './desktop-menu.js';
import { enterEditMode, resumeEditModeIfActive } from './edit-mode.js';
import { attachDesktopIcons, closeDesktopPopovers } from './desktop-icons.js';
import { fileMtime } from './mtime.js';

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const SETTINGS_PATH = GLib.build_filenamev([SELF_DIR, 'settings.js']);

// ---- Config (self-contained: only the wallpaper section, never throws) -----------------

// First existing of: $THESHELL_CONFIG, XDG user config, system config, in-tree default.
function resolveConfigPath() {
    const candidates = [
        GLib.getenv('THESHELL_CONFIG'),
        GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']),
        '/etc/xdg/theshell/config.json',
        GLib.build_filenamev([SELF_DIR, '..', 'config', 'config.default.json']),
    ];
    for (const p of candidates) {
        if (p && GLib.file_test(p, GLib.FileTest.EXISTS)) return p;
    }
    return null;
}

// Returns the `wallpaper` object (or {} if absent/unreadable). Never throws.
function loadWallpaper() {
    const path = resolveConfigPath();
    if (!path) return {};
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        if (!ok) return {};
        const raw = JSON.parse(new TextDecoder().decode(bytes));
        return raw && typeof raw.wallpaper === 'object' && raw.wallpaper !== null ? raw.wallpaper : {};
    } catch (e) {
        logError(e, 'the-wallpaper: could not read the config');
        return {};
    }
}

// dark/light: an explicit `theme` wins; otherwise 'auto' reads the GNOME color-scheme
// (falls back to light if that schema isn't installed).
function resolveTheme(wp) {
    if (wp.theme === 'dark' || wp.theme === 'light') return wp.theme;
    try {
        const source = Gio.SettingsSchemaSource.get_default();
        if (source && source.lookup('org.gnome.desktop.interface', true)) {
            const settings = Gio.Settings.new('org.gnome.desktop.interface');
            return settings.get_string('color-scheme') === 'prefer-dark' ? 'dark' : 'light';
        }
    } catch (e) {
        // no schema / no settings — fall through to light
    }
    return 'light';
}

// One image entry → a path for `theme`. An entry is either a string (same image for
// both themes) or { light, dark }. `null` for anything else (never hand file_test a
// non-string).
function pickThemed(entry, theme) {
    if (typeof entry === 'string') return entry;
    if (entry && typeof entry === 'object') {
        const v = entry[theme] || entry.light || entry.dark;
        return typeof v === 'string' ? v : null;
    }
    return null;
}

// Resolve a `{ default, outputs }` scope to an image path for a monitor + theme:
// per-output override → scope default → null.
function imageInScope(scope, connector, theme) {
    if (!scope || typeof scope !== 'object') return null;
    const outputs = scope.outputs && typeof scope.outputs === 'object' ? scope.outputs : {};
    return pickThemed(connector ? outputs[connector] : null, theme) || pickThemed(scope.default, theme);
}

// The PER-WORKSPACE image override for a monitor + theme, or null if this workspace has
// no override (→ fall back to the global source: folder slideshow or global image). The
// config's `workspaces` is a map keyed by workspace index: { "0": { default, outputs } }.
function imageForWorkspace(wp, connector, theme, ws) {
    const wss = wp.workspaces && typeof wp.workspaces === 'object' ? wp.workspaces : {};
    return imageInScope(wss[String(ws)], connector, theme);
}

// The image path for a monitor + theme (global scope): per-output override → default →
// null. (Per-workspace overrides are resolved separately in makeContent.)
function imageFor(wp, connector, theme) {
    return imageInScope(wp, connector, theme);
}

// Scaling modes → a canonical name. Familiar aliases accepted (zoom/fit/stretch/tiled).
const MODE_ALIAS = {
    cover: 'cover', zoom: 'cover', // fill the screen, cropping overflow (default)
    contain: 'contain', fit: 'contain', // fit the whole image, letterboxed
    fill: 'fill', stretch: 'fill', // stretch to fill, may distort
    center: 'center', centered: 'center', // natural size, centered (scaled down only)
    tile: 'tile', tiled: 'tile', // repeat the image to fill
};
function normalizeMode(m) {
    return MODE_ALIAS[m] || 'cover';
}

// Non-tile modes map straight to a Gtk.Picture content-fit; 'tile' is handled separately.
const CONTENT_FIT = {
    cover: Gtk.ContentFit.COVER,
    contain: Gtk.ContentFit.CONTAIN,
    fill: Gtk.ContentFit.FILL,
    center: Gtk.ContentFit.SCALE_DOWN,
};

/**
 * Decode `path` at the size this SCREEN needs, rather than at the size the file
 * happens to be.
 *
 * A wallpaper is loaded once per monitor, and `Gtk.Picture.set_filename` decodes the
 * whole file every time. A 5120x3200 photograph is 6.5MB on disk and 62MB decoded, so
 * three monitors cost ~190MB of pixels plus a GPU copy each — to draw at most 2560x1440
 * of it. Measured on a live session: 346MB resident for one wallpaper.
 *
 * The three screens COMBINED are 7.8 megapixels against the file's 16.4, which is why
 * the fix is not "share one copy between them" but "never hold the full-size copy at
 * all". Each screen decodes what it will actually draw: ~30MB for all three.
 *
 * `target` is the monitor size in device pixels. Returns a Gdk.Texture, or null.
 */
/**
 * Decoded wallpapers, keyed by image + mode + SHAPE.
 *
 * Two screens of the same aspect want the same crop of the same picture at different
 * sizes, so one texture at the larger size serves both — a 2560x1440 texture drawn on
 * a 1920x1080 screen is just a downscale. On this desk that is 7.9MB saved, a third of
 * what the wallpaper holds.
 *
 * Sharing a single master across DIFFERENT aspects does not pay: a portrait screen's
 * cover crop uses the full height of the source and a landscape one uses the full
 * width, so between them they need the whole image — 22.5MB for a master that keeps
 * everyone sharp, against 22.0MB for one texture per aspect. Same memory, much more
 * machinery, and no plain Gtk.Picture.
 *
 * Survives a rebuild on purpose (see rebuildAll): the key names everything that
 * decides the pixels, so a changed wallpaper decodes and an unchanged one is reused.
 */
let _textures = new Map();
/**
 * How many decoded wallpapers to keep.
 *
 * The cache exists to let screens of the same shape share one texture, which only ever
 * happens WITHIN a single build pass — and a pass touches at most one image per monitor.
 * Six covers a generous monitor count and bounds the thing absolutely.
 *
 * The bound is the point. Keyed by image path, an unbounded cache grows by one
 * screen-sized texture per image ever shown: a folder slideshow advancing every few
 * minutes, or per-workspace wallpapers, would accumulate them for the life of the
 * session — in the component whose entire purpose here was to stop doing that.
 */
const MAX_TEXTURES = 6;
/** Only for a deliberate reset; a rebuild no longer clears (see rebuildAll). */
function clearTextureCache() {
    _textures = new Map();
}
function rememberTexture(key, texture) {
    // Re-inserting moves a key to the end, so Map iteration order is least-recent-first
    // and the oldest entry is the one to drop.
    _textures.delete(key);
    _textures.set(key, texture);
    while (_textures.size > MAX_TEXTURES) {
        const oldest = _textures.keys().next().value;
        if (oldest === undefined) break;
        _textures.delete(oldest);
    }
}

function decodeForScreen(path, mode, target) {
    if (!target || !(target.w > 0) || !(target.h > 0)) return null;
    const { w, h } = target;
    // Rounded, because 1920/1080 and 2560/1440 are the same shape but not the same
    // float. Four places is finer than any real monitor's aspect and coarse enough
    // that arithmetic noise does not split a shape in two.
    // The mtime is part of the key so the cache can OUTLIVE a rebuild. Everything that
    // changes the pixels is in here: the file, its contents, the mode, and the shape.
    let mtime = 0;
    try {
        mtime = Gio.File.new_for_path(path)
            .query_info('time::modified', Gio.FileQueryInfoFlags.NONE, null)
            .get_attribute_uint64('time::modified');
    } catch (e) {
        mtime = 0;   // unreadable: fall through and decode, the loader will complain
    }
    const key = `${path}|${mode}|${(w / h).toFixed(4)}|${mtime}`;
    const hit = _textures.get(key);
    if (hit) rememberTexture(key, hit);   // a hit is a use: keep it, drop something older
    // A cached texture is reusable when it is at least as big as this screen needs;
    // anything smaller would be upscaled, so decode again and let the bigger one serve
    // both. Only for modes where the texture IS the screen's shape.
    const shareable = mode === 'cover' || mode === 'fill';
    if (shareable && hit && hit.get_width() >= w && hit.get_height() >= h) return hit;
    try {
        if (!imageSizeSane(path)) return null;
        const info = GdkPixbuf.Pixbuf.get_file_info(path);
        const iw = info ? info[1] : 0;
        const ih = info ? info[2] : 0;
        let pb;
        if (mode === 'fill') {
            // Stretched to the screen: the screen's pixels are exactly what is drawn.
            pb = GdkPixbuf.Pixbuf.new_from_file_at_scale(path, w, h, false);
        } else if (mode === 'center') {
            // Natural size, only ever scaled DOWN. An image already smaller than the
            // screen must not be blown up to fill it.
            pb = iw > 0 && ih > 0 && iw <= w && ih <= h
                ? GdkPixbuf.Pixbuf.new_from_file(path)
                : GdkPixbuf.Pixbuf.new_from_file_at_scale(path, w, h, true);
        } else if (mode === 'contain') {
            // Letterboxed: the whole image inside the screen box.
            pb = GdkPixbuf.Pixbuf.new_from_file_at_scale(path, w, h, true);
        } else {
            // cover: scale so the image covers the screen, constraining whichever edge
            // would otherwise fall short, then centre-crop to exactly the screen. The
            // crop is what the compositor would have shown anyway.
            pb = iw > 0 && ih > 0 && iw / ih > w / h
                ? GdkPixbuf.Pixbuf.new_from_file_at_scale(path, -1, h, true)
                : GdkPixbuf.Pixbuf.new_from_file_at_scale(path, w, -1, true);
            const cw = Math.min(w, pb.get_width());
            const ch = Math.min(h, pb.get_height());
            // copy_area into a FRESH pixbuf, not new_subpixbuf.
            //
            // A sub-pixbuf is a VIEW: it shares the parent's buffer and keeps the
            // parent's rowstride, so a texture made from it holds every pixel the crop
            // was supposed to throw away. Measured with six textures cropped from a
            // 3072x1920 parent down to 1080x1920 — which is exactly what a portrait
            // screen asks for here — 25.2 MB each as a sub-pixbuf against 11.7 MB each
            // copied into their own buffer, where the crop itself is 7.9 MB.
            //
            // `.copy()` does NOT fix it: it preserves the parent's stride and measured
            // 26.2 MB. The destination has to be allocated at the crop's own size.
            const cropped = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, true, 8, cw, ch);
            pb.copy_area(
                Math.floor((pb.get_width() - cw) / 2),
                Math.floor((pb.get_height() - ch) / 2),
                cw, ch, cropped, 0, 0
            );
            pb = cropped;
        }
        const texture = Gdk.Texture.new_for_pixbuf(pb);
        if (shareable) rememberTexture(key, texture);
        return texture;
    } catch (e) {
        logError(e, `the-wallpaper: could not decode ${path} for ${w}x${h}`);
        return null;
    }
}

// The image widget for a mode: a tiled DrawingArea, or a Gtk.Picture. Returns null if the
// image can't be loaded (caller falls back to the solid color).
function makeImageWidget(path, mode, target) {
    if (mode === 'tile') {
        const pixbuf = decodeTile(path, target);
        if (!pixbuf) return null;
        const area = new Gtk.DrawingArea({ hexpand: true, vexpand: true });
        area.set_draw_func((_a, cr, w, h) => {
            // Paint the pixbuf as a REPEAT pattern over the whole output → a tiled wall.
            // furry: draws in user space, so tiles aren't HiDPI-crisp on a 2x output — the
            // whole component is scale-unaware today; make it scale-aware as one piece.
            Gdk.cairo_set_source_pixbuf(cr, pixbuf, 0, 0);
            cr.getSource().setExtend(cairo.Extend.REPEAT);
            cr.rectangle(0, 0, w, h);
            cr.fill();
        });
        return area;
    }
    const picture = new Gtk.Picture({ content_fit: CONTENT_FIT[mode] || Gtk.ContentFit.COVER, can_shrink: true });
    // Decoded at the screen's size when we know it. A decode that FAILS with a
    // screen in hand is a failed image — return null so a folder skips it
    // (firstDecodable exists for exactly that, and used to be handed a Picture
    // whatever happened). set_filename is only for callers with no monitor in
    // hand; it decodes the file at its full size.
    if (target) {
        const texture = decodeForScreen(path, mode, target);
        if (!texture) return null;
        picture.set_paintable(texture);
    } else {
        // GTK decodes this at full size too: the same header check applies.
        try {
            if (!imageSizeSane(path)) return null;
        } catch (e) {
            return null;
        }
        picture.set_filename(path);
    }
    return picture;
}

// The pixbuf a tiled wallpaper repeats: decoded once per file+screen (the same
// LRU as the textures, keyed the same way) and never larger than the screen —
// a tile drawn from (0, 0) with REPEAT only ever shows its top-left screen's
// worth, so anything beyond that is pixels held for nothing. It used to be the
// whole file, every rebuild, per monitor. `null` when the file does not decode.
function decodeTile(path, target) {
    const w = target && target.w > 0 ? target.w : 0;
    const h = target && target.h > 0 ? target.h : 0;
    // No screen size means no monitor has been reported, so nothing is visible
    // that a tile could cover. Decoding anyway would either hold the whole source
    // (a valid 100 Mpx file is 400 MB) or guess a crop that is wrong on a large
    // screen. The caller falls back to the solid colour, and the rebuild that
    // follows the first monitor decodes at that monitor's size.
    if (!(w > 0 && h > 0)) return null;
    let mtime = 0;
    try {
        mtime = Gio.File.new_for_path(path)
            .query_info('time::modified', Gio.FileQueryInfoFlags.NONE, null)
            .get_attribute_uint64('time::modified');
    } catch (e) {
        mtime = 0;
    }
    const key = `${path}|tile|${w}x${h}|${mtime}`;
    const hit = _textures.get(key);
    if (hit) {
        rememberTexture(key, hit);
        return hit;
    }
    try {
        if (!imageSizeSane(path)) return null;
        let pb = GdkPixbuf.Pixbuf.new_from_file(path);
        if (pb.get_width() > w || pb.get_height() > h) {
            const cw = Math.min(w, pb.get_width());
            const ch = Math.min(h, pb.get_height());
            const cropped = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, pb.get_has_alpha(), 8, cw, ch);
            pb.copy_area(0, 0, cw, ch, cropped, 0, 0); // a fresh buffer, not a view
            pb = cropped;
        }
        rememberTexture(key, pb);
        return pb;
    } catch (e) {
        logError(e, `the-wallpaper: could not load ${path} for tiling`);
        return null;
    }
}

// Before any decode: the header's dimensions, as an AREA. What a decode
// allocates is width × height × 4 bytes before anything can scale it down, so
// the bound is on pixels, not on either edge: a 20000×2000 panorama for five
// screens is 40 Mpx and fine, a 16384×16384 square is 268 Mpx (a gigabyte) and
// is not a wallpaper. 100 Mpx is well above any spanning image and caps the
// transient at 400 MB.
const MAX_IMAGE_PIXELS = 100_000_000;
function imageSizeSane(path) {
    const info = GdkPixbuf.Pixbuf.get_file_info(path);
    if (!info || !info[0]) return true; // unknown format: let the loader decide
    const [, iw, ih] = info;
    if (iw * ih > MAX_IMAGE_PIXELS) {
        log(`the-wallpaper: ${path} is ${iw}x${ih}; refusing to decode more than ${MAX_IMAGE_PIXELS / 1e6} Mpx`);
        return false;
    }
    return true;
}

// ---- Folder source (slideshow / random / static from a directory of images) ------------

const IMAGE_EXTS = ['.jpg', '.jpeg', '.png', '.webp', '.bmp', '.gif', '.svg'];

function expandPath(p) {
    if (typeof p !== 'string' || p === '') return null;
    if (p === '~') return GLib.get_home_dir();
    if (p.startsWith('~/')) return GLib.build_filenamev([GLib.get_home_dir(), p.slice(2)]);
    return p;
}

function picturesDir() {
    return (
        GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_PICTURES) ||
        GLib.build_filenamev([GLib.get_home_dir(), 'Pictures'])
    );
}

// The folder for a theme: an explicit `folder.<theme>`, else ~/Pictures/wallpaper[-dark].
function resolveFolder(wp, theme) {
    const f = wp.folder && typeof wp.folder === 'object' ? wp.folder : {};
    const explicit = expandPath(f[theme]);
    if (explicit) return explicit;
    return GLib.build_filenamev([picturesDir(), theme === 'dark' ? 'wallpaper-dark' : 'wallpaper']);
}

function resolveSource(wp) {
    // Explicit choice wins. UNSET keeps a CONFIGURED image (the schema stores
    // them in `default` / `outputs`, per theme — the settings UI writes those
    // without setting `source`), but with no image configured anywhere it
    // defaults to the folder source: "image" mode could only ever render the
    // fallback fill, while a fresh session with pictures in ~/Pictures/wallpaper
    // should just show them (an empty folder still falls back to the fill).
    if (wp.source === 'folder') return 'folder';
    if (wp.source === 'image') return 'image';
    return anyConfiguredImage(wp) ? 'image' : 'folder';
}
// Whether ANY global-scope image is configured (either theme — pickThemed falls
// back across themes — or any per-output override).
function anyConfiguredImage(wp) {
    if (pickThemed(wp.default, 'light')) return true;
    const outputs = wp.outputs && typeof wp.outputs === 'object' ? wp.outputs : {};
    return Object.keys(outputs).some((key) => pickThemed(outputs[key], 'light'));
}
// Desktop icons config: `wallpaper.desktop = { icons, stacks }`. Stacks only
// mean anything with icons on — the settings UI greys the toggle out, and the
// resolver enforces the same dependency for hand-edited configs.
function resolveDesktop(wp) {
    const d = wp.desktop && typeof wp.desktop === 'object' ? wp.desktop : {};
    const icons = d.icons === true;
    return { icons, stacks: icons && d.stacks === true };
}
function resolveRotation(wp) {
    const r = wp.folder && wp.folder.rotation;
    return r === 'random' || r === 'static' || r === 'slideshow' ? r : 'slideshow';
}
function resolveInterval(wp) {
    const n = wp.folder && wp.folder.interval;
    if (!Number.isFinite(n)) return 300;
    // 5s floor, 1-day ceiling — must also stay within guint for GLib.timeout_add_seconds.
    return Math.min(Math.max(Math.round(n), 5), 86400);
}
function resolveFade(wp) {
    return !(wp.folder && wp.folder.fade === false); // default on
}

// Sorted list of image file paths in a directory (empty + logged-silent on any error).
function listImages(dir) {
    const out = [];
    try {
        const en = Gio.File.new_for_path(dir).enumerate_children(
            'standard::name,standard::type',
            Gio.FileQueryInfoFlags.NONE,
            null
        );
        let info;
        while ((info = en.next_file(null)) !== null) {
            // Skip non-regular files (dirs/FIFOs/sockets): a FIFO named *.jpg would block
            // the main loop forever in a synchronous decode. Symlinks resolve to REGULAR.
            if (info.get_file_type() !== Gio.FileType.REGULAR) continue;
            const name = info.get_name();
            if (IMAGE_EXTS.some((e) => name.toLowerCase().endsWith(e))) {
                out.push(GLib.build_filenamev([dir, name]));
            }
        }
        en.close(null);
    } catch (e) {
        // missing / unreadable dir → no images
    }
    out.sort();
    return out;
}

// The first image (scanning forward from `start`) that actually decodes, as { widget, idx },
// or null if none in the folder decode. Skips corrupt files instead of blanking the output.
function firstDecodable(images, start, mode, target) {
    for (let n = 0; n < images.length; n++) {
        const i = (start + n) % images.length;
        const widget = makeImageWidget(images[i], mode, target);
        if (widget) return { widget, idx: i };
    }
    return null;
}

// A crossfading slideshow over `images`. Starts at a random (decodable) image, advances every
// `interval`s. Keeps at most two Stack children (the visible one + the incoming one); each
// tick removes the already-faded pages, adds the next, and crossfades to it. Returns null if
// no image in the folder decodes.
function makeSlideshow(images, mode, interval, fade, target) {
    const start = firstDecodable(images, Math.floor(Math.random() * images.length), mode, target);
    if (!start) return null;
    const stack = new Gtk.Stack({ hexpand: true, vexpand: true });
    if (fade) {
        stack.set_transition_type(Gtk.StackTransitionType.CROSSFADE);
        stack.set_transition_duration(1200);
    }
    let idx = start.idx;
    stack.add_child(start.widget);
    stack.set_visible_child(start.widget);

    // Keep the tick id ON the widget so a content swap (per-workspace wallpaper change)
    // can stop it — otherwise a removed slideshow's timer keeps ticking on a detached
    // stack forever (a leak that also pins the textures).
    stack._slideTimer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, interval, () => {
        idx = (idx + 1) % images.length;
        const next = makeImageWidget(images[idx], mode, target);
        if (!next) return GLib.SOURCE_CONTINUE; // skip an undecodable image, try the next tick
        const visible = stack.get_visible_child();
        // Drop every non-visible (already fully faded-out) child before adding the next;
        // removing it drops the stack's ref so the widget + its texture/pixbuf are GC'd. (Not
        // run_dispose — that force-disposes the GObject under the live GJS wrapper → criticals.)
        let child = stack.get_first_child();
        while (child) {
            const sibling = child.get_next_sibling();
            if (child !== visible) stack.remove(child);
            child = sibling;
        }
        stack.add_child(next);
        stack.set_visible_child(next); // crossfades from `visible` to `next`
        return GLib.SOURCE_CONTINUE;
    });
    return stack;
}

// A stable key for the content a workspace resolves to on a monitor. Two workspaces that
// share the same (global) wallpaper get the same key, so switching between them skips a
// rebuild and doesn't restart a running slideshow. Per-workspace overrides key by path.
function contentKey(wp, theme, connector, ws) {
    const wsPath = imageForWorkspace(wp, connector, theme, ws);
    if (wsPath) return `ws:${wsPath}`;
    if (resolveSource(wp) === 'folder') {
        return `folder:${resolveFolder(wp, theme)}:${resolveRotation(wp)}`;
    }
    return `img:${imageFor(wp, connector, theme) || ''}`;
}

// The content widget for an output on workspace `ws`: a PER-WORKSPACE image override if
// set, else the global folder slideshow/random/static or single image. Returns null when
// nothing is available (caller shows the solid color).
function makeContent(wp, theme, mode, connector, ws, target) {
    // A per-workspace image override wins over the global source — it's always a single
    // static image for that workspace. A missing file falls through to the global source
    // rather than blanking the output.
    const wsPath = imageForWorkspace(wp, connector, theme, ws);
    if (wsPath) {
        if (GLib.file_test(wsPath, GLib.FileTest.EXISTS)) {
            return makeImageWidget(wsPath, mode, target);
        }
        log(`the-wallpaper: workspace ${ws} image not found for '${connector}': ${wsPath}`);
    }
    if (resolveSource(wp) === 'folder') {
        let images = listImages(resolveFolder(wp, theme));
        if (images.length === 0 && theme === 'dark') {
            images = listImages(resolveFolder(wp, 'light')); // dark folder empty → use light
        }
        if (images.length === 0) {
            log(`the-wallpaper: folder source has no images for '${connector}' (${theme})`);
            return null;
        }
        const rotation = resolveRotation(wp);
        if (rotation === 'slideshow' && images.length > 1) {
            return makeSlideshow(images, mode, resolveInterval(wp), resolveFade(wp), target);
        }
        // random → a random start; static / single image → the first. Both scan forward for
        // the first that decodes, so one corrupt file doesn't blank the output.
        const start = rotation === 'random' ? Math.floor(Math.random() * images.length) : 0;
        const pick = firstDecodable(images, start, mode, target);
        return pick ? pick.widget : null;
    }
    const path = imageFor(wp, connector, theme);
    if (path && !GLib.file_test(path, GLib.FileTest.EXISTS)) {
        log(`the-wallpaper: image not found for '${connector}': ${path}`);
        return null;
    }
    return path ? makeImageWidget(path, mode, target) : null;
}

// A subtle solid background when no image is set, so the desktop isn't bare.
function installFallbackCss() {
    const css = new Gtk.CssProvider();
    css.load_from_data(
        '.wp-dark { background-color: #1b1d22; } .wp-light { background-color: #d7dade; }' +
        // The edit-mode HUD: a floating dark card matching the shell's menus.
        '.theshell-edit-hud { background: rgba(28, 28, 32, 0.96); color: #eceaf0;' +
        ' border-radius: 16px; border: 1px solid rgba(255, 255, 255, 0.08); }' +
        '.theshell-edit-hud .heading { font-weight: 700; }' +
        '.theshell-edit-hud button { border-radius: 10px; }',
        -1
    );
    const display = Gdk.Display.get_default();
    if (display) {
        Gtk.StyleContext.add_provider_for_display(
            display,
            css,
            Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION
        );
    }
    _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib });
}

const app = new Gtk.Application({ application_id: 'org.theshell.Wallpaper' });
// Each entry: { win, applyWorkspace } — applyWorkspace(ws) swaps that monitor's image.
const _windows = [];
let _configMonitor = null;

// Workspaces1: the active workspace drives per-workspace wallpapers. Read the initial
// value + follow ActiveChanged (same interface the bar/grid use).
const WorkspacesProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.theshell.Workspaces1">
  <property name="ActiveWorkspace" type="u" access="read"/>
  <signal name="ActiveChanged"><arg type="u"/></signal>
</interface></node>`);
let _ws = null;
let activeWs = 0;

app.connect('activate', () => {
    if (!LayerShell.is_supported()) {
        printerr('the-wallpaper: FATAL. The compositor does not support wlr-layer-shell.');
        system.exit(1);
    }
    installFallbackCss();
    // Arm hot-reload + hold the app alive BEFORE building: if a bad config makes a surface
    // fail to build, the watcher must still be live so the user can fix it and recover.
    app.hold();
    // Only reload when the WALLPAPER section actually changes. The bar shares this config
    // file, so a bar edit fires the watcher too — but reloading the wallpaper for that would
    // black-flash the desktop for no reason, so diff the wallpaper section and ignore the rest.
    const _mons = Gdk.Display.get_default()?.get_monitors?.();
    if (_mons) {
        _mons.connect('items-changed', () => scheduleRebuild('monitor set changed'));
    }
    // Follow the system light/dark preference. `theme: "auto"` resolves the colour
    // scheme ONCE, when a surface is built, and nothing was listening for it to change
    // — so with a light and a dark image configured, switching the system between them
    // did nothing until some unrelated event happened to force a rebuild. (The theme
    // monitor above watches the CSS theme FILE, which is a different thing.)
    try {
        const src = Gio.SettingsSchemaSource.get_default();
        if (src && src.lookup('org.gnome.desktop.interface', true)) {
            _colorScheme = Gio.Settings.new('org.gnome.desktop.interface');
            _colorScheme.connect('changed::color-scheme', () => {
                // Only when the choice is actually ours to make. An explicit
                // theme: "light" / "dark" is the user overriding the system, and
                // following the system anyway would ignore what they asked for.
                if (resolveTheme(loadWallpaper()) !== _lastTheme) {
                    scheduleRebuild('system colour scheme changed');
                }
            });
        }
    } catch (e) {
        // No schema (a non-GNOME box): there is no preference to follow.
    }

    let wpSig = JSON.stringify(loadWallpaper());
    watchConfig(() => {
        const sig = JSON.stringify(loadWallpaper());
        if (sig === wpSig) return;
        wpSig = sig;
        scheduleRebuild('wallpaper config changed');
    });
    // Follow the active workspace so per-workspace wallpapers switch live. Seed from the
    // property (may be unset until the first signal — 0 is a fine default); on a change,
    // swap every monitor's image to the new workspace.
    try {
        _ws = WorkspacesProxy(Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Workspaces');
        activeWs = _ws.ActiveWorkspace ?? 0;
        _ws.connectSignal('ActiveChanged', (_p, _s, [id]) => {
            activeWs = id;
            for (const w of _windows) w.applyWorkspace(id);
        });
    } catch (e) {
        logError(e, 'the-wallpaper: could not connect to Workspaces1 (per-workspace wallpaper off)');
    }
    try {
        buildAll();
    } catch (e) {
        logError(e, 'the-wallpaper: failed to build surfaces (will recover on next config change)');
    }
});

// Tear down every surface and build fresh from the current config + monitor set.
// This REPLACES the old restart-to-apply exit: under systemd the unit is
// Restart=on-failure, so a clean "restart me" exit just left the desktop with
// no wallpaper forever (first native triple-head session found it) — and even
// Restart=always would trip the start-limit when the user click-browses
// wallpapers. Reloading in place has no such cliff, and no black flash.
function rebuildAll() {
    // The texture cache DELIBERATELY SURVIVES a rebuild.
    //
    // Clearing it here meant every rebuild re-decoded the source for every monitor, and
    // decoding is the expensive part twice over: a 5120x3200 JPEG costs real time, and
    // GdkPixbuf's scaled JPEG path leaks about 4 MB per call — measured in isolation,
    // with every reference dropped and a forced collection between rounds. Three
    // monitors, and a rebuild is triggered by any config edit or monitor event.
    //
    // Keeping it is safe because the key already names everything that decides the
    // pixels: the path, the file's mtime, the scaling mode and the screen's shape. A
    // wallpaper that actually changed produces a different key and decodes; one that
    // did not is reused. The LRU bound still caps what is held.
    closeDesktopPopovers(); // an open popover must not ride through the unparent
    for (const w of _windows.splice(0)) {
        try {
            w.teardown();
        } catch (e) {
            logError(e, 'the-wallpaper: teardown failed (continuing rebuild)');
        }
    }
    buildAll();
}

// Coalesce bursts (a mode switch fires several monitor notifications at once;
// config saves can double-fire) into one rebuild.
let _rebuildPending = 0;
function scheduleRebuild(reason) {
    if (_rebuildPending) return;
    _rebuildPending = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 250, () => {
        _rebuildPending = 0;
        log(`the-wallpaper: rebuilding (${reason})`);
        rebuildAll();
        return GLib.SOURCE_REMOVE;
    });
}

function buildAll() {
    const wp = loadWallpaper();
    const theme = resolveTheme(wp);
    const mode = normalizeMode(wp.mode);
    const display = Gdk.Display.get_default();
    const monitors = display ? display.get_monitors() : null;
    const count = monitors ? monitors.get_n_items() : 0;
    if (count === 0) {
        safeBuildOne(wp, theme, mode, null, 'default', activeWs, true);
        return;
    }
    // Desktop icons live on the PRIMARY monitor only: every window shows the
    // same folder, and duplicating the grid per output doubles every launch
    // target for no benefit (per-output placement is future work). Primary =
    // the Core's configured Outputs1 flag — GDK's enumeration order does NOT
    // track it — falling back to the first monitor when unset/unreachable.
    // (A primary change alone doesn't touch the wallpaper config, so it lands
    // on the next wallpaper restart — acceptable for a rare operation.)
    const primary = primaryConnector();
    let primaryIdx = 0;
    if (primary) {
        for (let i = 0; i < count; i++) {
            if (monitors.get_item(i).get_connector() === primary) {
                primaryIdx = i;
                break;
            }
        }
    }
    // BIGGEST FIRST, so screens of the same shape share a texture instead of each
    // decoding their own. The cache reuses a texture that is at least as large as the
    // screen asking, so whichever of a pair is decoded first decides: reach the 2560
    // one first and the 1920 one reuses it; the other way round and both are held.
    // Only the decode order changes — every monitor still gets its own surface.
    const order = Array.from({ length: count }, (_, i) => i).sort((a, b) => {
        const area = (i) => {
            const g = monitors.get_item(i).get_geometry?.();
            const sc = monitors.get_item(i).get_scale_factor?.() || 1;
            return g ? g.width * sc * (g.height * sc) : 0;
        };
        return area(b) - area(a);
    });
    for (const i of order) {
        const monitor = monitors.get_item(i);
        const connector = monitor.get_connector() || `monitor-${i}`;
        safeBuildOne(wp, theme, mode, monitor, connector, activeWs, i === primaryIdx);
    }
    _lastTheme = theme;
    log(`the-wallpaper: ${count} monitor(s), theme=${theme}, mode=${mode}, workspace=${activeWs}`);
}

// The Core's configured primary output connector (Outputs1.GetState →
// outputs[].primary), or null (no primary set / old core / nested test bus) —
// the caller falls back to the first monitor. One synchronous read per build.
function primaryConnector() {
    try {
        const r = Gio.DBus.session.call_sync(
            'org.theshell.Core', '/org/theshell/Outputs',
            'org.theshell.Outputs1', 'GetState', null, null,
            Gio.DBusCallFlags.NONE, 1000, null);
        const st = JSON.parse(r.deep_unpack()[0]);
        const outs = Array.isArray(st.outputs) ? st.outputs : [];
        const p = outs.find((o) => o && o.primary === true);
        return p && typeof p.name === 'string' ? p.name : null;
    } catch (e) {
        return null;
    }
}

// Build one output, isolating failures so a single bad monitor/config can't abort the rest.
function safeBuildOne(wp, theme, mode, monitor, connector, ws, primary) {
    try {
        buildOne(wp, theme, mode, monitor, connector, ws, primary);
    } catch (e) {
        logError(e, `the-wallpaper: failed to build surface for '${connector}'`);
    }
}

// A one-child bin that can render its child scaled about the center — the
// login entry animation (a tasteful zoom-settle) without any compositor
// support: we scale the child in our own snapshot. Scale 1.0 = passthrough.
const ZoomBin = GObject.registerClass(
    class ZoomBin extends Gtk.Widget {
        _init(child) {
            super._init({ hexpand: true, vexpand: true, overflow: Gtk.Overflow.HIDDEN });
            this.set_layout_manager(new Gtk.BinLayout());
            this._scale = 1.0;
            if (child) child.set_parent(this);
        }

        setScale(s) {
            if (this._scale === s) return;
            this._scale = s;
            this.queue_draw();
        }

        vfunc_snapshot(snapshot) {
            const s = this._scale;
            if (s === 1.0) {
                super.vfunc_snapshot(snapshot);
                return;
            }
            const w = this.get_width();
            const h = this.get_height();
            snapshot.save();
            snapshot.translate(new Graphene.Point({ x: (w * (1 - s)) / 2, y: (h * (1 - s)) / 2 }));
            snapshot.scale(s, s);
            super.vfunc_snapshot(snapshot);
            snapshot.restore();
        }

        vfunc_dispose() {
            let child = this.get_first_child();
            while (child) {
                const next = child.get_next_sibling();
                child.unparent();
                child = next;
            }
            super.vfunc_dispose();
        }
    });

// GNOME-style reduced animations (Core1.ReducedAnimations — true on virtual/
// software GPUs where every animation frame is a full software composite).
// One synchronous read at startup: the supervisor starts us after the Core's
// bus is up, and a missing/old Core just keeps animations on.
const REDUCED_ANIMS = (() => {
    try {
        const r = Gio.DBus.session.call_sync(
            'org.theshell.Core', '/org/theshell/Core',
            'org.freedesktop.DBus.Properties', 'Get',
            new GLib.Variant('(ss)', ['org.theshell.Core1', 'ReducedAnimations']),
            null, Gio.DBusCallFlags.NONE, 1000, null);
        return r.deep_unpack()[0].deep_unpack() === true;
    } catch (e) {
        return false;
    }
})();

// The login entry: the wallpaper appears with a gentle zoom-settle (1.05 → 1)
// and fade (0 → 1) over ~750ms, eased. Driven by the frame clock (a tick
// callback), so it's smooth and stops costing anything once settled.
const ENTRY_MS = 750;
const ENTRY_ZOOM = 1.05;
function animateEntry(zoomBin) {
    if (REDUCED_ANIMS) {
        zoomBin.set_opacity(1);
        zoomBin.setScale(1);
        return;
    }
    zoomBin.set_opacity(0);
    zoomBin.setScale(ENTRY_ZOOM);
    let start = null;
    zoomBin.add_tick_callback((_w, clock) => {
        const now = clock.get_frame_time() / 1000; // ms
        if (start === null) start = now;
        const t = Math.min(1, (now - start) / ENTRY_MS);
        const ease = 1 - (1 - t) ** 3; // ease-out cubic
        zoomBin.set_opacity(ease);
        zoomBin.setScale(ENTRY_ZOOM - (ENTRY_ZOOM - 1) * ease);
        return t < 1 ? GLib.SOURCE_CONTINUE : GLib.SOURCE_REMOVE;
    });
}

function buildOne(wp, theme, mode, monitor, connector, ws, primary) {
    const win = new Gtk.ApplicationWindow({ application: app });
    LayerShell.init_for_window(win);
    LayerShell.set_namespace(win, `theshell-wallpaper:${connector}`);
    LayerShell.set_layer(win, LayerShell.Layer.BACKGROUND);
    for (const edge of ['TOP', 'BOTTOM', 'LEFT', 'RIGHT']) {
        LayerShell.set_anchor(win, LayerShell.Edge[edge], true);
    }
    LayerShell.set_exclusive_zone(win, -1); // fill the whole output, reserve nothing
    if (monitor) LayerShell.set_monitor(win, monitor);

    // The size this screen actually draws, in device pixels: the wallpaper is decoded to
    // THIS, not to whatever the file happens to be. Without a monitor (a compositor that
    // did not report one) `target` stays null and the decode falls back to full size.
    let target = null;
    if (monitor) {
        const geo = monitor.get_geometry?.();
        const scale = monitor.get_scale_factor?.() || 1;
        if (geo && geo.width > 0 && geo.height > 0) {
            target = { w: geo.width * scale, h: geo.height * scale };
        }
    }

    // A colored box always backs the surface, so letterbox margins (center/contain) and an
    // undecodable image fall back to the theme color instead of the compositor's black clear.
    // The wallpaper image rides ABOVE it as an overlay child, so a per-workspace swap can
    // add the new image on top before removing the old one (no color flash between).
    const base = new Gtk.Box();
    base.add_css_class(theme === 'dark' ? 'wp-dark' : 'wp-light');
    const overlay = new Gtk.Overlay();
    overlay.set_child(base);
    win.set_child(overlay);

    let curContent = null;
    let curKey = null;
    let firstBuild = true;
    let iconsWidget = null; // set below; must stay ABOVE every content swap
    // Swap this monitor's wallpaper to workspace `wsIdx`, unless it resolves to the same
    // wallpaper (then keep the current widget so a running slideshow isn't restarted).
    const applyWorkspace = (wsIdx) => {
        const key = contentKey(wp, theme, connector, wsIdx);
        if (key === curKey) return;
        curKey = key;
        let next = makeContent(wp, theme, mode, connector, wsIdx, target);
        // Login entry: the FIRST wallpaper zoom-settles + fades in. Workspace
        // swaps keep the plain overlay crossfade (a zoom per switch would tire).
        if (next && firstBuild) {
            const bin = new ZoomBin(next);
            if (next._slideTimer) bin._slideTimer = next._slideTimer; // teardown path reads it here
            animateEntry(bin);
            next = bin;
        }
        firstBuild = false;
        if (next) overlay.add_overlay(next); // on top, BEFORE removing the old → no flash
        if (curContent) {
            if (curContent._slideTimer) GLib.source_remove(curContent._slideTimer);
            overlay.remove_overlay(curContent);
        }
        curContent = next; // null → the base color shows through
        // The image just landed on top of everything — Overlay has no raise
        // API, so re-adding the icons layer is how it stays above the content.
        // An open icon popover must not ride through the unparent (criticals);
        // a workspace switch closing a context menu is expected UX anyway.
        if (iconsWidget) {
            closeDesktopPopovers();
            overlay.remove_overlay(iconsWidget);
            overlay.add_overlay(iconsWidget);
        }
    };
    applyWorkspace(ws);

    // Desktop icons (+ optional Stacks), primary output only. Attached AFTER
    // the first content so the grid starts above the image; applyWorkspace
    // re-raises it on every later swap.
    const desktop = resolveDesktop(wp);
    if (primary && desktop.icons) {
        try {
            iconsWidget = attachDesktopIcons(overlay, { stacks: desktop.stacks });
        } catch (e) {
            logError(e, 'the-wallpaper: desktop icons failed to build (wallpaper continues)');
        }
    }

    // Right-click the desktop → a context menu (Edit Wallpaper… launches the settings GUI).
    // Pass the settings path only if it exists, so a missing settings.js greys the item out
    // instead of offering a click that silently fails.
    const settings = GLib.file_test(SETTINGS_PATH, GLib.FileTest.EXISTS) ? SETTINGS_PATH : null;
    attachDesktopMenu(overlay, settings, appendBar, () => enterEditMode(win.get_application?.() ?? null));
    win.present();
    // A wallpaper restart mid-edit (flag on tmpfs) must bring the HUD back, or
    // the session is stranded in edit mode with no way out.
    resumeEditModeIfActive(win.get_application?.() ?? null);
    // In-place reload path: stop this surface's timers BEFORE destroying it,
    // or a removed slideshow keeps ticking on a dead stack.
    const teardown = () => {
        if (curContent && curContent._slideTimer) GLib.source_remove(curContent._slideTimer);
        curContent = null;
        win.destroy();
    };
    _windows.push({ win, applyWorkspace, teardown });
}

// Append a new (empty, opt-in) bar on `edge` to the USER config — the-bar's watcher
// builds it live and the user populates it via its editor ("+ Add extension" / the "+"
// gaps). Writes the same target as the bar's editor: $THESHELL_CONFIG or the XDG user
// config, seeded from the resolved config on first write. Never throws.
function appendBar(edge) {
    const target =
        GLib.getenv('THESHELL_CONFIG') ||
        GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);
    try {
        if (!GLib.file_test(target, GLib.FileTest.EXISTS)) {
            GLib.mkdir_with_parents(GLib.path_get_dirname(target), 0o755);
            const src = resolveConfigPath();
            let json = '{\n  "version": 1,\n  "bars": []\n}\n';
            if (src && src !== target) {
                const [ok, bytes] = GLib.file_get_contents(src);
                if (ok) json = new TextDecoder().decode(bytes);
            }
            GLib.file_set_contents(target, json);
        }
        const before = fileMtime(target);
        const [ok, bytes] = GLib.file_get_contents(target);
        if (!ok) throw new Error(`cannot read ${target}`);
        const raw = JSON.parse(new TextDecoder().decode(bytes));
        if (typeof raw !== 'object' || raw === null) throw new Error('config is not an object');
        if (raw.bars === undefined) raw.bars = [];
        // A PRESENT-but-malformed bars[] means a corrupt config: bail loudly rather
        // than silently replacing the user's bars with just the new one.
        if (!Array.isArray(raw.bars)) throw new Error('config.bars is not an array');
        let id = `bar-${edge}`;
        for (let n = 2; raw.bars.some((b) => b && b.id === id); n += 1) id = `bar-${edge}-${n}`;
        raw.bars.push({
            id,
            name: `Bar (${edge})`,
            enabled: true,
            mode: 'dock',
            edge,
            autoMount: false, // starts EMPTY — populate via the bar's editor
            items: [],
        });
        // Another writer got in between the read and this write (the settings
        // app, the bar's editor): nothing is written, or their change is gone.
        if (fileMtime(target) !== before) throw new Error('config.json changed under us; not overwriting');
        GLib.file_set_contents(target, `${JSON.stringify(raw, null, 2)}\n`);
        log(`the-wallpaper: added '${id}' (${edge}) to ${target}`);
    } catch (e) {
        logError(e, 'the-wallpaper: could not add a new bar');
    }
}

// Watch the config file (debounced; handles atomic temp+rename saves). Module-level ref so
// the monitor isn't GC'd.
function watchConfig(onChange) {
    // The file in use (resolveConfigPath), the writable user file AND the
    // system-wide file (while its directory exists): a session that starts on
    // the system-wide or in-tree file must still see the user config the
    // moment Settings or the bar's editor creates it, and one whose user
    // config is deleted falls back to the system file and must see its edits.
    // Whole paths are matched, since the files sit in different directories.
    const writable = GLib.getenv('THESHELL_CONFIG') ||
        GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);
    const active = resolveConfigPath();
    const system = '/etc/xdg/theshell/config.json';
    const systemDir = GLib.file_test(GLib.path_get_dirname(system), GLib.FileTest.IS_DIR) ? system : null;
    const wanted = [...new Set([writable, active, systemDir].filter(Boolean)
        .map((p) => Gio.File.new_for_path(p).get_path()))];
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(writable), 0o755);
        const dirs = [...new Set(wanted.map((p) => GLib.path_get_dirname(p)))];
        _configMonitor = dirs.map((d) =>
            Gio.File.new_for_path(d).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null));
        let debounce = 0;
        const onEvent = (_m, f, other, event) => {
            if (![f, other].some((g) => g && wanted.includes(g.get_path()))) return;
            const E = Gio.FileMonitorEvent;
            if (![E.CHANGES_DONE_HINT, E.CREATED, E.RENAMED, E.MOVED_IN, E.DELETED].includes(event)) {
                return;
            }
            if (debounce) GLib.Source.remove(debounce);
            debounce = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 200, () => {
                debounce = 0;
                onChange();
                return GLib.SOURCE_REMOVE;
            });
        };
        for (const m of _configMonitor) m.connect('changed', onEvent);
    } catch (e) {
        logError(e, 'the-wallpaper: could not watch the config file');
    }
}

app.run([system.programInvocationName, ...system.programArgs]);
