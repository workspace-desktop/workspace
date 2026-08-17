// Shell Profiles — save the ENTIRE workspace arrangement as a named snapshot
// and bring it back in one click: every bar (position, mode, every placed
// widget with its settings), the wallpaper configuration, and the active
// theme. Snapshots are plain JSON in ~/.config/theshell/profiles/; applying
// one writes config.json + theme.css, which every component hot-reloads —
// the whole desktop reshapes live, no restart.
//
// (Display layouts are NOT in here: those are per-monitor-set, EDID-keyed,
// and owned by the compositor in displays.json — a profile applied on a
// laptop shouldn't drag a desk's monitor arrangement along.)

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { page, group, row, dim, readFile, readConfig, writeConfigPatch, addRow } from '../lib/widgets.js';

const PROFILES_DIR = GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'profiles']);
const THEME_TARGET =
    GLib.getenv('THESHELL_THEME') ||
    GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'theme.css']);

const slugify = (name) => name.toLowerCase().replace(/[^a-z0-9]+/g, '-').replace(/^-|-$/g, '') || 'profile';

function listProfiles() {
    const out = [];
    try {
        const dir = Gio.File.new_for_path(PROFILES_DIR);
        const en = dir.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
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
    } catch (e) { /* no dir yet */ }
    out.sort((a, b) => a.name.localeCompare(b.name));
    return out;
}

function saveProfile(name) {
    const config = readConfig();
    if (config === 'corrupt') return 'config.json is not valid JSON — fix it before saving a profile.';
    try {
        GLib.mkdir_with_parents(PROFILES_DIR, 0o755);
        const path = GLib.build_filenamev([PROFILES_DIR, `${slugify(name)}.json`]);
        const snapshot = {
            version: 1,
            name,
            saved_at: GLib.DateTime.new_now_local().format_iso8601(),
            config,
            theme_css: readFile(THEME_TARGET) ?? '',
        };
        GLib.file_set_contents(path, `${JSON.stringify(snapshot, null, 2)}\n`);
        return null;
    } catch (e) {
        return `Could not save the profile: ${e.message}`;
    }
}

function applyProfile(profile) {
    // Whole-document apply (not a shallow patch): a profile IS the complete
    // arrangement. writeConfigPatch's top-level merge does exactly that when
    // handed every top-level key.
    if (!writeConfigPatch(profile.data.config)) {
        return 'Writing config.json failed (corrupt file or a concurrent edit) — try again.';
    }
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(THEME_TARGET), 0o755);
        GLib.file_set_contents(THEME_TARGET, profile.data.theme_css ?? '');
    } catch (e) {
        return `Bars applied, but the theme failed to write: ${e.message}`;
    }
    return null;
}

function build(ctx) {
    const { widget, box } = page('Shell Profiles',
        'A profile is your whole arrangement — every bar, its widgets and their settings, the wallpaper, and the theme. Applying one reshapes the desktop live.');

    const saveBox = new Gtk.Box({ spacing: 8 });
    const nameEntry = new Gtk.Entry({ placeholder_text: 'Profile name (e.g. “Work”, “Streaming”)', hexpand: true });
    const saveBtn = new Gtk.Button({ label: 'Save Current Setup' });
    saveBtn.add_css_class('suggested-action');
    saveBox.append(nameEntry);
    saveBox.append(saveBtn);
    box.append(saveBox);

    const listHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
    box.append(listHolder);

    const rebuild = () => {
        let child = listHolder.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            listHolder.remove(child);
            child = next;
        }
        const profiles = listProfiles();
        if (!profiles.length) {
            listHolder.append(dim('No saved profiles yet — set the shell up how you like it, then save it under a name.'));
            return;
        }
        const g = group('Saved Profiles', []);
        for (const p of profiles) {
            const bars = Array.isArray(p.data.config?.bars) ? p.data.config.bars.filter((b) => b.enabled !== false).length : 0;
            const when = p.saved_at ? p.saved_at.slice(0, 10) : '';
            const controls = new Gtk.Box({ spacing: 8 });
            const apply = new Gtk.Button({ label: 'Apply' });
            apply.add_css_class('suggested-action');
            apply.connect('clicked', () => {
                const dialog = new Gtk.AlertDialog({
                    message: `Apply “${p.name}”?`,
                    detail: 'Your current bars, wallpaper, and theme are replaced (save them as a profile first if you want them back).',
                    buttons: ['Cancel', 'Apply'],
                    cancel_button: 0,
                    default_button: 1,
                });
                dialog.choose(ctx.getWindow(), null, (d, res) => {
                    try {
                        if (d.choose_finish(res) !== 1) return;
                        const err = applyProfile(p);
                        if (err) ctx.oops(err);
                    } catch (e) { /* dismissed */ }
                });
            });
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

    box.append(dim('Profiles are plain JSON in ~/.config/theshell/profiles/ — portable between machines. Display layouts stay separate (they’re per-monitor-set, managed on the Displays page).'));
    return widget;
}

export default {
    id: 'profiles',
    title: 'Shell Profiles',
    icon: 'document-save-symbolic',
    group: 'Display & Shell',
    keywords: ['profile', 'preset', 'snapshot', 'backup', 'workspace configuration', 'save setup'],
    sections: [
        { title: 'Save current setup', keywords: ['snapshot', 'backup'] },
        { title: 'Apply a saved profile', keywords: ['restore', 'switch setup'] },
    ],
    build,
};
