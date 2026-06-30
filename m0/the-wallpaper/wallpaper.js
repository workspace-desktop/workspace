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
import LayerShell from 'gi://Gtk4LayerShell';
import cairo from 'cairo';
import system from 'system';

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());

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
    watchConfig(() => {
        log('the-wallpaper: config changed; restarting to apply');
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
        buildOne(wp, theme, mode, null, 'default');
        return;
    }
    for (let i = 0; i < count; i++) {
        const monitor = monitors.get_item(i);
        const connector = monitor.get_connector() || `monitor-${i}`;
        buildOne(wp, theme, mode, monitor, connector);
    }
    log(`the-wallpaper: ${count} monitor(s), theme=${theme}, mode=${mode}`);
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
    const path = imageFor(wp, connector, theme);
    const content = path && GLib.file_test(path, GLib.FileTest.EXISTS) ? makeImageWidget(path, mode) : null;
    if (content) {
        const overlay = new Gtk.Overlay();
        overlay.set_child(base);
        overlay.add_overlay(content);
        win.set_child(overlay);
    } else {
        if (path && !GLib.file_test(path, GLib.FileTest.EXISTS)) {
            log(`the-wallpaper: image not found for '${connector}': ${path}`);
        }
        win.set_child(base);
    }
    win.present();
    _windows.push(win);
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
