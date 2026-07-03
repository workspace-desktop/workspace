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
import { installUserTheme } from '../the-theme/theme.js';

let _themeMonitor = null; // keeps the theme file watch alive
import LayerShell from 'gi://Gtk4LayerShell';
import cairo from 'cairo';
import system from 'system';

import { attachDesktopMenu } from './desktop-menu.js';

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

// The image path for a monitor + theme: per-output override → default → null. An entry is
// either a string (same image for both themes) or { light, dark }.
function imageFor(wp, connector, theme) {
    const pick = (entry) => {
        if (typeof entry === 'string') return entry;
        if (entry && typeof entry === 'object') {
            const v = entry[theme] || entry.light || entry.dark;
            return typeof v === 'string' ? v : null; // never hand a non-string to file_test
        }
        return null;
    };
    const outputs = wp.outputs && typeof wp.outputs === 'object' ? wp.outputs : {};
    return pick(connector ? outputs[connector] : null) || pick(wp.default);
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

// The image widget for a mode: a tiled DrawingArea, or a Gtk.Picture. Returns null if the
// image can't be loaded (caller falls back to the solid color).
function makeImageWidget(path, mode) {
    if (mode === 'tile') {
        let pixbuf;
        try {
            pixbuf = GdkPixbuf.Pixbuf.new_from_file(path);
        } catch (e) {
            logError(e, `the-wallpaper: could not load ${path} for tiling`);
            return null;
        }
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
    picture.set_filename(path);
    return picture;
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
    return wp.source === 'folder' ? 'folder' : 'image';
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
function firstDecodable(images, start, mode) {
    for (let n = 0; n < images.length; n++) {
        const i = (start + n) % images.length;
        const widget = makeImageWidget(images[i], mode);
        if (widget) return { widget, idx: i };
    }
    return null;
}

// A crossfading slideshow over `images`. Starts at a random (decodable) image, advances every
// `interval`s. Keeps at most two Stack children (the visible one + the incoming one); each
// tick removes the already-faded pages, adds the next, and crossfades to it. Returns null if
// no image in the folder decodes.
function makeSlideshow(images, mode, interval, fade) {
    const start = firstDecodable(images, Math.floor(Math.random() * images.length), mode);
    if (!start) return null;
    const stack = new Gtk.Stack({ hexpand: true, vexpand: true });
    if (fade) {
        stack.set_transition_type(Gtk.StackTransitionType.CROSSFADE);
        stack.set_transition_duration(1200);
    }
    let idx = start.idx;
    stack.add_child(start.widget);
    stack.set_visible_child(start.widget);

    GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, interval, () => {
        idx = (idx + 1) % images.length;
        const next = makeImageWidget(images[idx], mode);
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

// The content widget for an output: a folder slideshow/random/static, or a single image.
// Returns null when nothing is available (caller shows the solid color).
function makeContent(wp, theme, mode, connector) {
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
            return makeSlideshow(images, mode, resolveInterval(wp), resolveFade(wp));
        }
        // random → a random start; static / single image → the first. Both scan forward for
        // the first that decodes, so one corrupt file doesn't blank the output.
        const start = rotation === 'random' ? Math.floor(Math.random() * images.length) : 0;
        const pick = firstDecodable(images, start, mode);
        return pick ? pick.widget : null;
    }
    const path = imageFor(wp, connector, theme);
    if (path && !GLib.file_test(path, GLib.FileTest.EXISTS)) {
        log(`the-wallpaper: image not found for '${connector}': ${path}`);
        return null;
    }
    return path ? makeImageWidget(path, mode) : null;
}

// A subtle solid background when no image is set, so the desktop isn't bare.
function installFallbackCss() {
    const css = new Gtk.CssProvider();
    css.load_from_data(
        '.wp-dark { background-color: #1b1d22; } .wp-light { background-color: #d7dade; }',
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
const _windows = [];
let _configMonitor = null;

app.connect('activate', () => {
    if (!LayerShell.is_supported()) {
        printerr('the-wallpaper: FATAL — compositor does not support wlr-layer-shell');
        system.exit(1);
    }
    installFallbackCss();
    // Arm hot-reload + hold the app alive BEFORE building: if a bad config makes a surface
    // fail to build, the watcher must still be live so the user can fix it and recover.
    app.hold();
    // Only reload when the WALLPAPER section actually changes. The bar shares this config
    // file, so a bar edit fires the watcher too — but reloading the wallpaper for that would
    // black-flash the desktop for no reason, so diff the wallpaper section and ignore the rest.
    let wpSig = JSON.stringify(loadWallpaper());
    watchConfig(() => {
        const sig = JSON.stringify(loadWallpaper());
        if (sig === wpSig) return;
        wpSig = sig;
        log('the-wallpaper: wallpaper config changed; restarting to apply');
        app.quit();
    });
    try {
        buildAll();
    } catch (e) {
        logError(e, 'the-wallpaper: failed to build surfaces (will recover on next config change)');
    }
});

function buildAll() {
    const wp = loadWallpaper();
    const theme = resolveTheme(wp);
    const mode = normalizeMode(wp.mode);
    const display = Gdk.Display.get_default();
    const monitors = display ? display.get_monitors() : null;
    const count = monitors ? monitors.get_n_items() : 0;
    if (count === 0) {
        safeBuildOne(wp, theme, mode, null, 'default');
        return;
    }
    for (let i = 0; i < count; i++) {
        const monitor = monitors.get_item(i);
        const connector = monitor.get_connector() || `monitor-${i}`;
        safeBuildOne(wp, theme, mode, monitor, connector);
    }
    log(`the-wallpaper: ${count} monitor(s), theme=${theme}, mode=${mode}`);
}

// Build one output, isolating failures so a single bad monitor/config can't abort the rest.
function safeBuildOne(wp, theme, mode, monitor, connector) {
    try {
        buildOne(wp, theme, mode, monitor, connector);
    } catch (e) {
        logError(e, `the-wallpaper: failed to build surface for '${connector}'`);
    }
}

function buildOne(wp, theme, mode, monitor, connector) {
    const win = new Gtk.ApplicationWindow({ application: app });
    LayerShell.init_for_window(win);
    LayerShell.set_namespace(win, `theshell-wallpaper:${connector}`);
    LayerShell.set_layer(win, LayerShell.Layer.BACKGROUND);
    for (const edge of ['TOP', 'BOTTOM', 'LEFT', 'RIGHT']) {
        LayerShell.set_anchor(win, LayerShell.Edge[edge], true);
    }
    LayerShell.set_exclusive_zone(win, -1); // fill the whole output, reserve nothing
    if (monitor) LayerShell.set_monitor(win, monitor);

    // A colored box always backs the surface, so letterbox margins (center/contain) and an
    // undecodable image fall back to the theme color instead of the compositor's black clear.
    const base = new Gtk.Box();
    base.add_css_class(theme === 'dark' ? 'wp-dark' : 'wp-light');
    const content = makeContent(wp, theme, mode, connector);
    let child = base;
    if (content) {
        const overlay = new Gtk.Overlay();
        overlay.set_child(base);
        overlay.add_overlay(content);
        child = overlay;
    }
    win.set_child(child);
    // Right-click the desktop → a context menu (Edit Wallpaper… launches the settings GUI).
    // Pass the settings path only if it exists, so a missing settings.js greys the item out
    // instead of offering a click that silently fails.
    const settings = GLib.file_test(SETTINGS_PATH, GLib.FileTest.EXISTS) ? SETTINGS_PATH : null;
    attachDesktopMenu(child, settings, appendBar);
    win.present();
    _windows.push(win);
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
        GLib.file_set_contents(target, `${JSON.stringify(raw, null, 2)}\n`);
        log(`the-wallpaper: added '${id}' (${edge}) to ${target}`);
    } catch (e) {
        logError(e, 'the-wallpaper: could not add a new bar');
    }
}

// Watch the config file (debounced; handles atomic temp+rename saves). Module-level ref so
// the monitor isn't GC'd.
function watchConfig(onChange) {
    const path = resolveConfigPath();
    if (!path) return;
    try {
        const file = Gio.File.new_for_path(path);
        const dir = file.get_parent();
        const base = file.get_basename();
        if (!dir) return;
        _configMonitor = dir.monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
        let debounce = 0;
        _configMonitor.connect('changed', (_m, f, other, event) => {
            const names = [f && f.get_basename(), other && other.get_basename()];
            if (!names.includes(base)) return;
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
        });
    } catch (e) {
        logError(e, 'the-wallpaper: could not watch the config file');
    }
}

app.run([system.programInvocationName, ...system.programArgs]);
