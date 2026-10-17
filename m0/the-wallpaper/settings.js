#!/usr/bin/env -S gjs -m
//
// the-wallpaper settings — a small UI to set the desktop background: pick a light + dark
// image, the scaling mode, and the theme (auto/dark/light). Changes are written to the
// user config's `wallpaper` section and apply live (the-wallpaper hot-reloads). Stage 2 of
// the wallpaper feature; per-monitor editing comes later (the config already supports it).
//
// Launch (the settings-gear extension does this):
//   WAYLAND_DISPLAY=wayland-1 gjs -m settings.js

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import system from 'system';

import { fileMtime } from './mtime.js';
import { resolveConfigPath as resolveSharedConfigPath } from '../the-theme/config-path.js';

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
// [display label, config value] pairs.
const THEMES = [['Automatic', 'auto'], ['Dark', 'dark'], ['Light', 'light']];
const MODES = [['Zoom', 'cover'], ['Fit', 'contain'], ['Stretch', 'fill'], ['Center', 'center'], ['Tile', 'tile']];
const SOURCES = [['Single image', 'image'], ['Folder', 'folder']];
const ROTATIONS = [['Slideshow', 'slideshow'], ['Random', 'random'], ['Static', 'static']];
// Accept the familiar aliases for the current-value match (mirrors the-wallpaper).
const MODE_ALIAS = { zoom: 'cover', fit: 'contain', stretch: 'fill', centered: 'center', tiled: 'tile' };

// ---- Config read/write (the writable user config, seeded if absent; never throws) -------

function resolveConfigPath() {
    return resolveSharedConfigPath(GLib.build_filenamev([SELF_DIR, '..', 'config', 'config.default.json']));
}

// The writable user config (THESHELL_CONFIG or XDG), seeded from the resolved config the
// first time so edits never touch the read-only in-tree default. Returns null on failure.
function ensureUserConfig() {
    const target =
        GLib.getenv('THESHELL_CONFIG') ||
        GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);
    if (GLib.file_test(target, GLib.FileTest.EXISTS)) return target;
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(target), 0o755);
        const src = resolveConfigPath();
        let json = '{\n  "version": 1\n}\n';
        if (src && src !== target) {
            const [ok, bytes] = GLib.file_get_contents(src);
            if (ok) json = new TextDecoder().decode(bytes);
        }
        return GLib.file_set_contents(target, json) ? target : null;
    } catch (e) {
        logError(e, 'wallpaper-settings: could not seed the user config');
        return null;
    }
}

// Current wallpaper section (for populating the controls). Never throws.
function loadWallpaper() {
    const path = resolveConfigPath();
    if (!path) return {};
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        if (!ok) return {};
        const raw = JSON.parse(new TextDecoder().decode(bytes));
        return raw && typeof raw.wallpaper === 'object' && raw.wallpaper !== null ? raw.wallpaper : {};
    } catch (e) {
        return {};
    }
}

// The page's status line ("Changes apply immediately."), once built: where a
// refused write is reported, so a control that kept its new value does not lie.
let _status = null;
const STATUS_OK = 'Changes apply immediately.';

// Apply a mutation to the wallpaper section + write it back atomically. The mutator edits
// the wallpaper object in place. Merges into the existing section (keeps per-output config).
// Returns whether the change was written.
function update(mutator) {
    const target = ensureUserConfig();
    if (!target) {
        log('wallpaper-settings: no writable config; change not saved');
        _status?.set_label('No writable config; this change was not saved.');
        return false;
    }
    try {
        const before = fileMtime(target);
        const [ok, bytes] = GLib.file_get_contents(target);
        const raw = ok ? JSON.parse(new TextDecoder().decode(bytes)) : {};
        // An array root would take the property and then lose it in stringify.
        if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
            _status?.set_label('This change was not saved: config.json is not a JSON object.');
            return false;
        }
        const wp = typeof raw.wallpaper === 'object' && raw.wallpaper !== null ? raw.wallpaper : {};
        mutator(wp);
        raw.wallpaper = wp;
        // Another writer got in between our read and this write: nothing is
        // written, or their change would be gone (see mtime.js).
        if (fileMtime(target) !== before) {
            log('wallpaper-settings: config.json changed under us; not overwriting');
            _status?.set_label('Another program changed the config just now; this change was not saved. Try it again.');
            return false;
        }
        // file_set_contents reports a refused write as false, not as a throw.
        if (!GLib.file_set_contents(target, `${JSON.stringify(raw, null, 2)}\n`)) {
            log(`wallpaper-settings: could not write ${target}`);
            _status?.set_label('This change was not saved: the config file could not be written.');
            return false;
        }
        _status?.set_label(STATUS_OK);
        return true;
    } catch (e) {
        logError(e, 'wallpaper-settings: write failed');
        _status?.set_label(`This change was not saved: ${e.message}`);
        return false;
    }
}

// The default image for a theme ('light'/'dark'), from a string (both) or {light,dark}.
function currentImage(wp, theme) {
    const d = wp.default;
    if (typeof d === 'string') return d;
    if (d && typeof d === 'object') return typeof d[theme] === 'string' ? d[theme] : null;
    return null;
}

function setDefaultImage(theme, path) {
    update((wp) => {
        let d = wp.default;
        if (typeof d === 'string') d = { light: d, dark: d };
        else if (typeof d !== 'object' || d === null) d = {};
        if (path) d[theme] = path;
        else delete d[theme];
        wp.default = d;
    });
}

// Mutate the (ensured-object) `folder` sub-config + write.
function updateFolder(mutator) {
    update((w) => {
        const fo = w.folder && typeof w.folder === 'object' ? w.folder : {};
        mutator(fo);
        w.folder = fo;
    });
}

// ---- UI ---------------------------------------------------------------------------------

const app = new Gtk.Application({ application_id: 'org.theshell.WallpaperSettings' });
let _win = null;

app.connect('activate', () => {
    // The app is unique, so a second launch re-fires activate — present the existing window
    // instead of stacking a duplicate.
    if (_win) {
        _win.present();
        return;
    }
    const wp = loadWallpaper();
    const win = new Gtk.ApplicationWindow({ application: app, title: 'Wallpaper', default_width: 460 });
    _win = win;
    win.connect('close-request', () => {
        _win = null;
        return false;
    });

    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 14,
        margin_top: 18,
        margin_bottom: 18,
        margin_start: 18,
        margin_end: 18,
    });

    // Theme.
    box.append(makeDropdownRow('Theme', THEMES, typeof wp.theme === 'string' ? wp.theme : 'auto',
        (value) => update((w) => { w.theme = value; })));

    // Source: a single image, or a folder (slideshow / random). An UNSET source
    // must mirror the daemon's resolveSource(): image when one is configured
    // (default or any per-output override), folder otherwise — the dialog must
    // not claim "Single image" while the daemon is showing the folder slideshow.
    const outputs = wp.outputs && typeof wp.outputs === 'object' ? wp.outputs : {};
    // Same valid-image predicate as the daemon's pickThemed: a bare string or a
    // themed object with an actual path — a `{}` / null per-output stub is NOT
    // a configured image and must not flip the dropdown to "Single image".
    const themedImage = (entry) => {
        if (typeof entry === 'string') return entry;
        if (entry && typeof entry === 'object') {
            const v = entry.light || entry.dark;
            return typeof v === 'string' ? v : null;
        }
        return null;
    };
    const hasImage = !!(currentImage(wp, 'light') || currentImage(wp, 'dark')
        || Object.values(outputs).some((o) => themedImage(o)));
    const curSource = wp.source === 'folder' ? 'folder'
        : wp.source === 'image' ? 'image'
        : hasImage ? 'image' : 'folder';
    box.append(makeDropdownRow('Source', SOURCES, curSource, (value) => {
        update((w) => { w.source = value; });
        toggleSections(value);
    }));

    // --- Single-image section ---
    const imageSection = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
    imageSection.append(makeImageRow('Light image', currentImage(wp, 'light'), win, 'light'));
    imageSection.append(makeImageRow('Dark image', currentImage(wp, 'dark'), win, 'dark'));
    box.append(imageSection);

    // --- Folder section ---
    const f = wp.folder && typeof wp.folder === 'object' ? wp.folder : {};
    const folderSection = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
    folderSection.append(makeFolderRow('Light folder', f.light, win, 'light'));
    folderSection.append(makeFolderRow('Dark folder', f.dark, win, 'dark'));
    folderSection.append(makeDropdownRow('Rotation', ROTATIONS,
        ['slideshow', 'random', 'static'].includes(f.rotation) ? f.rotation : 'slideshow',
        (value) => updateFolder((fo) => { fo.rotation = value; })));
    folderSection.append(makeSpinRow('Interval (s)', Number.isFinite(f.interval) ? f.interval : 300,
        (value) => updateFolder((fo) => { fo.interval = value; })));
    folderSection.append(makeSwitchRow('Crossfade', f.fade !== false,
        (active) => updateFolder((fo) => { fo.fade = active; })));
    box.append(folderSection);

    // Scaling mode (canonical value; the current mode may be a familiar alias).
    const curMode = MODE_ALIAS[wp.mode] || wp.mode || 'cover';
    box.append(makeDropdownRow('Scaling', MODES, curMode,
        (value) => update((w) => { w.mode = value; })));

    const note = new Gtk.Label({ label: STATUS_OK, xalign: 0 });
    note.add_css_class('dim-label');
    box.append(note);
    _status = note;

    // Show only the active source's section.
    function toggleSections(source) {
        imageSection.set_visible(source !== 'folder');
        folderSection.set_visible(source === 'folder');
    }
    toggleSections(curSource);

    win.set_child(box);
    win.present();
});

function makeRow(label) {
    const row = new Gtk.Box({ spacing: 12 });
    const l = new Gtk.Label({ label, xalign: 0, hexpand: true, width_chars: 12 });
    l.set_halign(Gtk.Align.START);
    row.append(l);
    return row;
}

// `pairs` are [label, value]; `currentValue` selects the initial row. onChange gets the
// value. The handler is connected AFTER set_selected, so the initial set writes nothing.
function makeDropdownRow(label, pairs, currentValue, onChange) {
    const row = makeRow(label);
    const labels = pairs.map((p) => p[0]);
    const values = pairs.map((p) => p[1]);
    const dropdown = Gtk.DropDown.new_from_strings(labels);
    const idx = values.indexOf(currentValue);
    dropdown.set_selected(idx >= 0 ? idx : 0);
    dropdown.connect('notify::selected', () => {
        const i = dropdown.get_selected();
        if (i >= 0 && i < values.length) onChange(values[i]);
    });
    row.append(dropdown);
    return row;
}

function makeImageRow(label, current, parent, theme) {
    const row = makeRow(label);
    const pathLabel = new Gtk.Label({
        label: current ? GLib.path_get_basename(current) : '(none)',
        xalign: 1,
        hexpand: true,
        ellipsize: 3, // PANGO_ELLIPSIZE_END
    });
    if (!current) pathLabel.add_css_class('dim-label');

    const choose = new Gtk.Button({ label: 'Choose…' });
    choose.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: `Choose the ${theme} wallpaper` });
        const filter = new Gtk.FileFilter();
        filter.add_pixbuf_formats();
        filter.set_name('Images');
        const filters = new Gio.ListStore({ item_type: Gtk.FileFilter.$gtype });
        filters.append(filter);
        dialog.set_filters(filters);
        dialog.open(parent, null, (src, res) => {
            try {
                const file = src.open_finish(res);
                if (!file) return;
                const path = file.get_path();
                if (!path) return;
                setDefaultImage(theme, path);
                pathLabel.set_label(GLib.path_get_basename(path));
                pathLabel.remove_css_class('dim-label');
                clear.set_sensitive(true);
            } catch (e) {
                // dialog dismissed / cancelled — no-op
            }
        });
    });

    const clear = new Gtk.Button({ icon_name: 'edit-clear-symbolic' });
    clear.set_sensitive(!!current);
    clear.set_tooltip_text('Clear');
    clear.connect('clicked', () => {
        setDefaultImage(theme, null);
        pathLabel.set_label('(none)');
        pathLabel.add_css_class('dim-label');
        clear.set_sensitive(false);
    });

    row.append(pathLabel);
    row.append(choose);
    row.append(clear);
    return row;
}

// A folder picker row (writes folder.<theme>). Empty → '(default)' (~/Pictures/wallpaper…).
function makeFolderRow(label, current, parent, theme) {
    const row = makeRow(label);
    const pathLabel = new Gtk.Label({
        label: current ? GLib.path_get_basename(current) : '(default)',
        xalign: 1,
        hexpand: true,
        ellipsize: 3,
    });
    if (!current) pathLabel.add_css_class('dim-label');

    const choose = new Gtk.Button({ label: 'Choose…' });
    choose.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: `Choose the ${theme} wallpaper folder` });
        dialog.select_folder(parent, null, (src, res) => {
            try {
                const folder = src.select_folder_finish(res);
                const path = folder && folder.get_path();
                if (!path) return;
                updateFolder((fo) => { fo[theme] = path; });
                pathLabel.set_label(GLib.path_get_basename(path));
                pathLabel.remove_css_class('dim-label');
                clear.set_sensitive(true);
            } catch (e) {
                // dismissed / cancelled — no-op
            }
        });
    });

    const clear = new Gtk.Button({ icon_name: 'edit-clear-symbolic' });
    clear.set_sensitive(!!current);
    clear.set_tooltip_text('Reset to default folder');
    clear.connect('clicked', () => {
        updateFolder((fo) => { delete fo[theme]; });
        pathLabel.set_label('(default)');
        pathLabel.add_css_class('dim-label');
        clear.set_sensitive(false);
    });

    row.append(pathLabel);
    row.append(choose);
    row.append(clear);
    return row;
}

// A switch row. Handler connects AFTER construction, so the initial state writes nothing.
function makeSwitchRow(label, active, onChange) {
    const row = makeRow(label);
    const sw = new Gtk.Switch({ active, halign: Gtk.Align.END, valign: Gtk.Align.CENTER });
    sw.connect('notify::active', () => onChange(sw.get_active()));
    row.append(sw);
    return row;
}

// A spin-button row (seconds). set_value before connect → no write on open. The write is
// debounced so holding +/- or scrolling coalesces into ONE config write (not one reload per
// step).
function makeSpinRow(label, value, onChange) {
    const row = makeRow(label);
    const spin = Gtk.SpinButton.new_with_range(5, 86400, 30);
    spin.set_value(value);
    let debounce = 0;
    spin.connect('value-changed', () => {
        if (debounce) GLib.Source.remove(debounce);
        debounce = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 500, () => {
            debounce = 0;
            onChange(spin.get_value_as_int());
            return GLib.SOURCE_REMOVE;
        });
    });
    row.append(spin);
    return row;
}

app.run([system.programInvocationName, ...system.programArgs]);
