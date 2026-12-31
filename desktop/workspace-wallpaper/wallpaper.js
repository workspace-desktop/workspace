#!/usr/bin/env -S gjs -m
//
// workspace-wallpaper — the desktop background(s). One wlr-layer-shell BACKGROUND surface per
// monitor (workspace-core renders the background layer behind all windows), showing an image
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
import { fadeWallpaper } from '../workspace-theme/style-switch.js';
import { installUserTheme, readReducedAnimations } from '../workspace-theme/theme.js';
import { swapTogether, windowSwap } from './swap.js';
import { resolveConfigPath, userConfigPath, watchConfig, watchPaths, writeSettings } from '../workspace-theme/config-path.js';
import { PLAIN_CSS, THEME_CSS, defaultFolder, listImages, themePaintsDesktop, unpickedPictures, wallpaperPacks } from '../workspace-theme/wallpapers.js';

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
import { devicePixels, staleTextureKeys, upright } from './texture-cache.js';

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const SETTINGS_PATH = GLib.build_filenamev([SELF_DIR, 'settings.js']);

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
        logError(e, 'workspace-wallpaper: could not read the config');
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
let _activeBuildKeys = null;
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
function rememberTexture(key, texture) {
    if (_activeBuildKeys) _activeBuildKeys.add(key);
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

// The mtime field of a texture key. 0 when the file cannot be read: the decode
// falls through and the loader reports the error.
function textureMtime(path) {
    try {
        return Gio.File.new_for_path(path)
            .query_info('time::modified', Gio.FileQueryInfoFlags.NONE, null)
            .get_attribute_uint64('time::modified');
    } catch (e) {
        return 0;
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
    const key = `${path}|${mode}|${(w / h).toFixed(4)}|${textureMtime(path)}`;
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
        const { Pixbuf } = GdkPixbuf;
        let pb = upright((w, h) => {
            // Stretched to the screen: the screen's pixels are exactly what is drawn.
            if (mode === 'fill') return Pixbuf.new_from_file_at_scale(path, w, h, false);
            // Natural size, only ever scaled DOWN. An image already smaller than the
            // screen must not be blown up to fill it.
            if (mode === 'center' && iw > 0 && ih > 0 && iw <= w && ih <= h) return Pixbuf.new_from_file(path);
            // Letterboxed: the whole image inside the screen box.
            if (mode === 'center' || mode === 'contain') return Pixbuf.new_from_file_at_scale(path, w, h, true);
            // cover: scale so the image covers the screen, constraining whichever edge
            // would otherwise fall short.
            return iw > 0 && ih > 0 && iw / ih > w / h
                ? Pixbuf.new_from_file_at_scale(path, -1, h, true)
                : Pixbuf.new_from_file_at_scale(path, w, -1, true);
        }, w, h);
        if (!['fill', 'center', 'contain'].includes(mode)) {
            // cover: centre-crop to exactly the screen. The crop is what the compositor
            // would have shown anyway.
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
        logError(e, `workspace-wallpaper: could not decode ${path} for ${w}x${h}`);
        return null;
    }
}

// The image widget for a mode: a tiled DrawingArea, or a Gtk.Picture. Returns null if the
// image can't be loaded (the caller then shows the desktop without an image).
function makeImageWidget(path, mode, target) {
    const widget = makePlainWidget(path, mode, target);
    if (widget) widget._wpColor = packs().flatMap((p) => p.pictures).find((p) => p.path === path)?.color ?? null;
    return widget;
}

function makePlainWidget(path, mode, target) {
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
    // screen. The caller shows the desktop without an image, and the rebuild that
    // follows the first monitor decodes at that monitor's size.
    if (!(w > 0 && h > 0)) return null;
    const key = `${path}|tile|${w}x${h}|${textureMtime(path)}`;
    const hit = _textures.get(key);
    if (hit) {
        rememberTexture(key, hit);
        return hit;
    }
    try {
        if (!imageSizeSane(path)) return null;
        let pb = GdkPixbuf.Pixbuf.new_from_file(path).apply_embedded_orientation();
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
        logError(e, `workspace-wallpaper: could not load ${path} for tiling`);
        return null;
    }
}

// Before any decode: the header's dimensions, as an AREA. What a decode
// allocates is width × height × 4 bytes before anything can scale it down, so
// the bound is on pixels, not on either edge: a 20000×2000 panorama for five
// screens is 40 Mpx and fine, a 16384×16384 square is 268 Mpx (a gigabyte) and
// is not a wallpaper. 100 Mpx is well above any spanning image and caps the
// transient at 400 MB, or twice that for a tiled photo that has to be turned.
const MAX_IMAGE_PIXELS = 100_000_000;
function imageSizeSane(path) {
    const info = GdkPixbuf.Pixbuf.get_file_info(path);
    if (!info || !info[0]) return true; // unknown format: let the loader decide
    const [, iw, ih] = info;
    if (iw * ih > MAX_IMAGE_PIXELS) {
        log(`workspace-wallpaper: ${path} is ${iw}x${ih}; refusing to decode more than ${MAX_IMAGE_PIXELS / 1e6} Mpx`);
        return false;
    }
    return true;
}

// ---- Folder source (slideshow / random / static from a directory of images) ------------

function expandPath(p) {
    if (typeof p !== 'string' || p === '') return null;
    if (p === '~') return GLib.get_home_dir();
    if (p.startsWith('~/')) return GLib.build_filenamev([GLib.get_home_dir(), p.slice(2)]);
    return p;
}

// The folder for a theme: an explicit `folder.<theme>`, else ~/Pictures/wallpaper[-dark].
function resolveFolder(wp, theme) {
    const f = wp.folder && typeof wp.folder === 'object' ? wp.folder : {};
    return expandPath(f[theme]) ?? defaultFolder(theme);
}

function resolveSource(wp) {
    // Explicit choice wins. UNSET keeps a CONFIGURED image (the schema stores
    // them in `default` / `outputs`, per theme — the settings UI writes those
    // without setting `source`), but with no image configured anywhere it
    // defaults to the folder source: "image" mode could only ever render the
    // fallback fill, while a fresh session with pictures in ~/Pictures/wallpaper
    // should just show them (without any, `packPicture` below).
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
    if (fade && !STILL_WALLPAPER) {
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

// The installed packages of wallpapers, and whether the theme paints the desktop. Read
// again for every build and change of style.
let _packs = null;
let _painted = null;
const packs = () => (_packs ??= wallpaperPacks());
const painted = () => (_painted ??= themePaintsDesktop());
const forgetPacks = () => { _packs = _painted = null; };

// The picture a package brings for this mode, while nobody picked one.
const packPicture = (wp, theme) => unpickedPictures(wp, packs(), painted())?.[theme] ?? null;

// A stable key for the content a workspace resolves to on a monitor. Two workspaces that
// share the same (global) wallpaper get the same key, so switching between them skips a
// rebuild and doesn't restart a running slideshow. Per-workspace overrides key by path.
// The rest of the settings that decide what shows are in it too, so a change of any
// other setting leaves the picture alone.
function contentKey(wp, theme, connector, ws, target) {
    const how = `${normalizeMode(wp.mode)} ${target ? `${target.w}x${target.h}` : ''}`;
    const wsPath = imageForWorkspace(wp, connector, theme, ws);
    if (wsPath) return `${how} ws:${wsPath}`;
    if (resolveSource(wp) === 'folder') {
        const rotation = resolveRotation(wp);
        const pace = rotation === 'slideshow' ? `${resolveInterval(wp)}:${resolveFade(wp)}` : '';
        return `${how} folder:${resolveFolder(wp, theme)}:${rotation}:${pace}`;
    }
    return `${how} img:${imageFor(wp, connector, theme) || ''}`;
}

// The image makeContent last showed for a folder scanned from its first file:
// the folder's file list and the first of them that decoded.
let _staticFolderPick = null;

// The folder image a workspace without an override will show, when that is
// known before the switch: the first file for the static rotation or a folder
// of one, or the first that decoded when makeContent skipped a broken file.
// Random and slideshow pick a new start on every build, so no texture is worth
// keeping for them.
function globalFolderPick(wp, theme) {
    if (resolveSource(wp) !== 'folder') return null;
    let images = listImages(resolveFolder(wp, theme));
    if (images.length === 0 && theme === 'dark') images = listImages(resolveFolder(wp, 'light'));
    if (images.length === 1 || (images.length > 1 && resolveRotation(wp) === 'static')) {
        const memo = _staticFolderPick;
        return memo && memo.list === images.join('\0') ? memo.path : images[0];
    }
    return images.length === 0 ? packPicture(wp, theme) : null;
}

// The content widget for an output on workspace `ws`: a PER-WORKSPACE image override if
// set, else the global folder slideshow/random/static or single image. Returns null when
// nothing is available (the caller then shows the desktop without an image).
function makeContent(wp, theme, mode, connector, ws, target) {
    // A per-workspace image override wins over the global source — it's always a single
    // static image for that workspace. A missing file falls through to the global source
    // rather than blanking the output.
    const wsPath = imageForWorkspace(wp, connector, theme, ws);
    if (wsPath) {
        if (GLib.file_test(wsPath, GLib.FileTest.EXISTS)) {
            return makeImageWidget(wsPath, mode, target);
        }
        log(`workspace-wallpaper: workspace ${ws} image not found for '${connector}': ${wsPath}`);
    }
    if (resolveSource(wp) === 'folder') {
        let images = listImages(resolveFolder(wp, theme));
        if (images.length === 0 && theme === 'dark') {
            images = listImages(resolveFolder(wp, 'light')); // dark folder empty → use light
        }
        if (images.length === 0) {
            const path = packPicture(wp, theme);
            const widget = path ? makeImageWidget(path, mode, target) : null;
            if (!widget) log(`workspace-wallpaper: folder source has no images for '${connector}' (${theme})`);
            return widget;
        }
        const rotation = resolveRotation(wp);
        if (rotation === 'slideshow' && images.length > 1) {
            return makeSlideshow(images, mode, resolveInterval(wp), resolveFade(wp), target);
        }
        // random → a random start; static / single image → the first. Both scan forward for
        // the first that decodes, so one corrupt file doesn't blank the output.
        const start = rotation === 'random' ? Math.floor(Math.random() * images.length) : 0;
        const pick = firstDecodable(images, start, mode, target);
        if (pick && start === 0) _staticFolderPick = { list: images.join('\0'), path: images[pick.idx] };
        return pick ? pick.widget : null;
    }
    const path = imageFor(wp, connector, theme);
    if (path && !GLib.file_test(path, GLib.FileTest.EXISTS)) {
        log(`workspace-wallpaper: image not found for '${connector}': ${path}`);
        return null;
    }
    return path ? makeImageWidget(path, mode, target) : null;
}

// The class that paints the color a package names for its picture, beside a picture that
// leaves margins.
const _colorClasses = new Set();
function colorClass(hex) {
    const name = `wp-color-${hex.slice(1)}`;
    if (!_colorClasses.has(name)) {
        _colorClasses.add(name);
        const css = new Gtk.CssProvider();
        css.load_from_data(`.wp-dark.${name}, .wp-light.${name} { background-color: ${hex}; }`, -1);
        const display = Gdk.Display.get_default();
        if (display) Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    return name;
}

// What shows without an image: the accent color, darker towards the bottom. Beside an
// image that leaves margins, a quiet solid color.
function installFallbackCss() {
    const css = new Gtk.CssProvider();
    css.load_from_data(
        '.wp-dark { background-color: #1b1d22; } .wp-light { background-color: #d7dade; }' +
        PLAIN_CSS +
        // The edit-mode HUD: a floating dark card matching the shell's menus. The
        // panel colours follow shell.transparency, and workspace-core blurs behind the
        // HUD's namespace like the other shell surfaces (blur.rs).
        '.workspace-edit-hud { background: @workspace_panel_bg; color: @workspace_panel_fg;' +
        ' border-radius: 16px; border: 1px solid rgba(255, 255, 255, 0.08); }' +
        '.workspace-edit-hud .heading { font-weight: 700; }' +
        '.workspace-edit-hud button { border-radius: 10px; }',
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
    // Translucent: the desktop Stack popover uses the shell's panel colours,
    // which follow shell.transparency and Core1.BlurActive.
    _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib }, { translucent: true });
}

const app = new Gtk.Application({ application_id: 'org.workspacedesktop.Wallpaper' });
// Each entry: { win, applyWorkspace } — applyWorkspace(ws) swaps that monitor's image.
const _windows = [];
let _configMonitor = null;
let _themeWatch = null;

// Workspaces1: the active workspace drives per-workspace wallpapers. Read the initial
// value + follow ActiveChanged (same interface the bar/grid use).
const WorkspacesProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.workspacedesktop.Workspaces1">
  <property name="ActiveWorkspace" type="u" access="read"/>
  <signal name="ActiveChanged"><arg type="u"/></signal>
</interface></node>`);
let _ws = null;
let activeWs = 0;

app.connect('activate', () => {
    if (!LayerShell.is_supported()) {
        printerr('workspace-wallpaper: FATAL. The compositor does not support wlr-layer-shell.');
        system.exit(1);
    }
    installFallbackCss();
    // Arm hot-reload + hold the app alive BEFORE building: if a bad config makes a surface
    // fail to build, the watcher must still be live so the user can fix it and recover.
    app.hold();
    // The bar shares this config file, so a bar edit fires the watcher too. Only a change
    // of the wallpaper section counts.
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
                const wp = loadWallpaper();
                const theme = resolveTheme(wp);
                if (theme !== _lastTheme) restyle(wp, theme);
            });
        }
    } catch (e) {
        // No schema (a non-GNOME box): there is no preference to follow.
    }

    let last = loadWallpaper();
    _configMonitor = watchConfig(() => {
        const wp = loadWallpaper();
        if (JSON.stringify(wp) === JSON.stringify(last)) return;
        const pictures = (w) => JSON.stringify({ ...w, desktop: null });
        const redraw = pictures(wp) !== pictures(last);
        last = wp;
        applyConfig(wp, redraw);
    });
    // A theme that paints the desktop takes the place of a package's picture.
    _themeWatch = watchPaths(() => [THEME_CSS], () => {
        const shows = (paints) => unpickedPictures(loadWallpaper(), packs(), paints) !== null;
        if (shows(painted()) !== shows(themePaintsDesktop())) scheduleRebuild('theme changed');
    }, { delayMs: 150 });
    // Follow the active workspace so per-workspace wallpapers switch live. Seed from the
    // property (may be unset until the first signal — 0 is a fine default); on a change,
    // swap every monitor's image to the new workspace.
    try {
        _ws = WorkspacesProxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces');
        activeWs = _ws.ActiveWorkspace ?? 0;
        _ws.connectSignal('ActiveChanged', (_p, _s, [id]) => {
            activeWs = id;
            for (const w of _windows) w.applyWorkspace(id);
        });
    } catch (e) {
        logError(e, 'workspace-wallpaper: could not connect to Workspaces1 (per-workspace wallpaper off)');
    }
    try {
        buildAll();
    } catch (e) {
        logError(e, 'workspace-wallpaper: failed to build surfaces (will recover on next config change)');
    }
});

// Tear down every surface and build fresh from the current config + monitor set.
// This REPLACES the old restart-to-apply exit: under systemd the unit is
// Restart=on-failure, so a clean "restart me" exit just left the desktop with
// no wallpaper forever (first native triple-head session found it) — and even
// Restart=always would trip the start-limit when the user click-browses
// wallpapers. Reloading in place has no such cliff, and no black flash.
function rebuildAll() {
    forgetPacks();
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
            logError(e, 'workspace-wallpaper: teardown failed (continuing rebuild)');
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
        log(`workspace-wallpaper: rebuilding (${reason})`);
        rebuildAll();
        return GLib.SOURCE_REMOVE;
    });
}

// The other of the two pictures, in place and on every screen at once. The Core
// holds the screens still while the desktop changes its style. A big picture
// takes longer to load, and then fades in on its own (swap.js).
function restyle(wp, theme, hold) {
    // A rebuild is due anyway and reads the style itself.
    if (_rebuildPending) return;
    forgetPacks();
    const used = new Set();
    _activeBuildKeys = used;
    try {
        swapTogether(_windows, w => w.restyle(wp, theme),
            () => GLib.get_monotonic_time() / 1000, () => fadeWallpaper({ Gio, GLib }), hold)
            .catch(e => logError(e, 'workspace-wallpaper: no new picture'));
    } catch (e) {
        logError(e, 'workspace-wallpaper: could not change the style in place');
        scheduleRebuild('no change in place');
        return;
    } finally {
        _activeBuildKeys = null;
    }
    dropStaleTextures(wp, theme, normalizeMode(wp.mode), _windows, used);
    _lastTheme = theme;
}

// New settings in the windows that are there. Closing them and opening new ones, as a
// rebuild does, leaves the screens black for a moment. `redraw` is false when the
// pictures stay as they are.
function applyConfig(wp, redraw) {
    const screens = screensNow();
    const windowOf = (screen) => _windows.find((w) => w.connector === screen.connector);
    if (_rebuildPending || screens.length !== _windows.length || !screens.every(windowOf)) {
        scheduleRebuild('wallpaper config changed');
        return;
    }
    for (const screen of screens) windowOf(screen).setScreen(screen, wp);
    if (redraw) restyle(wp, resolveTheme(wp), 0); // no fade runs yet, so ask for one
}

// The screens there are now, each with the size to load a picture in and whether it is
// the primary one.
function screensNow() {
    const display = Gdk.Display.get_default();
    const monitors = display ? display.get_monitors() : null;
    const count = monitors ? monitors.get_n_items() : 0;
    // Desktop icons live on the PRIMARY monitor only: every window shows the
    // same folder, and duplicating the grid per output doubles every launch
    // target for no benefit (per-output placement is future work). Primary =
    // the Core's configured Outputs1 flag — GDK's enumeration order does NOT
    // track it — falling back to the first monitor when unset/unreachable.
    // (A primary change alone doesn't touch the wallpaper config, so it lands
    // on the next change of it — acceptable for a rare operation.)
    const { primary, sizes: outputSizes } = readOutputsMeta();
    let primaryIdx = 0;
    if (primary) {
        for (let i = 0; i < count; i++) {
            if (monitors.get_item(i).get_connector() === primary) {
                primaryIdx = i;
                break;
            }
        }
    }
    return Array.from({ length: count }, (_, i) => {
        const monitor = monitors.get_item(i);
        const connector = monitor.get_connector() || `monitor-${i}`;
        return {
            monitor, connector, target: targetForMonitor(monitor, connector, outputSizes), primary: i === primaryIdx,
        };
    });
}

function buildAll() {
    const wp = loadWallpaper();
    const theme = resolveTheme(wp);
    const mode = normalizeMode(wp.mode);
    const screens = screensNow();
    if (screens.length === 0) {
        safeBuildOne(wp, theme, mode, null, 'default', activeWs, true);
        return;
    }
    // Biggest physical screen first so matching aspects share one texture.
    const area = ({ target }) => (target ? target.w * target.h : 0);
    const order = [...screens].sort((a, b) => area(b) - area(a));
    const usedTextureKeys = new Set();
    _activeBuildKeys = usedTextureKeys;
    try {
        for (const { monitor, connector, target, primary } of order) {
            safeBuildOne(wp, theme, mode, monitor, connector, activeWs, primary, target);
        }
    } finally {
        _activeBuildKeys = null;
    }
    dropStaleTextures(wp, theme, mode, screens, usedTextureKeys);
    _lastTheme = theme;
    log(`workspace-wallpaper: ${screens.length} monitor(s), theme=${theme}, mode=${mode}, workspace=${activeWs}`);
}

// Forget the decoded pictures that neither `used` nor another workspace needs.
function dropStaleTextures(wp, theme, mode, screens, used) {
    // Paths other workspaces resolve to on these monitors, mapped to the file's
    // current mtime. Every workspace without an override shows the global image,
    // so it is always in here, even while the active workspace has its own file.
    const retain = new Map();
    const keep = (p) => {
        if (typeof p === 'string' && p !== '' && !retain.has(p)) retain.set(p, textureMtime(p));
    };
    const folderPick = globalFolderPick(wp, theme);
    const wss = wp.workspaces && typeof wp.workspaces === 'object' ? wp.workspaces : {};
    for (const { connector } of screens) {
        for (const wsKey of Object.keys(wss)) keep(imageForWorkspace(wp, connector, theme, wsKey));
        if (resolveSource(wp) === 'folder') keep(folderPick);
        else keep(imageFor(wp, connector, theme));
    }
    const activeShapes = new Set(
        screens
            .filter(({ target }) => target && target.w > 0 && target.h > 0)
            .map(({ target }) => (mode === 'tile'
                ? `${target.w}x${target.h}`
                : (target.w / target.h).toFixed(4)))
    );
    // Drop textures from replaced wallpapers, older copies of a file saved in
    // place, and departed monitor shapes.
    for (const k of staleTextureKeys([..._textures.keys()], {
        used, retain, mode, shapes: activeShapes,
    })) {
        _textures.delete(k);
    }
    GLib.idle_add(GLib.PRIORITY_LOW, () => {
        system.gc();
        return GLib.SOURCE_REMOVE;
    });
}

// Read the Core's output metadata once per build, including the configured
// primary connector and each output's post-transform physical pixel size. GDK
// rounds fractional scales such as 1.25 up to an integer scale_factor of 2,
// which decodes a 2.56x oversized wallpaper texture unless we use Outputs1.
function readOutputsMeta() {
    const sizes = new Map();
    let primary = null;
    try {
        const r = Gio.DBus.session.call_sync(
            'org.workspacedesktop.Core', '/org/workspacedesktop/Outputs',
            'org.workspacedesktop.Outputs1', 'GetState', null, null,
            Gio.DBusCallFlags.NONE, 1000, null);
        const st = JSON.parse(r.deep_unpack()[0]);
        const outs = Array.isArray(st.outputs) ? st.outputs : [];
        for (const o of outs) {
            if (!o || typeof o.name !== 'string') continue;
            if (o.primary === true) primary = o.name;
            if (o.enabled === false) continue;
            const size = devicePixels(o);
            if (size) sizes.set(o.name, size);
        }
    } catch (e) {
        return { primary: null, sizes };
    }
    return { primary, sizes };
}

function targetForMonitor(monitor, connector, outputSizes) {
    const exact = connector ? outputSizes?.get(connector) : null;
    if (exact && exact.w > 0 && exact.h > 0) return exact;
    if (!monitor) return null;
    const geo = monitor.get_geometry?.();
    const scale = monitor.get_scale_factor?.() || 1;
    if (geo && geo.width > 0 && geo.height > 0) {
        return { w: geo.width * scale, h: geo.height * scale };
    }
    return null;
}

// Build one output, isolating failures so a single bad monitor/config can't abort the rest.
function safeBuildOne(wp, theme, mode, monitor, connector, ws, primary, target) {
    try {
        buildOne(wp, theme, mode, monitor, connector, ws, primary, target);
    } catch (e) {
        logError(e, `workspace-wallpaper: failed to build surface for '${connector}'`);
    }
}

const REDUCED_ANIMS = readReducedAnimations({ Gio, GLib });

// Skip the slideshow crossfade when animations are reduced or GTK draws with
// Cairo (the session starter's default for this component), which paints every
// frame of a full-screen fade on the CPU. The login fade and zoom are not ours:
// workspace-core plays them on the wallpaper surface once the session intro lifts
// (scene.rs, wallpaper entry).
const STILL_WALLPAPER = REDUCED_ANIMS || GLib.getenv('GSK_RENDERER') === 'cairo';

function buildOne(wp, theme, mode, monitor, connector, ws, primary, target = null) {
    const win = new Gtk.ApplicationWindow({ application: app });
    LayerShell.init_for_window(win);
    LayerShell.set_namespace(win, `workspace-wallpaper:${connector}`);
    LayerShell.set_layer(win, LayerShell.Layer.BACKGROUND);
    for (const edge of ['TOP', 'BOTTOM', 'LEFT', 'RIGHT']) {
        LayerShell.set_anchor(win, LayerShell.Edge[edge], true);
    }
    LayerShell.set_exclusive_zone(win, -1); // fill the whole output, reserve nothing
    if (monitor) LayerShell.set_monitor(win, monitor);

    if (!target && monitor) target = targetForMonitor(monitor, null, null);

    // A colored box always backs the surface, so letterbox margins (center/contain) and an
    // undecodable image fall back to the theme color instead of the compositor's black clear.
    // The wallpaper image rides ABOVE it as an overlay child, so a per-workspace swap can
    // add the new image on top before removing the old one (no color flash between).
    const base = new Gtk.Box();
    const overlay = new Gtk.Overlay();
    overlay.set_child(base);
    win.set_child(overlay);

    let curContent = null;
    let curKey = null;
    let closed = false;
    let iconsWidget = null; // set below; must stay ABOVE every content swap
    let iconsTeardown = null;
    const paintBase = () => {
        base.css_classes = [theme === 'dark' ? 'wp-dark' : 'wp-light', ...(!curContent ? ['wp-none']
            : curContent._wpColor ? [colorClass(curContent._wpColor)] : [])];
    };
    // Swap this monitor's wallpaper to workspace `wsIdx`, unless it resolves to the same
    // wallpaper (then keep the current widget so a running slideshow isn't restarted).
    const keyFor = (wsIdx) => contentKey(wp, theme, connector, wsIdx, target);
    const applyWorkspace = (wsIdx) => {
        const key = keyFor(wsIdx);
        if (key !== curKey) show(key, makeContent(wp, theme, mode, connector, wsIdx, target));
    };
    const show = (key, next) => {
        curKey = key;
        if (next) overlay.add_overlay(next); // on top, BEFORE removing the old → no flash
        if (curContent) {
            if (curContent._slideTimer) GLib.source_remove(curContent._slideTimer);
            overlay.remove_overlay(curContent);
        }
        curContent = next; // null → the base shows through
        paintBase();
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
    let shownIcons = null;
    const setIcons = () => {
        const { icons, stacks } = resolveDesktop(wp);
        const want = primary && icons ? `stacks: ${stacks}` : null;
        if (want === shownIcons) return;
        shownIcons = want;
        if (iconsWidget) {
            closeDesktopPopovers();
            iconsTeardown();
            overlay.remove_overlay(iconsWidget);
            iconsWidget = iconsTeardown = null;
        }
        if (!want) return;
        try {
            const attached = attachDesktopIcons(overlay, { stacks });
            iconsWidget = attached.widget;
            iconsTeardown = attached.teardown;
        } catch (e) {
            logError(e, 'workspace-wallpaper: desktop icons failed to build (wallpaper continues)');
        }
    };
    setIcons();
    const setScreen = (screen, nextWp) => {
        ({ target, primary } = screen);
        wp = nextWp;
        setIcons();
    };

    // Right-click the desktop → a context menu (Edit Wallpaper… launches the settings GUI).
    // Pass the settings path only if it exists, so a missing settings.js greys the item out
    // instead of offering a click that silently fails.
    const settings = GLib.file_test(SETTINGS_PATH, GLib.FileTest.EXISTS) ? SETTINGS_PATH : null;
    attachDesktopMenu(overlay, settings, appendBar, () => enterEditMode(win.get_application?.() ?? null, monitor));
    win.present();
    // A wallpaper restart mid-edit (flag on tmpfs) must bring the HUD back, or
    // the session is stranded in edit mode with no way out.
    resumeEditModeIfActive(win.get_application?.() ?? null);
    // In-place reload path: stop this surface's timers BEFORE destroying it,
    // or a removed slideshow keeps ticking on a dead stack.
    const teardown = () => {
        closed = true;
        iconsTeardown?.();
        iconsTeardown = null;
        iconsWidget = null;
        if (curContent && curContent._slideTimer) GLib.source_remove(curContent._slideTimer);
        curContent = null;
        win.destroy();
    };
    const restyle = (nextWp, nextTheme) => {
        wp = nextWp;
        theme = nextTheme;
        mode = normalizeMode(wp.mode);
        const key = keyFor(activeWs);
        const next = key === curKey ? null : makeContent(wp, theme, mode, connector, activeWs, target);
        return windowSwap({
            get closed() { return closed; },
            get current() { return curKey; },
            due: () => keyFor(activeWs),
            look: paintBase,
            show,
            drop: content => { if (content?._slideTimer) GLib.source_remove(content._slideTimer); },
        }, key, next);
    };
    _windows.push({ win, connector, get target() { return target; }, applyWorkspace, setScreen, restyle, teardown });
}

// Append a new (empty, opt-in) bar on `edge` to the USER config — workspace-bar's watcher
// builds it live and the user populates it via its editor ("+ Add extension" / the "+"
// gaps). Writes the same target as the bar's editor: $WORKSPACE_CONFIG or the XDG user
// config, seeded from the resolved config on first write. Never throws.
function appendBar(edge) {
    const target = userConfigPath();
    try {
        if (!GLib.file_test(target, GLib.FileTest.EXISTS)) {
            const src = resolveConfigPath();
            let json = '{\n  "version": 1,\n  "bars": []\n}\n';
            if (src && src !== target) {
                const [ok, bytes] = GLib.file_get_contents(src);
                if (ok) json = new TextDecoder().decode(bytes);
            }
            writeSettings(target, json);
        }
        const before = fileMtime(target);
        const [ok, bytes] = GLib.file_get_contents(target);
        if (!ok) throw new Error(`cannot read ${target}`);
        const raw = JSON.parse(new TextDecoder().decode(bytes));
        if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) throw new Error('config is not an object');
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
        writeSettings(target, `${JSON.stringify(raw, null, 2)}\n`);
        log(`workspace-wallpaper: added '${id}' (${edge}) to ${target}`);
    } catch (e) {
        logError(e, 'workspace-wallpaper: could not add a new bar');
    }
}

app.run([system.programInvocationName, ...system.programArgs]);
