// Edit mode — the explicit gate around the shell's layout-editing chrome.
//
// Entering writes a session-wide flag ($XDG_RUNTIME_DIR/workspace/edit-mode) that
// the bar's right-click router checks per menu-open, snapshots config.json, and
// shows a floating bottom-center HUD ("Editing the Workspace layout") with the only
// three ways out:
//   - Save & exit           keep everything done while editing
//   - Save as new profile…  snapshot the whole arrangement under a name, keep it
//   - Cancel                restore the entry-time config (bars reconcile live)
//
// The wallpaper owns this flow: it outlives bar restarts, already speaks
// layer-shell, and hosts the desktop menu that offers "Enter Edit Mode". If the
// wallpaper is restarted while editing (flag still on tmpfs), re-attach on start
// so the HUD comes back instead of stranding the session in edit mode.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import LayerShell from 'gi://Gtk4LayerShell';
import { restorePlaces, savePlaces } from '../workspace-widgets/lib/places.js';
import { settingsTarget, userConfigPath, writeSettings } from '../workspace-theme/config-path.js';

const RUNTIME_DIR = GLib.build_filenamev([GLib.get_user_runtime_dir(), 'workspace']);
const FLAG = GLib.build_filenamev([RUNTIME_DIR, 'edit-mode']);
const SNAPSHOT = GLib.build_filenamev([RUNTIME_DIR, 'edit-snapshot.json']);
const PLACE = GLib.build_filenamev([RUNTIME_DIR, 'edit-config-place']); // where config.json was behind its links
const WIDGETS = GLib.build_filenamev([RUNTIME_DIR, 'edit-widgets.json']);
const PROFILES_DIR = GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'profiles']);

function readFile(path) {
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        return ok ? new TextDecoder().decode(bytes) : null;
    } catch (e) {
        return null;
    }
}

function isJson(text) {
    try {
        return text !== null && JSON.parse(text) !== undefined;
    } catch (e) {
        return false;
    }
}

function editModeActive() {
    return GLib.file_test(FLAG, GLib.FileTest.EXISTS);
}

// Same slug rule as the settings profiles page, so profiles saved here list there.
function slugify(name) {
    return name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-+|-+$/g, '') || 'profile';
}

// Mirrors workspace-settings/pages/profiles.js saveProfile (kept intentionally tiny —
// same file format, same directory, so both UIs see one profile list).
function saveProfile(name) {
    const cfg = readFile(userConfigPath());
    if (cfg === null) {
        return 'Could not read config.json, so the profile was not saved.';
    }
    let parsed;
    try {
        parsed = JSON.parse(cfg);
    } catch (e) {
        return 'config.json is not valid JSON, so the profile was not saved.';
    }
    if (!parsed || typeof parsed !== 'object') {
        return 'config.json has no configuration object, so the profile was not saved.';
    }
    try {
        GLib.mkdir_with_parents(PROFILES_DIR, 0o755);
        const path = GLib.build_filenamev([PROFILES_DIR, `${slugify(name)}.json`]);
        if (GLib.file_test(path, GLib.FileTest.EXISTS)) {
            return `A profile named "${name}" already exists.`;
        }
        // Honor an explicit WORKSPACE_THEME override (same resolution as the
        // settings Profiles page) so the profile captures the ACTIVE theme.
        const themeTarget = GLib.getenv('WORKSPACE_THEME')
            || GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'theme.css']);
        const snapshot = {
            version: 1,
            name,
            saved_at: GLib.DateTime.new_now_local().format_iso8601(),
            config: parsed,
            theme_css: readFile(themeTarget) ?? '',
        };
        GLib.file_set_contents(path, `${JSON.stringify(snapshot, null, 2)}\n`);
        return null;
    } catch (e) {
        return `Could not save the profile: ${e.message}`;
    }
}

let _hud = null; // the floating window while edit mode is on (one, ever)
let _watch = null;

// The bar's Done button ends edit mode by taking the flag away. That keeps
// every change, like "Save and exit".
function watchFlag() {
    if (_watch) return;
    _watch = Gio.File.new_for_path(FLAG).monitor_file(Gio.FileMonitorFlags.WATCH_MOVES, null);
    _watch.connect('changed', () => {
        if (_hud && !editModeActive()) clearState();
    });
}

function showHud(app, monitor) {
    if (!_hud) _hud = buildHud(app);
    if (monitor) LayerShell.set_monitor(_hud, monitor); // where the user clicked
    _hud.present();
    watchFlag();
}

function closeHud() {
    if (_hud) {
        try {
            _hud.destroy();
        } catch (e) { /* already gone */ }
        _hud = null;
    }
}

function clearState() {
    try {
        Gio.File.new_for_path(FLAG).delete(null);
    } catch (e) {
        // A FAILED delete with the flag still present would strand the session
        // in edit mode with no HUD controls — keep the HUD up and bail.
        if (GLib.file_test(FLAG, GLib.FileTest.EXISTS)) {
            logError(e, 'edit-mode: could not clear the edit flag; staying in edit mode');
            return;
        }
    }
    for (const path of [SNAPSHOT, PLACE, WIDGETS]) {
        try {
            Gio.File.new_for_path(path).delete(null);
        } catch (e) { /* absent is fine */ }
    }
    closeHud();
}

// Leave edit mode restoring the entry-time config. The bars' config watcher
// reconciles live, so the layout snaps back without any restart. Returns false,
// and stays in edit mode with its copies, when something could not go back. Exported
// for the tests.
export function cancelEdit() {
    const snap = readFile(SNAPSHOT);
    if (isJson(snap)) { // never restore a corrupt snapshot over a good config
        const at = readFile(PLACE);
        try {
            if (at !== null && at !== settingsTarget(userConfigPath())) throw new Error('config.json is a link that points elsewhere now');
            writeSettings(userConfigPath(), snap);
        } catch (e) {
            logError(e, 'edit-mode: could not put the config back');
            return false;
        }
    }
    const widgets = readFile(WIDGETS);
    if (widgets !== null) {
        try {
            restorePlaces(JSON.parse(widgets));
        } catch (e) {
            logError(e, 'edit-mode: could not put the widgets back');
            return false;
        }
    }
    clearState();
    return true;
}

// A bar opens its tray of parts towards the middle of the screen. The panel goes
// to the end of the screen without a bar, or to the middle between two of them.
function panelSide() {
    let edges = [];
    try {
        edges = JSON.parse(readFile(userConfigPath())).bars.filter((b) => b.enabled !== false).map((b) => b.edge ?? 'top');
    } catch (e) { /* no bars, no trays */ }
    if (!edges.includes('bottom')) return 'BOTTOM';
    return edges.includes('top') ? null : 'TOP';
}

function buildHud(app) {
    const win = new Gtk.Window({ application: app ?? null, decorated: false, resizable: false });
    win.add_css_class('workspace-edit-hud');
    LayerShell.init_for_window(win);
    LayerShell.set_namespace(win, 'workspace-edit-hud');
    LayerShell.set_layer(win, LayerShell.Layer.OVERLAY);
    const side = panelSide();
    if (side) {
        LayerShell.set_anchor(win, LayerShell.Edge[side], true);
        LayerShell.set_margin(win, LayerShell.Edge[side], 96); // clear of a dock
    }
    // On-demand keyboard: the profile-name entry needs typing; everything else
    // must not steal the seat from the session.
    LayerShell.set_keyboard_mode(win, LayerShell.KeyboardMode.ON_DEMAND);

    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 8,
        margin_top: 10,
        margin_bottom: 10,
        margin_start: 14,
        margin_end: 14,
    });
    const title = new Gtk.Label({ label: 'Edit layout' });
    title.add_css_class('heading');
    box.append(title);
    const hint = new Gtk.Label({
        label: 'Click a plus on a bar to add a part.\nDrag a part to move it, or off the bar to remove it. Widgets move the same way.',
        wrap: true,
        justify: Gtk.Justification.CENTER,
        max_width_chars: 80,
    });
    hint.add_css_class('dim-label');
    box.append(hint);

    const row = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER });
    const save = new Gtk.Button({ label: 'Save and exit' });
    save.add_css_class('suggested-action');
    const saveAs = new Gtk.Button({ label: 'Save as new profile…' });
    const cancel = new Gtk.Button({ label: 'Cancel' });
    cancel.add_css_class('destructive-action');
    row.append(save);
    row.append(saveAs);
    row.append(cancel);
    box.append(row);

    // Inline name entry, revealed by "Save as new profile…" — a separate dialog
    // window on a layer surface is more grab trouble than it is worth.
    const nameRow = new Gtk.Box({ spacing: 6, visible: false });
    const nameEntry = new Gtk.Entry({ placeholder_text: 'Profile name', hexpand: true });
    const nameOk = new Gtk.Button({ label: 'Save' });
    nameOk.add_css_class('suggested-action');
    nameRow.append(nameEntry);
    nameRow.append(nameOk);
    box.append(nameRow);
    const err = new Gtk.Label({ visible: false, wrap: true, max_width_chars: 44 });
    err.add_css_class('error');
    box.append(err);

    save.connect('clicked', () => clearState());
    cancel.connect('clicked', () => {
        if (cancelEdit()) return;
        // The copies stay, so Cancel works again once the cause is gone.
        err.set_label('Not everything could go back to how it was. Try again, or press "Save and exit" to keep it as it is now.');
        err.set_visible(true);
    });
    saveAs.connect('clicked', () => {
        nameRow.set_visible(!nameRow.get_visible());
        err.set_visible(false);
        if (nameRow.get_visible()) nameEntry.grab_focus();
    });
    const doSaveAs = () => {
        const name = nameEntry.get_text().trim();
        if (!name) return;
        const failure = saveProfile(name);
        if (failure) {
            err.set_label(failure);
            err.set_visible(true);
            return;
        }
        clearState();
    };
    nameOk.connect('clicked', doSaveAs);
    nameEntry.connect('activate', doSaveAs);

    win.set_child(box);
    return win;
}

// Enter edit mode (idempotent: re-entering while active just re-presents the HUD).
export function enterEditMode(app = null, monitor = null) {
    try {
        GLib.mkdir_with_parents(RUNTIME_DIR, 0o700);
        // Snapshot FIRST: a flag without a snapshot could never cancel. Only on
        // a FRESH entry — re-entering while active must keep the ORIGINAL
        // entry-time snapshot, or Cancel restores mid-edit state (bot review).
        if (!editModeActive()) {
            const cfg = readFile(userConfigPath());
            if (cfg === null) {
                logError(new Error('config unreadable'), 'edit-mode: refusing to enter without a restorable snapshot');
                return;
            }
            GLib.file_set_contents(SNAPSHOT, cfg);
            GLib.file_set_contents(PLACE, settingsTarget(userConfigPath()) ?? '');
            GLib.file_set_contents(WIDGETS, JSON.stringify(savePlaces()));
        }
        GLib.file_set_contents(FLAG, '1\n');
    } catch (e) {
        logError(e, 'edit-mode: could not enter');
        return;
    }
    showHud(app, monitor);
}

// Called once at wallpaper startup: a flag surviving a wallpaper restart (tmpfs)
// means the session is still in edit mode with no HUD — bring it back.
export function resumeEditModeIfActive(app = null) {
    if (editModeActive()) {
        showHud(app);
    }
}
