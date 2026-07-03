// the-settings — Workspace Settings (M5 start): a normal floating window with a
// sidebar of panels. Writes the same config files every component hot-reloads, so
// changes apply live with no restart anywhere:
//   - Appearance: picks a shipped theme (or stock) by writing
//     ~/.config/theshell/theme.css — every surface restyles on save (the-theme).
//   - Wallpaper: edits the config's `wallpaper` key — the-wallpaper watches it.
//   - About: what this is.
//
// Process model: a UNIQUE GApplication (org.theshell.Settings): the first spawn opens
// the window, later spawns just present it.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { installUserTheme } from '../the-theme/theme.js';

let _themeMonitor = null; // keeps the theme file watch alive

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const ROOT = GLib.getenv('THESHELL_ROOT') || GLib.build_filenamev([SELF_DIR, '..']);

// The picker manages the SAME file the theme loader reads: $THESHELL_THEME wins,
// else the default user path — so picking a theme always affects this session.
const THEME_TARGET =
    GLib.getenv('THESHELL_THEME') ||
    GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'theme.css']);
const CONFIG_TARGET =
    GLib.getenv('THESHELL_CONFIG') ||
    GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);

// The shipped themes (file resolved against the tree; missing files are skipped).
const THEMES = [
    { id: 'stock', name: 'Stock', desc: 'The default look — no theme file.', file: null },
    { id: 'nord', name: 'Nord', desc: 'Arctic blues, cool greys.', file: 'config/themes/nord.css' },
    { id: 'sunset', name: 'Sunset', desc: 'Warm gradients, rose accents.', file: 'config/themes/sunset.css' },
    { id: 'mono', name: 'Mono', desc: 'Flat near-black, single accent.', file: 'config/themes/mono.css' },
    { id: 'example', name: 'Starter', desc: 'The documented example — a base to edit.', file: 'config/theme.example.css' },
];

const readFile = (path) => {
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        return ok ? new TextDecoder().decode(bytes) : null;
    } catch (e) {
        return null;
    }
};

const themeSource = (t) => (t.file ? readFile(GLib.build_filenamev([ROOT, t.file])) : '');

// Which shipped theme the CURRENT theme.css matches: exact content match, else
// 'custom' when a non-empty file exists, else 'stock'.
function currentThemeId() {
    const cur = readFile(THEME_TARGET);
    if (cur === null || cur.trim() === '') return 'stock';
    for (const t of THEMES) {
        if (t.file && themeSource(t) === cur) return t.id;
    }
    return 'custom';
}

function applyTheme(t) {
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(THEME_TARGET), 0o755);
        if (t.id === 'stock') {
            // An empty theme file IS stock: simpler than deleting (keeps the watch alive
            // and the user's place if they re-edit).
            GLib.file_set_contents(THEME_TARGET, '');
        } else {
            const src = themeSource(t);
            if (src === null) return false;
            GLib.file_set_contents(THEME_TARGET, src);
        }
        return true;
    } catch (e) {
        logError(e, 'the-settings: could not write theme.css');
        return false;
    }
}

// --- config (wallpaper) helpers --------------------------------------------------------

// Returns the parsed config, or the string 'corrupt' when the file exists but does
// not parse — the caller must NOT patch-and-write over that, or it would replace the
// user's whole config (bars and all) with just the changed key.
function readConfig() {
    const raw = readFile(CONFIG_TARGET);
    if (raw === null) return {}; // absent → seeded from defaults by the writer
    try {
        const parsed = JSON.parse(raw);
        return parsed && typeof parsed === 'object' ? parsed : 'corrupt';
    } catch (e) {
        return 'corrupt';
    }
}

// First existing packaged default, for seeding a missing user config: patching an
// empty object would otherwise shadow every default the components rely on.
function defaultConfig() {
    for (const p of [
        '/etc/xdg/theshell/config.json',
        GLib.build_filenamev([ROOT, 'config', 'config.default.json']),
    ]) {
        const raw = readFile(p);
        if (raw) {
            try {
                const parsed = JSON.parse(raw);
                if (parsed && typeof parsed === 'object') return parsed;
            } catch (e) {
                // fall through to the next candidate
            }
        }
    }
    return {};
}

function writeConfigPatch(patch) {
    try {
        const existing = GLib.file_test(CONFIG_TARGET, GLib.FileTest.EXISTS)
            ? readConfig()
            : defaultConfig();
        if (existing === 'corrupt') {
            // Refuse rather than clobber: merging into {} would destroy every other key.
            oops(`${CONFIG_TARGET} is not valid JSON — fix or remove it first; not overwriting.`);
            return false;
        }
        const cfg = existing;
        Object.assign(cfg, patch);
        GLib.mkdir_with_parents(GLib.path_get_dirname(CONFIG_TARGET), 0o755);
        GLib.file_set_contents(CONFIG_TARGET, `${JSON.stringify(cfg, null, 2)}\n`);
        return true;
    } catch (e) {
        logError(e, 'the-settings: could not write config.json');
        return false;
    }
}

// --- UI ---------------------------------------------------------------------------------

const app = new Gtk.Application({ application_id: 'org.theshell.Settings' });
let win = null;

function heading(text) {
    const l = new Gtk.Label({ label: text, xalign: 0 });
    l.add_css_class('title-2');
    return l;
}

function oops(message) {
    try {
        new Gtk.AlertDialog({ message: 'Could not save', detail: message }).show(win);
    } catch (e) {
        logError(e, 'the-settings: alert failed');
    }
}

function dim(text) {
    const l = new Gtk.Label({ label: text, xalign: 0, wrap: true });
    l.add_css_class('dim-label');
    return l;
}

function appearancePanel() {
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 24,
        margin_bottom: 24,
        margin_start: 28,
        margin_end: 28,
    });
    box.append(heading('Appearance'));
    box.append(dim('Themes are one CSS file — picking one writes ~/.config/theshell/theme.css ' +
        'and every surface restyles live. Edit that file for your own theme (see THEMING.md).'));

    const group = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, margin_top: 8 });
    const rows = new Map();
    const syncChecks = () => {
        const cur = currentThemeId();
        for (const [id, check] of rows) check.set_visible(id === cur);
        custom.set_visible(cur === 'custom');
    };
    for (const t of THEMES) {
        if (t.file && themeSource(t) === null) continue; // not shipped in this tree
        const row = new Gtk.Button();
        row.add_css_class('flat');
        const h = new Gtk.Box({ spacing: 10 });
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true });
        v.append(new Gtk.Label({ label: t.name, xalign: 0 }));
        v.append(dim(t.desc));
        const check = Gtk.Image.new_from_icon_name('object-select-symbolic');
        check.set_visible(false);
        h.append(v);
        h.append(check);
        row.set_child(h);
        row.connect('clicked', () => {
            if (applyTheme(t)) syncChecks();
            else oops(`Writing ${THEME_TARGET} failed — check permissions/disk.`);
        });
        rows.set(t.id, check);
        group.append(row);
    }
    const custom = dim('A custom theme.css is active — picking a theme above replaces it.');
    custom.set_visible(false);
    box.append(group);
    box.append(custom);
    syncChecks();
    return box;
}

function wallpaperPanel() {
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 24,
        margin_bottom: 24,
        margin_start: 28,
        margin_end: 28,
    });
    box.append(heading('Wallpaper'));
    box.append(dim('Applied live by the wallpaper — no restart.'));

    const wp = () => {
        const c = readConfig().wallpaper;
        return c && typeof c === 'object' ? c : {};
    };
    const current = dim('');
    const syncCurrent = () => {
        const c = wp();
        const what =
            c.source === 'folder'
                ? `Folder: ${typeof c.folder === 'string' ? c.folder : (c.folder?.light || c.folder?.dark || '—')}`
                : `Image: ${typeof c.default === 'string' ? c.default : (c.default?.light || c.default?.dark || '—')}`;
        current.set_label(`${what}   ·   mode: ${c.mode || 'cover'}`);
    };

    const rowBtns = new Gtk.Box({ spacing: 8, margin_top: 8 });
    const pickImage = new Gtk.Button({ label: 'Choose image…' });
    pickImage.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Choose a wallpaper image' });
        dialog.open(win, null, (d, res) => {
            try {
                const path = d.open_finish(res)?.get_path();
                if (!path) return;
                if (!writeConfigPatch({ wallpaper: { ...wp(), source: 'image', default: path } })) {
                    oops(`Writing ${CONFIG_TARGET} failed — check permissions/disk.`);
                }
                syncCurrent();
            } catch (e) {
                // dismissed
            }
        });
    });
    const pickFolder = new Gtk.Button({ label: 'Choose folder…' });
    pickFolder.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Choose a wallpaper folder' });
        dialog.select_folder(win, null, (d, res) => {
            try {
                const path = d.select_folder_finish(res)?.get_path();
                if (!path) return;
                // the-wallpaper reads folder as an object with per-theme keys.
                if (!writeConfigPatch({ wallpaper: { ...wp(), source: 'folder', folder: { light: path, dark: path } } })) {
                    oops(`Writing ${CONFIG_TARGET} failed — check permissions/disk.`);
                }
                syncCurrent();
            } catch (e) {
                // dismissed
            }
        });
    });
    rowBtns.append(pickImage);
    rowBtns.append(pickFolder);
    box.append(rowBtns);

    const modeRow = new Gtk.Box({ spacing: 6 });
    modeRow.append(new Gtk.Label({ label: 'Mode' }));
    const modes = ['cover', 'contain', 'center', 'stretch', 'tile'];
    const dd = Gtk.DropDown.new_from_strings(modes);
    dd.set_selected(Math.max(0, modes.indexOf(wp().mode || 'cover')));
    dd.connect('notify::selected', () => {
        if (!writeConfigPatch({ wallpaper: { ...wp(), mode: modes[dd.get_selected()] } })) {
            oops(`Writing ${CONFIG_TARGET} failed — check permissions/disk.`);
        }
        syncCurrent();
    });
    modeRow.append(dd);
    box.append(modeRow);
    box.append(current);
    syncCurrent();
    return box;
}

function aboutPanel() {
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 24,
        margin_bottom: 24,
        margin_start: 28,
        margin_end: 28,
    });
    box.append(heading('Workspace'));
    box.append(dim('A from-scratch, GNOME-faithful, component-isolated desktop shell.\n' +
        'Bars and docks are edited in place: right-click any bar. Themes: THEMING.md.\n' +
        'Extensions: the-bar/EXTENSIONS.md.'));
    return box;
}

app.connect('activate', () => {
    if (win) {
        win.present();
        return;
    }
    win = new Gtk.ApplicationWindow({
        application: app,
        title: 'Settings',
        default_width: 760,
        default_height: 520,
    });
    win.add_css_class('theshell-settings');
    _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib });

    const stack = new Gtk.Stack({ hexpand: true, vexpand: true });
    stack.add_titled(appearancePanel(), 'appearance', 'Appearance');
    stack.add_titled(wallpaperPanel(), 'wallpaper', 'Wallpaper');
    stack.add_titled(aboutPanel(), 'about', 'About');
    const sidebar = new Gtk.StackSidebar({ stack });
    sidebar.set_size_request(180, -1);

    const split = new Gtk.Box({ spacing: 0 });
    split.append(sidebar);
    split.append(new Gtk.Separator({ orientation: Gtk.Orientation.VERTICAL }));
    split.append(stack);
    win.set_child(split);
    win.present();
});

app.run([]);
