// Startup apps: manages XDG autostart desktop files in ~/.config/autostart.
// Lists entries, toggles Hidden and X-GNOME-Autostart-enabled, adds installed
// apps through a searchable picker, and removes entries. The session supervisor
// launches enabled entries once the desktop starts.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import GObject from 'gi://GObject';
import Pango from 'gi://Pango';

import { page, group, row, dim, addRow, clearCard, setAppIcon } from '../lib/widgets.js';
import { ACCENT_ICONS_KEY, accentIconNames } from '../../workspace-theme/accent.js';
import { currentAccentName, desktopAppIcon, onAccentChange } from '../../workspace-theme/accent-icons.js';
import { matchesQuery, parseQuery } from '../../workspace-launcher/app-search.js';
import { searchFieldsOfInfo } from '../../workspace-launcher/apps.js';
import { holdClicks } from '../../workspace-theme/clicks.js';
import { wrapTip } from '../../workspace-theme/tooltip.js';

const AUTOSTART_DIR = GLib.build_filenamev([GLib.get_user_config_dir(), 'autostart']);

export function targetFilename(appInfo) {
    const src = appInfo.get_filename?.();
    // Basename either way: a desktop id must not reach outside AUTOSTART_DIR.
    let base = GLib.path_get_basename(src || `${appInfo.get_id() || 'app'}`);
    if (!base || base === '.' || base === '..' || base.includes('/') || base === '.desktop') base = 'app';
    if (!base.endsWith('.desktop')) base += '.desktop';
    return base;
}

const PickerAppItem = GObject.registerClass(class SettingsStartupPickerItem extends GObject.Object {
    _init(app, displayName, search, added) {
        super._init();
        this.app = app;
        this.displayName = displayName;
        this.search = search;
        this.added = added;
    }
});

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
                    filename: name,
                    path,
                    kf,
                    name: get('Name') || name.replace(/\.desktop$/, ''),
                    exec: get('Exec') || '',
                    icon: get('Icon') || null,
                    accentIcons: get(ACCENT_ICONS_KEY)?.trim() === 'true',
                    enabled: getBool('Hidden') !== true && getBool('X-GNOME-Autostart-enabled') !== false,
                });
            } catch (e) {
                // Keep unparseable entries visible so the user can remove them.
                entries.push({ filename: name, path, kf: null, name, exec: 'Unreadable entry', icon: null, accentIcons: false, enabled: false });
            }
        }
    } catch (e) {
        // Missing dir means no startup apps; addApp creates it on first add.
    } finally {
        try { en?.close(null); } catch (e) { /* already closed */ }
    }
    entries.sort((a, b) => a.name.localeCompare(b.name));
    return entries;
}

function setEnabled(entry, on) {
    if (!entry.kf) return false;
    try {
        // Keep both disable conventions in sync so GNOME-disabled entries also
        // respond when turned back on.
        entry.kf.set_boolean('Desktop Entry', 'Hidden', !on);
        entry.kf.set_boolean('Desktop Entry', 'X-GNOME-Autostart-enabled', on);
        entry.kf.save_to_file(entry.path);
        return true;
    } catch (e) {
        logError(e, 'workspace-settings: could not toggle autostart entry');
        return false;
    }
}

function addApp(appInfo) {
    try {
        GLib.mkdir_with_parents(AUTOSTART_DIR, 0o755);
        const src = appInfo.get_filename?.();
        const base = targetFilename(appInfo);
        const dest = GLib.build_filenamev([AUTOSTART_DIR, base]);
        if (src) {
            // Copy the desktop file so Exec, Icon, and translations stay intact.
            const [ok, bytes] = GLib.file_get_contents(src);
            if (!ok) return false;
            GLib.file_set_contents(dest, new TextDecoder().decode(bytes));
        } else {
            const kf = new GLib.KeyFile();
            kf.set_string('Desktop Entry', 'Type', 'Application');
            kf.set_string('Desktop Entry', 'Name', appInfo.get_display_name());
            kf.set_string('Desktop Entry', 'Exec', appInfo.get_commandline() || '');
            const icon = appInfo.get_icon();
            if (icon instanceof Gio.ThemedIcon) {
                const names = icon.get_names();
                if (names?.length) kf.set_string('Desktop Entry', 'Icon', names[0]);
            } else if (icon instanceof Gio.FileIcon) {
                const p = icon.get_file()?.get_path();
                if (p) kf.set_string('Desktop Entry', 'Icon', p);
            }
            kf.save_to_file(dest);
        }
        return true;
    } catch (e) {
        logError(e, 'workspace-settings: could not add autostart entry');
        return false;
    }
}

function openAppPicker(parent, installedApps, existingFiles, onPick, onClose) {
    const win = new Gtk.Window({
        transient_for: parent,
        modal: true,
        destroy_with_parent: true,
        title: 'Add startup app',
        default_width: 420,
        default_height: 500,
    });
    win.add_css_class('workspace-settings');
    win.add_css_class('startup-picker-dialog');

    let closed = false;
    let list = null;
    let factory = null;
    let setupId = 0;
    let bindId = 0;
    let unbindId = 0;
    const detachList = () => {
        if (factory) {
            if (setupId) factory.disconnect(setupId);
            if (bindId) factory.disconnect(bindId);
            if (unbindId) factory.disconnect(unbindId);
            setupId = 0;
            bindId = 0;
            unbindId = 0;
            factory = null;
        }
        if (!list) return;
        list.set_model(null);
        list.set_factory(null);
    };
    let searchChangedId = 0;
    let searchEntry = null;
    const boundItems = new Set();
    const stopAccent = onAccentChange(() => {
        if (closed) return;
        for (const listItem of boundItems) {
            const h = listItem.get_child();
            const item = listItem.get_item();
            if (h?._icon && item) setAppIcon(h._icon, desktopAppIcon(item.app));
        }
    });
    const finish = () => {
        if (closed) return false;
        closed = true;
        stopAccent();
        boundItems.clear();
        // SearchEntry debounces search-changed by 150 ms; drop a pending one
        // so it cannot filter a closed picker.
        if (searchEntry && searchChangedId) searchEntry.disconnect(searchChangedId);
        searchChangedId = 0;
        onClose?.();
        return true;
    };
    const close = () => {
        if (!finish()) return;
        detachList();
        win.destroy();
    };

    // Use CAPTURE phase so Escape closes the dialog before Gtk.SearchEntry's
    // own Escape handling intercepts it while the entry is focused.
    const keyCtrl = new Gtk.EventControllerKey();
    keyCtrl.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
    keyCtrl.connect('key-pressed', (_c, keyval) => {
        if (keyval === Gdk.KEY_Escape) {
            close();
            return true;
        }
        return false;
    });
    win.add_controller(keyCtrl);
    win.connect('close-request', () => {
        if (finish()) detachList();
        return false;
    });
    win.connect('destroy', () => {
        finish();
    });

    const v = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 16,
        margin_bottom: 16,
        margin_start: 16,
        margin_end: 16,
    });

    const search = new Gtk.SearchEntry({ placeholder_text: 'Search apps' });
    searchEntry = search;
    search.connect('stop-search', close);
    v.append(search);

    const store = Gio.ListStore.new(PickerAppItem.$gtype);
    const items = installedApps.map((entry) => {
        const added = existingFiles.has(entry.filename) || (!!entry.id && existingFiles.has(entry.id));
        return new PickerAppItem(entry.app, entry.displayName, entry.search, added);
    });
    if (items.length) store.splice(0, 0, items);

    // The shell's app search (workspace-launcher/app-search.js): names, keywords,
    // categories, the program and the description.
    let query = '';
    let parsed = parseQuery('');
    const filter = Gtk.CustomFilter.new((item) => {
        if (!query) return true;
        return matchesQuery(item.search, parsed);
    });
    const filtered = new Gtk.FilterListModel({ model: store, filter });
    const selection = new Gtk.NoSelection({ model: filtered });

    factory = new Gtk.SignalListItemFactory();
    setupId = factory.connect('setup', (_f, listItem) => {
        const h = new Gtk.Box({ spacing: 12, valign: Gtk.Align.CENTER });
        h.add_css_class('startup-picker-row');
        const icon = new Gtk.Image({ pixel_size: 28, valign: Gtk.Align.CENTER });
        icon.add_css_class('startup-app-icon');
        const nameLabel = new Gtk.Label({
            xalign: 0,
            hexpand: true,
            ellipsize: Pango.EllipsizeMode.END,
        });
        h.append(icon);
        h.append(nameLabel);
        h._icon = icon;
        h._label = nameLabel;
        h._tag = null;
        listItem.set_child(h);
    });
    bindId = factory.connect('bind', (_f, listItem) => {
        const h = listItem.get_child();
        const item = listItem.get_item();
        if (!h || !item) return;
        boundItems.add(listItem);
        setAppIcon(h._icon, desktopAppIcon(item.app));
        h._label.set_label(item.displayName);
        if (item.added) {
            if (!h._tag) {
                const tag = new Gtk.Box({ spacing: 4, valign: Gtk.Align.CENTER });
                tag.add_css_class('startup-picker-added-tag');
                tag.append(new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 14 }));
                const addedLabel = new Gtk.Label({ label: 'Added' });
                addedLabel.add_css_class('dim-label');
                tag.append(addedLabel);
                h.append(tag);
                h._tag = tag;
            }
            h._tag.set_visible(true);
            h.add_css_class('startup-picker-added');
        } else {
            if (h._tag) h._tag.set_visible(false);
            h.remove_css_class('startup-picker-added');
        }
        listItem.set_activatable(!item.added);
        listItem.set_selectable(false);
    });
    unbindId = factory.connect('unbind', (_f, listItem) => {
        boundItems.delete(listItem);
    });

    list = new Gtk.ListView({
        model: selection,
        factory,
        single_click_activate: true,
    });
    list.add_css_class('startup-picker-list');
    holdClicks(Gtk, list);

    const scroller = new Gtk.ScrolledWindow({ hexpand: true, vexpand: true });
    scroller.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    scroller.set_child(list);

    const empty = new Gtk.Label({
        label: items.length ? 'No matching apps.' : 'No installed apps found.',
        halign: Gtk.Align.CENTER,
        valign: Gtk.Align.CENTER,
        margin_top: 24,
        margin_bottom: 24,
    });
    empty.add_css_class('dim-label');

    const bodyStack = new Gtk.Stack({
        hexpand: true,
        vexpand: true,
        overflow: Gtk.Overflow.HIDDEN,
    });
    bodyStack.add_css_class('settings-card');
    bodyStack.add_named(scroller, 'list');
    bodyStack.add_named(empty, 'empty');
    const syncEmpty = () => {
        bodyStack.set_visible_child_name(filtered.get_n_items() > 0 ? 'list' : 'empty');
    };
    syncEmpty();
    v.append(bodyStack);

    const applyFilter = () => {
        if (closed) return;
        const next = search.get_text().trim();
        if (next === query) return;
        // A longer query can match more: from 4 letters on, typos count.
        query = next;
        parsed = parseQuery(next);
        filter.changed(Gtk.FilterChange.DIFFERENT);
        syncEmpty();
    };
    searchChangedId = search.connect('search-changed', applyFilter);

    const pickItem = (item) => {
        if (closed || !item || item.added || !item.app) return;
        const chosen = item.app;
        close();
        onPick(chosen);
    };
    list.connect('activate', (_lv, pos) => pickItem(filtered.get_item(pos)));
    search.connect('activate', () => {
        if (closed) return;
        applyFilter();
        // Enter in an empty search box picks nothing: a stray Enter would add
        // whichever app sorts first.
        if (!query) return;
        const n = filtered.get_n_items();
        for (let i = 0; i < n; i++) {
            const item = filtered.get_item(i);
            if (item && !item.added) {
                pickItem(item);
                return;
            }
        }
    });

    const footer = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
    const cancel = new Gtk.Button({ label: 'Cancel' });
    cancel.connect('clicked', close);
    footer.append(cancel);
    v.append(footer);

    win.set_child(v);
    win.present();
    search.grab_focus();
    return { win, close };
}

function build(ctx) {
    const { widget, box } = page('Startup apps',
        'Apps that launch automatically when you sign in.');

    const listHolder = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
    box.append(listHolder);

    const rebuild = () => {
        clearCard(listHolder);
        const entries = listEntries();
        if (!entries.length) {
            listHolder.append(dim('No startup apps configured.'));
            return;
        }
        const g = group(null, []);
        for (const entry of entries) {
            const controls = new Gtk.Box({ spacing: 8, valign: Gtk.Align.CENTER });
            const sw = new Gtk.Switch({ active: entry.enabled, valign: Gtk.Align.CENTER, sensitive: !!entry.kf });
            sw.connect('notify::active', () => {
                if (!setEnabled(entry, sw.get_active()))
                    ctx.oops(`Could not update ${entry.path}.`);
            });
            const del = new Gtk.Button({ icon_name: 'user-trash-symbolic', valign: Gtk.Align.CENTER });
            del.add_css_class('flat');
            del.set_tooltip_text('Remove from startup');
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
            const r = row(entry.name, entry.exec || null, controls);
            if (r._subtitle) {
                r._subtitle.set_wrap(false);
                r._subtitle.set_ellipsize(Pango.EllipsizeMode.END);
                r._subtitle.set_tooltip_text(wrapTip(entry.exec));
            }
            const icon = new Gtk.Image({ pixel_size: 32, valign: Gtk.Align.CENTER });
            icon.add_css_class('startup-app-icon');
            let rowIcon = entry.icon;
            if (entry.accentIcons && typeof entry.icon === 'string') {
                const trimmed = entry.icon.trim();
                if (trimmed && !trimmed.startsWith('/')) {
                    const base = trimmed.replace(/\.(png|svg|xpm)$/i, '');
                    if (base) {
                        const baseNames = Gio.ThemedIcon.new_with_default_fallbacks(base).get_names();
                        rowIcon = Gio.ThemedIcon.new_from_names(accentIconNames(baseNames, currentAccentName()));
                    }
                }
            }
            setAppIcon(icon, rowIcon);
            r.prepend(icon);
            addRow(g._card, r);
        }
        listHolder.append(g);
    };
    rebuild();

    // Cache visible desktop apps across picker opens and drop the cache whenever
    // installed desktop files change.
    let cachedApps = null;
    const appMonitor = Gio.AppInfoMonitor.get();
    const appMonitorSig = appMonitor.connect('changed', () => { cachedApps = null; });
    const installedApps = () => {
        if (cachedApps) return cachedApps;
        cachedApps = Gio.AppInfo.get_all()
            .filter((a) => a.should_show())
            .map((app) => {
                const displayName = app.get_display_name();
                return {
                    app,
                    displayName,
                    search: searchFieldsOfInfo(app),
                    filename: targetFilename(app),
                    id: app.get_id?.() || null,
                };
            })
            .sort((a, b) => a.displayName.localeCompare(b.displayName));
        return cachedApps;
    };

    let pickerWin = null;
    let pickerClose = null;
    const stopAccent = onAccentChange(() => rebuild());
    ctx.onTeardown(() => {
        stopAccent();
        appMonitor.disconnect(appMonitorSig);
        cachedApps = null;
        if (pickerClose) pickerClose();
        pickerClose = null;
    });

    const addBtn = new Gtk.Button({ label: 'Add app', halign: Gtk.Align.START });
    addBtn.add_css_class('suggested-action');
    addBtn.connect('clicked', () => {
        if (pickerWin) {
            pickerWin.present();
            return;
        }
        const existing = new Set(listEntries().map((e) => e.filename));
        const opened = openAppPicker(
            ctx.getWindow(),
            installedApps(),
            existing,
            (app) => {
                if (addApp(app)) rebuild();
                else ctx.oops(`Could not add ${app.get_display_name()} to startup.`);
            },
            () => {
                pickerWin = null;
                pickerClose = null;
            },
        );
        pickerWin = opened.win;
        pickerClose = opened.close;
    });
    box.append(addBtn);

    box.append(dim('Saved as standard autostart entries, so they also work in other desktops.'));
    return widget;
}

export default {
    id: 'startup',
    title: 'Startup apps',
    icon: 'system-run-symbolic',
    group: 'System',
    keywords: ['autostart', 'startup', 'login', 'boot', 'launch'],
    sections: [
        { title: 'Startup applications', keywords: ['autostart', 'login items'] },
        { title: 'Add app to startup', label: 'Add app', keywords: ['autostart', 'add'] },
    ],
    build,
};
