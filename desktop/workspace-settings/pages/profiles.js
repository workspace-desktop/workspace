// Shell Profiles — save the ENTIRE workspace arrangement as a named snapshot
// and bring it back in one click: every bar (position, mode, every placed
// widget with its settings), the wallpaper configuration, and the active
// theme. Snapshots are plain JSON in ~/.config/workspace/profiles/; applying
// one writes config.json + theme.css, which every component hot-reloads —
// the whole desktop reshapes live, no restart.
//
// (Display layouts are NOT in here: those are per-monitor-set, EDID-keyed,
// and owned by the compositor in displays.json — a profile applied on a
// laptop shouldn't drag a desk's monitor arrangement along.)

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { confirmDialog } from '../lib/dialog.js';
import { page, group, row, dim, readFile, activeConfig, replaceConfig, addRow, clearCard, ROOT } from '../lib/widgets.js';
import { PERSONAL_KEYS, arrangementToApply, workspaceModes } from '../../workspace-theme/profile-layout.js';
import { settingsTarget, writeSettings } from '../../workspace-theme/config-path.js';
import { listSnapshots, applySnapshot, takeSnapshot } from '../lib/snapshots.js';
import { burstText, burstWhen, clockText, foldBursts, pointTime, reasonText, sentenceWhen } from '../lib/restore-points.js';
import { trialApply } from '../lib/trial.js';

const PROFILES_DIR = GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'profiles']);
const THEME_TARGET =
    GLib.getenv('WORKSPACE_THEME') ||
    GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'theme.css']);

const slugify = (name) => name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'profile';

// Shipped presets: read-only profiles from the tree (config/presets/*.json).
// Same file shape as a saved profile, so Apply is the same code path.
function listPresets() {
    const out = [];
    const dirPath = GLib.build_filenamev([ROOT, 'config', 'presets']);
    let en = null;
    try {
        const dir = Gio.File.new_for_path(dirPath);
        en = dir.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
        let info;
        while ((info = en.next_file(null))) {
            const fname = info.get_name();
            if (!fname.endsWith('.json')) continue;
            const path = GLib.build_filenamev([dirPath, fname]);
            try {
                const p = JSON.parse(readFile(path));
                if (p && typeof p === 'object' && p.config) {
                    out.push({ path, name: p.name || fname, description: p.description || '', data: p, shipped: true });
                }
            } catch (e) { /* skip unparseable preset */ }
        }
    } catch (e) { /* no presets shipped */
    } finally {
        try { en?.close(null); } catch (e) { /* already closed */ }
    }
    // The recommended one first, the rest by name.
    const first = (p) => p.data.recommended === true;
    out.sort((a, b) => first(b) - first(a) || a.name.localeCompare(b.name));
    return out;
}

function listProfiles() {
    const out = [];
    let en = null;
    try {
        const dir = Gio.File.new_for_path(PROFILES_DIR);
        en = dir.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
        let info;
        while ((info = en.next_file(null))) {
            const fname = info.get_name();
            if (!fname.endsWith('.json')) continue;
            const path = GLib.build_filenamev([PROFILES_DIR, fname]);
            try {
                const p = JSON.parse(readFile(path));
                if (p && typeof p === 'object' && p.config) {
                    out.push({ path, name: p.name || fname, saved_at: p.saved_at || '', data: p });
                }
            } catch (e) { /* skip unparseable */ }
        }
    } catch (e) { /* no dir yet */
    } finally {
        try { en?.close(null); } catch (e) { /* already closed */ }
    }
    out.sort((a, b) => a.name.localeCompare(b.name));
    return out;
}

function saveProfile(name) {
    // The arrangement in use, which is the system or in-tree config until the
    // user has one of their own.
    const config = activeConfig();
    if (config === 'corrupt') return 'config.json is not valid JSON. Fix it before saving a profile.';
    try {
        GLib.mkdir_with_parents(PROFILES_DIR, 0o755);
        const path = GLib.build_filenamev([PROFILES_DIR, `${slugify(name)}.json`]);
        if (GLib.file_test(path, GLib.FileTest.EXISTS)) {
            return `A profile named "${name}" already exists. Delete it first or pick another name.`;
        }
        const arrangement = { ...config };
        for (const key of [...PERSONAL_KEYS, 'fromProfile']) delete arrangement[key];
        const snapshot = {
            version: 1,
            name,
            saved_at: GLib.DateTime.new_now_local().format_iso8601(),
            config: arrangement,
            theme_css: readFile(THEME_TARGET) ?? '',
        };
        GLib.file_set_contents(path, `${JSON.stringify(snapshot, null, 2)}\n`);
        return null;
    } catch (e) {
        return `Could not save the profile: ${e.message}`;
    }
}

// A profile that names a layout mode (the River preset says `rio`) means it for
// the workspaces that already exist too, not only the next ones: ask the
// compositor to switch each of them. Best effort; a nested session without the
// Core just keeps the config.
const WS_IFACE = `
<node><interface name="org.workspacedesktop.Workspaces1">
  <property name="WorkspaceCount" type="u" access="read"/>
  <method name="SetLayout"><arg type="u" direction="in"/><arg type="s" direction="in"/></method>
</interface></node>`;
function setWorkspaceLayouts(modes) {
    if (!modes.some(Boolean)) return;
    try {
        const Proxy = Gio.DBusProxy.makeProxyWrapper(WS_IFACE);
        const proxy = Proxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces');
        modes.forEach((mode, ws) => {
            if (!mode) return;
            proxy.call('SetLayout', new GLib.Variant('(us)', [ws, mode]), Gio.DBusCallFlags.NONE, -1, null, (pr, res) => {
                try { pr.call_finish(res); } catch (e) { logError(e, `workspace-settings: SetLayout ${ws} ${mode}`); }
            });
        });
    } catch (e) {
        logError(e, 'workspace-settings: could not switch the workspaces\' layout');
    }
}

// The layout mode of every workspace right now, oldest first (`Workspaces1.Layouts`),
// or [] without the Core. What a revert puts back after a profile switched them.
function readWorkspaceLayouts() {
    try {
        const r = Gio.DBus.session.call_sync('org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces',
            'org.freedesktop.DBus.Properties', 'Get',
            new GLib.Variant('(ss)', ['org.workspacedesktop.Workspaces1', 'Layouts']),
            new GLib.VariantType('(v)'), Gio.DBusCallFlags.NONE, 3000, null);
        const [v] = r.deep_unpack();
        const list = JSON.parse(v.deep_unpack());
        return Array.isArray(list) ? list.filter((m) => typeof m === 'string') : [];
    } catch (e) {
        return [];
    }
}

// Apply a profile behind the keep-or-revert countdown. The per-workspace layout
// switch is part of the trial: a revert puts back the mode of each workspace it switched,
// since config.json only decides the mode of workspaces made later.
function applyProfileOnTrial(ctx, p) {
    let undo = [];
    return trialApply(ctx, {
        reason: 'pre-profile',
        what: `the "${p.name}" profile`,
        apply: () => {
            const before = activeConfig();
            const err = applyProfile(p);
            if (err) return err;
            let had = [];
            const modes = workspaceModes(() => (had = readWorkspaceLayouts()), p.data.config, before, activeConfig());
            undo = modes.map((mode, i) => mode && had[i]);
            setWorkspaceLayouts(modes);
            return null;
        },
        onRevert: () => setWorkspaceLayouts(undo),
    });
}

/** Write the files of `profile`. Returns an error string, or null. Exported for the tests. */
export function applyProfile(profile) {
    // Validate BEFORE touching any file: a hand-edited profile must not be
    // able to corrupt config.json or wipe the theme.
    const cfg = profile.data?.config;
    if (!cfg || typeof cfg !== 'object' || Array.isArray(cfg)) {
        return 'This profile file is missing a valid config object. Nothing was applied.';
    }
    const hasTheme = typeof profile.data.theme_css === 'string';

    // Theme first (with rollback): if the LAST write failed after the config
    // was already replaced, the desktop would be left half-applied. Order +
    // rollback keeps apply all-or-nothing.
    const previousTheme = readFile(THEME_TARGET);
    const changeTheme = hasTheme && previousTheme !== profile.data.theme_css;
    const themeAt = settingsTarget(THEME_TARGET);
    if (changeTheme) {
        try {
            writeSettings(THEME_TARGET, profile.data.theme_css);
        } catch (e) {
            return `Could not write the theme: ${e.message}`;
        }
    }
    // Compute the merged document inside replaceConfig's race guard so a
    // concurrent edit (such as setInputOption) cannot be dropped.
    const { name, shipped } = profile;
    if (!replaceConfig((current) => arrangementToApply(current, cfg, name, { shipped, keepsTheme: !hasTheme }))) {
        // Only the file that this wrote. The link can lead to another one by now.
        if (changeTheme && settingsTarget(THEME_TARGET) === themeAt && readFile(themeAt) === profile.data.theme_css) {
            try {
                if (previousTheme !== null) writeSettings(themeAt, previousTheme);
                else GLib.unlink(themeAt);
            } catch (e) { /* best effort */ }
        }
        return 'Could not save. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.';
    }
    return null;
}

function build(ctx) {
    const { widget, box } = page('Shell profiles',
        'Save and switch your bars, widgets, wallpaper, and theme. Applying a profile updates the desktop immediately. Wallpapers you chose yourself and settings a profile does not set, such as workspace rules and pointer tuning, stay unchanged.');

    const saveBox = new Gtk.Box({ spacing: 8 });
    const nameEntry = new Gtk.Entry({ placeholder_text: 'Profile name (e.g. "Work", "Streaming")', hexpand: true });
    const saveBtn = new Gtk.Button({ label: 'Save current setup' });
    saveBtn.add_css_class('suggested-action');
    saveBox.append(nameEntry);
    saveBox.append(saveBtn);
    box.append(saveBox);
    box.append(dim('Profiles are JSON files in ~/.config/workspace/profiles/ that can move between machines. Display layouts and input tuning stay local to this machine.'));

    const confirmApply = (p, message, detail) => {
        confirmDialog(ctx.getWindow(), { message, detail, action: 'Apply', defaultAction: true }).then((yes) => {
            if (!yes) return;
            const err = applyProfileOnTrial(ctx, p);
            if (err) ctx.oops(err);
        });
    };

    // --- Built-in presets: whole pre-made workspaces, shipped with the shell.
    const presets = listPresets();
    if (presets.length) {
        const pg = group('Pre-made workspaces', []);
        for (const p of presets) {
            const apply = new Gtk.Button({ label: 'Apply' });
            apply.connect('clicked', () => confirmApply(
                p,
                `Switch to the "${p.name}" workspace?`,
                p.data.config.layout?.workspaceStrip === 'top'
                    ? 'This replaces your bars and theme and moves the workspace strip to the top. You can revert the change or restore your previous settings later.'
                    : 'This replaces your current bars and theme. A wallpaper you chose yourself is kept. Save your current setup as a profile first if you want it back.',
            ));
            const r = row(p.name, p.description, apply);
            // The name is what the user compares by; the description supports it.
            r._title.add_css_class('settings-row-strong');
            if (p.data.recommended === true) {
                const line = new Gtk.Box({ spacing: 8 });
                const column = r._title.get_parent();
                column.remove(r._title);
                line.append(r._title);
                line.append(new Gtk.Label({ label: 'Recommended', valign: Gtk.Align.CENTER, css_classes: ['settings-tag'] }));
                column.prepend(line);
            }
            addRow(pg._card, r);
        }
        box.append(pg);
    }

    const listHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
    box.append(listHolder);

    const rebuild = () => {
        clearCard(listHolder);
        const profiles = listProfiles();
        if (!profiles.length) {
            listHolder.append(dim('No saved profiles yet. Arrange the shell how you like it, then save it under a name.'));
            return;
        }
        const g = group('Saved profiles', []);
        for (const p of profiles) {
            const bars = Array.isArray(p.data.config?.bars) ? p.data.config.bars.filter((b) => b.enabled !== false).length : 0;
            const when = p.saved_at ? p.saved_at.slice(0, 10) : '';
            const controls = new Gtk.Box({ spacing: 8 });
            const apply = new Gtk.Button({ label: 'Apply' });
            apply.add_css_class('suggested-action');
            apply.connect('clicked', () => confirmApply(
                p,
                `Apply "${p.name}"?`,
                'This replaces your current bars and theme. A wallpaper you chose yourself is kept. Save your current setup first if you want it back.',
            ));
            const del = new Gtk.Button({ icon_name: 'user-trash-symbolic' });
            del.add_css_class('flat');
            del.connect('clicked', () => {
                try {
                    Gio.File.new_for_path(p.path).delete(null);
                    rebuild();
                } catch (e) {
                    ctx.oops(`Could not delete ${p.path}: ${e.message}`);
                }
            });
            controls.append(apply);
            controls.append(del);
            addRow(g._card, row(p.name, `${bars} bar${bars === 1 ? '' : 's'}${when ? ` · saved ${when}` : ''}`, controls));
        }
        listHolder.append(g);
    };
    rebuild();

    saveBtn.connect('clicked', () => {
        const name = nameEntry.get_text().trim();
        if (!name) {
            ctx.oops('Give the profile a name first.');
            return;
        }
        const err = saveProfile(name);
        if (err) ctx.oops(err);
        else {
            nameEntry.set_text('');
            rebuild();
        }
    });

    // --- Restore points ----------------------------------------------------------
    //
    // Distinct from profiles on purpose. A profile is an arrangement you CHOSE and
    // named; a restore point is a copy taken automatically of one that WORKED. The
    // session takes one once it has stayed up for two minutes, and rolls back to the
    // newest one by itself after three crashes in a row — because a desktop that will
    // not start cannot be repaired from the settings app that is on it.
    //
    // This is the same set of files and the same directory the session script uses, so
    // a point saved here can be restored from a TTY with `workspace-restore` and the
    // other way round.
    const askRestore = (snap, when) => {
        confirmDialog(ctx.getWindow ? ctx.getWindow() : null, {
            message: 'Restore this point?',
            detail: 'Your bars, theme, workspaces, and display layout return to '
                + `how they were ${when}. Your current setup is saved as `
                + 'a restore point first, so you can undo this.',
            action: 'Restore',
            defaultAction: true,
        }).then((yes) => {
            if (!yes) return;
            const err = applySnapshot(snap);
            if (err) ctx.oops(err);
            else {
                ctx.oops('Bars and wallpaper update immediately. '
                    + 'Display layout updates after you sign out and back in.', 'Restored');
            }
            refreshRestore();
        });
    };
    // A Restore button whose accessible name says which point it restores: a
    // screen reader on a list of identical "Restore" buttons gives no way to choose.
    const restoreButton = (snap, when) => {
        const b = new Gtk.Button({ label: 'Restore', valign: Gtk.Align.CENTER });
        b.update_property([Gtk.AccessibleProperty.LABEL], [`Restore the point taken ${when}`]);
        b.connect('clicked', () => askRestore(snap, when));
        return b;
    };
    // The title of a point row: the day, then the time in tabular figures so the
    // times line up from row to row.
    const whenTitle = (day, times) => {
        const h = new Gtk.Box({ spacing: 0 });
        // The day gives way first on a narrow window; the time never does.
        h.append(new Gtk.Label({ label: times ? `${day}, ` : day, xalign: 0, ellipsize: 3 }));
        if (times) {
            const t = new Gtk.Label({ label: times, xalign: 0 });
            t.add_css_class('restore-time');
            h.append(t);
        }
        return h;
    };
    const pointRow = (titleWidget, subtitle, control, extraClass = null) => {
        const h = new Gtk.Box({ spacing: 12 });
        h.add_css_class('settings-row');
        if (extraClass) h.add_css_class(extraClass);
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true, valign: Gtk.Align.CENTER });
        v.append(titleWidget);
        if (subtitle) {
            const s = new Gtk.Label({ label: subtitle, xalign: 0, wrap: true });
            s.add_css_class('dim-label');
            s.add_css_class('settings-row-subtitle');
            v.append(s);
        }
        h.append(v);
        h.append(control);
        return h;
    };
    // Bursts the user opened, by the name of their earliest point, so a refresh
    // after a restore keeps them open.
    const openBursts = new Set();
    let restoreRows = [];
    const refreshRestore = () => {
        for (const w of restoreRows) rg._card.remove(w);
        restoreRows = [];
        const addPointRow = (w) => {
            const before = rg._card.get_last_child();
            addRow(rg._card, w);
            for (let c = before ? before.get_next_sibling() : rg._card.get_first_child(); c; c = c.get_next_sibling()) {
                restoreRows.push(c);
            }
        };
        const snaps = listSnapshots();
        if (!snaps.length) {
            const empty = dim('No restore points yet. One is saved automatically once a session has been '
                + 'up for two minutes.');
            empty.add_css_class('settings-row');
            addPointRow(empty);
            return;
        }
        const now = GLib.DateTime.new_now_local();
        for (const burst of foldBursts(snaps)) {
            const earliest = burst[burst.length - 1];
            const { day, times } = burstWhen(burst, now);
            const when = sentenceWhen(earliest, now);
            if (burst.length === 1) {
                addPointRow(pointRow(whenTitle(day, times), reasonText(earliest.reason),
                    restoreButton(earliest, when)));
                continue;
            }
            const controls = new Gtk.Box({ spacing: 6, valign: Gtk.Align.CENTER });
            const toggle = new Gtk.Button({ valign: Gtk.Align.CENTER });
            toggle.add_css_class('flat');
            controls.append(toggle);
            controls.append(restoreButton(earliest, when));
            addPointRow(pointRow(whenTitle(day, times),
                `${burstText(earliest.reason, burst.length)}. Restore goes back to ${clockText(pointTime(earliest.name))}.`,
                controls));

            const inner = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
            for (const snap of burst) {
                const sep = new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });
                sep.add_css_class('settings-row-sep');
                inner.append(sep);
                const t = pointTime(snap.name);
                const time = new Gtk.Label({ label: t === null ? snap.name : clockText(t, { seconds: true }), xalign: 0 });
                time.add_css_class('restore-time');
                inner.append(pointRow(time, null, restoreButton(snap, sentenceWhen(snap, now)), 'restore-subrow'));
            }
            const revealer = new Gtk.Revealer({
                child: inner,
                transition_type: Gtk.RevealerTransitionType.SLIDE_DOWN,
                reveal_child: openBursts.has(earliest.name),
            });
            const sync = () => {
                const open = revealer.get_reveal_child();
                const text = `${open ? 'Hide' : 'Show'} the ${burst.length} points`;
                toggle.set_icon_name(open ? 'pan-up-symbolic' : 'pan-down-symbolic');
                toggle.set_tooltip_text(text);
                toggle.update_property([Gtk.AccessibleProperty.LABEL], [text]);
                toggle.update_state([Gtk.AccessibleState.EXPANDED], [open ? 1 : 0]);
            };
            toggle.connect('clicked', () => {
                const open = !revealer.get_reveal_child();
                revealer.set_reveal_child(open);
                if (open) openBursts.add(earliest.name);
                else openBursts.delete(earliest.name);
                sync();
            });
            sync();
            rg._card.append(revealer);
            restoreRows.push(revealer);
        }
    };
    const savePointBtn = new Gtk.Button({ label: 'Save restore point' });
    savePointBtn.connect('clicked', () => {
        if (takeSnapshot('manual')) refreshRestore();
        else ctx.oops('Could not save a restore point. Check ~/.local/state/workspace.');
    });
    const rg = group('Restore points', [row(
        'Return to a configuration that worked',
        'Saved automatically after two minutes of uptime. After three '
        + 'crashes in a row, the session restores the newest one.',
        savePointBtn)]);
    box.append(rg);
    refreshRestore();
    return widget;
}

export default {
    id: 'profiles',
    title: 'Shell profiles',
    icon: 'document-save-symbolic',
    group: 'Display & shell',
    keywords: ['profile', 'preset', 'snapshot', 'backup', 'workspace configuration', 'save setup'],
    sections: [
        { title: 'Save current setup', keywords: ['snapshot', 'backup'] },
        { title: 'Apply a saved profile', label: 'Saved profiles', keywords: ['restore', 'switch setup'] },
        { title: 'Pre-made workspaces', keywords: ['preset', 'workspace', 'floating', 'garden', 'asthma', 'united', 'headcanon', 'river', 'rio', 'plan9', 'continuous', 'eleven', 'experience', 'two columns', 'infinite loop', 'deskbar', 'beos', 'haiku', 'taskbar', 'start menu', 'dock', 'menu bar', 'gnome', 'plasma', 'unity', 'ubuntu', 'layout'] },
        { title: 'Restore points', keywords: ['restore', 'recover', 'undo', 'rollback', 'broken', 'stuck', 'snapshot', 'backup'] },
    ],
    build,
};
