// Startup Apps — real XDG autostart management (~/.config/autostart/*.desktop):
// list, enable/disable (Hidden=), add any installed application, remove. The
// shell SESSION honors these entries (the supervisor launches them once the
// desktop is up), so this page is wired end-to-end, not a file editor for
// nothing.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { page, group, row, dim, addRow } from '../lib/widgets.js';

const AUTOSTART_DIR = GLib.build_filenamev([GLib.get_user_config_dir(), 'autostart']);

function listEntries() {
    const entries = [];
    let en = null;
    try {
        const dir = Gio.File.new_for_path(AUTOSTART_DIR);
        en = dir.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
        let info;
        while ((info = en.next_file(null))) {
            const name = info.get_name();
            if (!name.endsWith('.desktop')) continue;
            const path = GLib.build_filenamev([AUTOSTART_DIR, name]);
            const kf = new GLib.KeyFile();
            try {
                kf.load_from_file(path, GLib.KeyFileFlags.KEEP_COMMENTS | GLib.KeyFileFlags.KEEP_TRANSLATIONS);
                const get = (key) => {
                    try { return kf.get_string('Desktop Entry', key); } catch (e) { return null; }
                };
                const getBool = (key) => {
                    try { return kf.get_boolean('Desktop Entry', key); } catch (e) { return null; }
                };
                entries.push({
                    path,
                    kf,
                    name: get('Name') || name.replace(/\.desktop$/, ''),
                    exec: get('Exec') || '',
                    enabled: getBool('Hidden') !== true && getBool('X-GNOME-Autostart-enabled') !== false,
                });
            } catch (e) {
                // Unparseable entry: show it so the user can remove it.
                entries.push({ path, kf: null, name, exec: '(unreadable)', enabled: false });
            }
        }
    } catch (e) {
        // Missing dir = no startup apps; created on first add.
    } finally {
        try { en?.close(null); } catch (e) { /* already closed */ }
    }
    entries.sort((a, b) => a.name.localeCompare(b.name));
    return entries;
}

function setEnabled(entry, on) {
    if (!entry.kf) return false;
    try {
        // Both disable conventions must agree: an entry disabled via the GNOME
        // flag would otherwise stay disabled no matter what Hidden says.
        entry.kf.set_boolean('Desktop Entry', 'Hidden', !on);
        entry.kf.set_boolean('Desktop Entry', 'X-GNOME-Autostart-enabled', on);
        entry.kf.save_to_file(entry.path);
        return true;
    } catch (e) {
        logError(e, 'the-settings: could not toggle autostart entry');
        return false;
    }
}

function addApp(appInfo) {
    try {
        GLib.mkdir_with_parents(AUTOSTART_DIR, 0o755);
        const src = appInfo.get_filename?.();
        let base = src ? GLib.path_get_basename(src) : `${appInfo.get_id() || 'app'}`;
        if (!base.endsWith('.desktop')) base += '.desktop'; // listEntries only shows *.desktop
        const dest = GLib.build_filenamev([AUTOSTART_DIR, base]);
        if (src) {
            // Copy the app's own .desktop so Exec/Icon/etc. stay authoritative.
            const [ok, bytes] = GLib.file_get_contents(src);
            if (!ok) return false;
            GLib.file_set_contents(dest, new TextDecoder().decode(bytes));
        } else {
            const kf = new GLib.KeyFile();
            kf.set_string('Desktop Entry', 'Type', 'Application');
            kf.set_string('Desktop Entry', 'Name', appInfo.get_display_name());
            kf.set_string('Desktop Entry', 'Exec', appInfo.get_commandline() || '');
            kf.save_to_file(dest);
        }
        return true;
    } catch (e) {
        logError(e, 'the-settings: could not add autostart entry');
        return false;
    }
}

function build(ctx) {
    const { widget, box } = page('Startup Apps',
        'These launch automatically when the shell session starts. Stored as standard XDG autostart entries.');

    const listHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
    box.append(listHolder);

    const rebuild = () => {
        let child = listHolder.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            listHolder.remove(child);
            child = next;
        }
        const entries = listEntries();
        if (!entries.length) {
            listHolder.append(dim('No startup applications configured.'));
            return;
        }
        const g = group(null, []);
        for (const entry of entries) {
            const controls = new Gtk.Box({ spacing: 8 });
            const sw = new Gtk.Switch({ active: entry.enabled, valign: Gtk.Align.CENTER, sensitive: !!entry.kf });
            sw.connect('notify::active', () => {
                if (!setEnabled(entry, sw.get_active()))
                    ctx.oops(`Could not update ${entry.path}.`);
            });
            const del = new Gtk.Button({ icon_name: 'user-trash-symbolic' });
            del.add_css_class('flat');
            del.connect('clicked', () => {
                try {
                    Gio.File.new_for_path(entry.path).delete(null);
                    rebuild();
                } catch (e) {
                    ctx.oops(`Could not remove ${entry.path}: ${e.message}`);
                }
            });
            controls.append(sw);
            controls.append(del);
            addRow(g._card, row(entry.name, entry.exec, controls));
        }
        listHolder.append(g);
    };
    rebuild();

    // Add: any installed application.
    const apps = Gio.AppInfo.get_all().filter((a) => a.should_show())
        .sort((a, b) => a.get_display_name().localeCompare(b.get_display_name()));
    const addBox = new Gtk.Box({ spacing: 8 });
    const dd = Gtk.DropDown.new_from_strings(apps.map((a) => a.get_display_name()));
    dd.set_enable_search?.(true);
    const addBtn = new Gtk.Button({ label: 'Add to Startup' });
    addBtn.add_css_class('suggested-action');
    addBtn.connect('clicked', () => {
        const app = apps[dd.get_selected()];
        if (!app) return;
        if (addApp(app)) rebuild();
        else ctx.oops(`Could not create an autostart entry for ${app.get_display_name()}.`);
    });
    addBox.append(dd);
    addBox.append(addBtn);
    box.append(addBox);

    box.append(dim('Entries follow the XDG autostart spec (Hidden / OnlyShowIn honored), so they also work under other desktops.'));
    return widget;
}

export default {
    id: 'startup',
    title: 'Startup Apps',
    icon: 'system-run-symbolic',
    group: 'System',
    keywords: ['autostart', 'startup', 'login', 'boot', 'launch'],
    sections: [
        { title: 'Startup applications', keywords: ['autostart', 'login items'] },
        { title: 'Add app to startup', keywords: ['autostart', 'add'] },
    ],
    build,
};
