import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Pango from 'gi://Pango';

import { desktopAppIcon, onAccentChange } from '../../workspace-theme/accent-icons.js';
import { page, group, row, dim, setAppIcon } from '../lib/widgets.js';

// Each category maps to a symbolic row icon and the content types the chosen
// app becomes default for. The first type is the one we read the current
// default from.
const CATEGORIES = [
    ['Web', 'web-browser-symbolic', ['x-scheme-handler/http', 'x-scheme-handler/https', 'text/html']],
    ['Mail', 'mail-unread-symbolic', ['x-scheme-handler/mailto']],
    ['Files', 'folder-symbolic', ['inode/directory']],
    ['Text', 'document-edit-symbolic', ['text/plain']],
    ['Images', 'image-x-generic-symbolic', ['image/png', 'image/jpeg', 'image/webp']],
    ['Music', 'audio-x-generic-symbolic', ['audio/mpeg', 'audio/flac', 'audio/ogg']],
    ['Video', 'video-x-generic-symbolic',
        ['video/mp4', 'video/x-matroska', 'video/webm', 'video/quicktime', 'video/mpeg', 'video/x-msvideo']],
    ['PDF', 'x-office-document-symbolic', ['application/pdf']],
];

const DEFAULT_GROUP = 'Default Applications';
const EXTERNAL_DEBOUNCE_MS = 120;
const SELF_WRITE_WINDOW_US = 400_000;
const COLLATOR = new Intl.Collator();

const compareEntries = (a, b) =>
    COLLATOR.compare(a.label, b.label) || COLLATOR.compare(a.id, b.id);

function makeAppEntry(id, app) {
    const icon = desktopAppIcon(app);
    const iconKey = icon ? (icon.to_string() ?? null) : '';
    return { id, app, label: app.get_display_name(), icon, iconKey };
}

function appsDirsStamp() {
    const dirs = [GLib.get_user_data_dir(), ...GLib.get_system_data_dirs()]
        .map((dir) => GLib.build_filenamev([dir, 'applications']));
    return dirs.map((dir) => {
        try {
            const info = Gio.File.new_for_path(dir).query_info(
                'unix::inode,time::modified,time::modified-usec', Gio.FileQueryInfoFlags.NONE, null);
            return `${info.get_attribute_uint64('unix::inode')}.${info.get_attribute_uint64('time::modified')}.${info.get_attribute_uint32('time::modified-usec')}`;
        } catch {
            return '-';
        }
    }).join('|');
}

function readConfiguredDefaults(installed) {
    // Gio's default lookup also returns implicit handlers. Read the configured
    // defaults in XDG order so an unconfigured row can show "None set".
    const desktops = (GLib.getenv('XDG_CURRENT_DESKTOP') ?? '').split(':')
        .filter((name) => /^[A-Za-z0-9_-]+$/.test(name))
        .map((name) => name.toLowerCase());
    const names = [...desktops.map((name) => `${name}-mimeapps.list`), 'mimeapps.list'];
    const configDirs = [GLib.get_user_config_dir(), ...GLib.get_system_config_dirs()];
    const dataDirs = [GLib.get_user_data_dir(), ...GLib.get_system_data_dirs()]
        .map((dir) => GLib.build_filenamev([dir, 'applications']));
    const paths = [
        ...configDirs.flatMap((dir) => names.map((name) => GLib.build_filenamev([dir, name]))),
        ...dataDirs.flatMap((dir) => [...names, 'defaults.list'].map((name) => GLib.build_filenamev([dir, name]))),
    ];
    const defaults = new Map();
    const types = CATEGORIES.map(([, , [primary]]) => primary);
    const file = new GLib.KeyFile();
    for (const path of paths) {
        if (!GLib.file_test(path, GLib.FileTest.IS_REGULAR)) continue;
        try {
            file.load_from_file(path, GLib.KeyFileFlags.NONE);
        } catch {
            continue;
        }
        if (!file.has_group(DEFAULT_GROUP)) continue;
        for (const type of types) {
            if (defaults.has(type)) continue;
            let ids;
            try {
                ids = file.get_string_list(DEFAULT_GROUP, type);
            } catch {
                continue;
            }
            const id = ids.find((id) => installed.has(id));
            if (id) defaults.set(type, id);
        }
        if (defaults.size === types.length) break;
    }
    return defaults;
}

const AppChoice = GObject.registerClass(class SettingsDefaultAppChoice extends GObject.Object {
    _init(app, label, icon = null, iconKey = '') {
        super._init();
        this.app = app;
        this.label = label;
        this.icon = icon;
        this.iconKey = iconKey;
    }
});

function categoryIcon(iconName) {
    const img = Gtk.Image.new_from_icon_name(iconName);
    img.set_pixel_size(16);
    img.set_valign(Gtk.Align.CENTER);
    img.add_css_class('apps-category-icon');
    return img;
}

function buildAppDropDown(sizeGroup, applyAppIcon) {
    const makeRow = (spacing, labelProps) => {
        const box = new Gtk.Box({ spacing, valign: Gtk.Align.CENTER });
        const icon = new Gtk.Image({ pixel_size: 20, valign: Gtk.Align.CENTER });
        icon.add_css_class('apps-item-icon');
        const name = new Gtk.Label({ xalign: 0, hexpand: true, ...labelProps });
        box.append(icon);
        box.append(name);
        box._icon = icon;
        box._label = name;
        return box;
    };
    const bindRow = (box, item) => {
        box._label.set_label(item.label);
        if (item.app) {
            box._icon.set_visible(true);
            applyAppIcon(box._icon, item);
            box._label.remove_css_class('dim-label');
        } else {
            box._icon.set_visible(false);
            box._icon.clear();
            box._icon._iconKey = undefined;
            box._label.add_css_class('dim-label');
        }
    };

    const buttonFactory = new Gtk.SignalListItemFactory();
    const btnSetup = buttonFactory.connect('setup', (_f, listItem) => {
        listItem.set_child(makeRow(8, { ellipsize: Pango.EllipsizeMode.END, max_width_chars: 22 }));
    });
    const btnBind = buttonFactory.connect('bind', (_f, listItem) => {
        const box = listItem.get_child();
        const item = listItem.get_item();
        if (box && item) bindRow(box, item);
    });

    const listFactory = new Gtk.SignalListItemFactory();
    const dd = new Gtk.DropDown({
        factory: buttonFactory,
        list_factory: listFactory,
    });
    const listRows = new Set();
    const selectedItemSig = dd.connect('notify::selected-item', () => {
        const sel = dd.get_selected_item();
        for (const box of listRows) {
            box._check.set_opacity(box._item === sel ? 1 : 0);
        }
    });
    const listSetup = listFactory.connect('setup', (_f, listItem) => {
        const box = makeRow(10, { max_width_chars: 32 });
        box.add_css_class('apps-dropdown-item');
        const check = new Gtk.Image({
            icon_name: 'object-select-symbolic',
            pixel_size: 14,
            valign: Gtk.Align.CENTER,
        });
        box.append(check);
        box._check = check;
        box._item = null;
        listRows.add(box);
        listItem.set_child(box);
    });
    const listUnbind = listFactory.connect('unbind', (_f, listItem) => {
        const box = listItem.get_child();
        if (box) box._item = null;
    });
    const listTeardown = listFactory.connect('teardown', (_f, listItem) => {
        const box = listItem.get_child();
        if (box) {
            box._item = null;
            listRows.delete(box);
        }
    });
    const listBind = listFactory.connect('bind', (_f, listItem) => {
        const box = listItem.get_child();
        const item = listItem.get_item();
        if (!box || !item) return;
        box._item = item;
        box._label.set_ellipsize(item.label.length > 28 ? Pango.EllipsizeMode.END : Pango.EllipsizeMode.NONE);
        bindRow(box, item);
        box._check.set_opacity(dd.get_selected_item() === item ? 1 : 0);
    });

    dd.add_css_class('apps-dropdown');
    dd.add_css_class('settings-dark-dropdown');
    sizeGroup.add_widget(dd);
    const disconnect = () => {
        dd.disconnect(selectedItemSig);
        buttonFactory.disconnect(btnSetup);
        buttonFactory.disconnect(btnBind);
        listFactory.disconnect(listSetup);
        listFactory.disconnect(listBind);
        listFactory.disconnect(listUnbind);
        listFactory.disconnect(listTeardown);
        for (const box of listRows) box._item = null;
        listRows.clear();
        sizeGroup.remove_widget(dd);
    };
    return { dd, disconnect };
}

function appRow(catIndex, label, iconName, primaryType, categoryTypes, sizeGroup, applyAppIcon, onSelfWrite, onError) {
    const { dd, disconnect } = buildAppDropDown(sizeGroup, applyAppIcon);
    let savedId;
    let updating = false;
    let prevKeys = null;

    function update(defaults, catalog) {
        const currentId = defaults.get(primaryType);
        const base = catalog.byCategory[catIndex];
        let choices = base;
        let selectedIdx = 0;
        if (currentId) {
            const idx = base.findIndex((entry) => entry.id === currentId);
            if (idx >= 0) {
                selectedIdx = idx;
            } else {
                const currentApp = catalog.installed.get(currentId);
                choices = [...base, makeAppEntry(currentId, currentApp)].sort(compareEntries);
                selectedIdx = choices.findIndex((entry) => entry.id === currentId);
            }
        }

        const nextKeys = [];
        if (!currentId) nextKeys.push('');
        for (const entry of choices) {
            nextKeys.push(`${entry.id}\0${entry.label}\0${entry.iconKey ?? ''}`);
        }
        const sameModel = prevKeys !== null && prevKeys.length === nextKeys.length &&
            prevKeys.every((key, idx) => key === nextKeys[idx]);
        const sensitive = choices.length > 0;

        updating = true;
        try {
            if (!sameModel) {
                const store = Gio.ListStore.new(AppChoice.$gtype);
                if (!currentId) store.append(new AppChoice(null, 'None set'));
                for (const entry of choices) {
                    store.append(new AppChoice(entry.app, entry.label, entry.icon, entry.iconKey));
                }
                dd.set_model(store);
                prevKeys = nextKeys;
            }
            if (dd.get_selected() !== selectedIdx) dd.set_selected(selectedIdx);
            if (dd.get_sensitive() !== sensitive) dd.set_sensitive(sensitive);
        } finally {
            updating = false;
        }
        if (savedId && savedId !== currentId) {
            onError('A desktop-specific default takes precedence over this change.');
        }
        savedId = undefined;
    }

    const selectedSig = dd.connect('notify::selected', () => {
        if (updating) return;
        const app = dd.get_selected_item()?.app;
        if (!app) return;
        savedId = undefined;
        for (const type of categoryTypes) {
            try {
                app.set_as_default_for_type(type);
            } catch (e) {
                onSelfWrite();
                onError(`Could not set ${app.get_display_name()} for ${type}. ${e.message}`);
                return;
            }
        }
        savedId = app.get_id();
        onSelfWrite();
    });
    const r = row(label, null, dd);
    r.add_css_class('apps-row');
    r.prepend(categoryIcon(iconName));
    r._dropdown = dd;
    const disconnectRow = () => {
        dd.disconnect(selectedSig);
        r._dropdown = null;
        prevKeys = null;
        disconnect();
    };
    return { row: r, update, disconnect: disconnectRow };
}

function build(ctx) {
    const { widget, box } = page('Default apps',
        'Choose which app opens each file or link type. Applies to your account.');

    let tornDown = false;
    let wasMapped = false;
    let pendingExternalRefresh = false;
    let localRefreshSource = 0;
    let externalRefreshSource = 0;
    let lastSelfWriteUs = 0;
    let catalog = null;

    // Resolve each distinct icon once per page build (or icon theme change).
    const iconCache = new Map();
    let iconEpoch = 0;
    let iconTheme = null;
    let iconThemeSig = 0;
    const clearIconCache = () => {
        iconCache.clear();
        iconEpoch++;
    };
    const ensureIconThemeWatch = (display) => {
        if (iconTheme || !display) return;
        iconTheme = Gtk.IconTheme.get_for_display(display);
        iconThemeSig = iconTheme.connect('changed', clearIconCache);
    };
    const applyAppIcon = (img, item) => {
        const key = item.iconKey;
        if (key === null) {
            img._iconKey = undefined;
            setAppIcon(img, item.icon);
            return;
        }
        if (img._iconKey === key && img._iconEpoch === iconEpoch) return;
        let resolved = iconCache.get(key);
        if (!resolved) {
            ensureIconThemeWatch(img.get_display());
            setAppIcon(img, item.icon);
            resolved = img.get_storage_type() === Gtk.ImageType.GICON
                ? { gicon: img.get_gicon(), iconName: null }
                : { gicon: null, iconName: img.get_icon_name() };
            iconCache.set(key, resolved);
        } else if (resolved.gicon) {
            img.set_from_gicon(resolved.gicon);
        } else {
            img.set_from_icon_name(resolved.iconName);
        }
        img._iconKey = key;
        img._iconEpoch = iconEpoch;
    };

    const categoryTypeSets = CATEGORIES.map(([, , types]) =>
        new Set(types.map((type) => Gio.content_type_from_mime_type(type))));
    const typeToCatMask = new Map();
    for (let i = 0; i < categoryTypeSets.length; i++) {
        const bit = 1 << i;
        for (const canon of categoryTypeSets[i]) {
            typeToCatMask.set(canon, (typeToCatMask.get(canon) ?? 0) | bit);
        }
    }
    const allCatsMask = (1 << CATEGORIES.length) - 1;

    function loadCatalog() {
        const dirStamp = appsDirsStamp();
        const installed = new Map();
        const byCategory = CATEGORIES.map(() => []);
        const mimeCache = new Map();
        for (const app of Gio.AppInfo.get_all()) {
            const id = app.get_id();
            if (!id) continue;
            installed.set(id, app);
            if (!app.should_show()) continue;
            const supported = app.get_supported_types();
            if (!supported?.length) continue;
            let mask = 0;
            for (const mime of supported) {
                let canon = mimeCache.get(mime);
                if (canon === undefined) {
                    canon = Gio.content_type_from_mime_type(mime);
                    mimeCache.set(mime, canon);
                }
                const bits = typeToCatMask.get(canon);
                if (bits) {
                    mask |= bits;
                    if (mask === allCatsMask) break;
                }
            }
            if (!mask) continue;
            const entry = makeAppEntry(id, app);
            for (let i = 0; i < CATEGORIES.length; i++) {
                if (mask & (1 << i)) byCategory[i].push(entry);
            }
        }
        for (const list of byCategory) list.sort(compareEntries);
        return { dirStamp, installed, byCategory };
    }

    function refresh(rescanApps = true) {
        if (tornDown) return;
        if (rescanApps || !catalog) {
            if (catalog) clearIconCache();
            catalog = loadCatalog();
        }
        const defaults = readConfiguredDefaults(catalog.installed);
        for (const { update } of rows) update(defaults, catalog);
    }

    const queueLocalRefresh = () => {
        if (tornDown) return;
        lastSelfWriteUs = GLib.get_monotonic_time();
        if (localRefreshSource) return;
        // Replacing a dropdown's model inside its selection notification
        // interferes with GTK while it still applies the previous selection.
        localRefreshSource = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
            localRefreshSource = 0;
            if (!tornDown) refresh(false);
            return GLib.SOURCE_REMOVE;
        });
    };

    const cancelExternalRefresh = () => {
        if (externalRefreshSource) {
            GLib.source_remove(externalRefreshSource);
            externalRefreshSource = 0;
        }
    };

    const queueExternalRefresh = () => {
        if (tornDown) return;
        if (wasMapped && !widget.get_mapped()) {
            pendingExternalRefresh = true;
            cancelExternalRefresh();
            return;
        }
        cancelExternalRefresh();
        externalRefreshSource = GLib.timeout_add(GLib.PRIORITY_DEFAULT, EXTERNAL_DEBOUNCE_MS, () => {
            externalRefreshSource = 0;
            if (tornDown) return GLib.SOURCE_REMOVE;
            if (wasMapped && !widget.get_mapped()) {
                pendingExternalRefresh = true;
                return GLib.SOURCE_REMOVE;
            }
            const recentSelfWrite = lastSelfWriteUs > 0 &&
                (GLib.get_monotonic_time() - lastSelfWriteUs) < SELF_WRITE_WINDOW_US;
            if (recentSelfWrite && catalog && appsDirsStamp() === catalog.dirStamp) {
                lastSelfWriteUs = 0;
                // Re-arm Gio.AppInfoMonitor without re-parsing every desktop file.
                try {
                    Gio.AppInfo.get_default_for_type(CATEGORIES[0][2][0], false);
                } catch { /* ignore */ }
                refresh(false);
            } else {
                lastSelfWriteUs = 0;
                refresh(true);
            }
            return GLib.SOURCE_REMOVE;
        });
    };

    const sizeGroup = new Gtk.SizeGroup({ mode: Gtk.SizeGroupMode.HORIZONTAL });
    const rows = CATEGORIES.map(([label, iconName, types], catIndex) =>
        appRow(
            catIndex,
            label,
            iconName,
            types[0],
            categoryTypeSets[catIndex],
            sizeGroup,
            applyAppIcon,
            queueLocalRefresh,
            (msg) => ctx.oops(msg),
        ));

    const mapSig = widget.connect('map', () => {
        wasMapped = true;
        if (pendingExternalRefresh) {
            pendingExternalRefresh = false;
            refresh(true);
        }
    });
    const unmapSig = widget.connect('unmap', () => {
        if (externalRefreshSource) {
            cancelExternalRefresh();
            pendingExternalRefresh = true;
        }
    });

    const monitor = Gio.AppInfoMonitor.get();
    const changed = monitor.connect('changed', queueExternalRefresh);
    const stopAccent = onAccentChange(() => {
        clearIconCache();
        catalog = null;
        queueExternalRefresh();
    });
    ctx.onTeardown(() => {
        tornDown = true;
        stopAccent();
        monitor.disconnect(changed);
        if (iconTheme && iconThemeSig) {
            iconTheme.disconnect(iconThemeSig);
            iconThemeSig = 0;
            iconTheme = null;
        }
        iconCache.clear();
        widget.disconnect(mapSig);
        widget.disconnect(unmapSig);
        if (localRefreshSource) {
            GLib.source_remove(localRefreshSource);
            localRefreshSource = 0;
        }
        cancelExternalRefresh();
        catalog = null;
        for (const { disconnect } of rows) disconnect();
    });
    refresh(true);
    box.append(group(null, rows.map(({ row: widget }) => widget)));
    box.append(dim('Manage startup apps on the Startup apps page under System. Per-app permissions are not wired up yet.'));
    return widget;
}

export default {
    id: 'apps',
    title: 'Default apps',
    icon: 'application-x-executable-symbolic',
    group: 'System',
    keywords: ['default', 'browser', 'mime', 'handler', 'open with', 'mail', 'files'],
    sections: [
        { title: "Default web browser", label: "Web", keywords: ["http", "firefox", "chrome"] },
        { title: "Default mail app", label: "Mail", keywords: ["mailto", "email"] },
        { title: "Default file manager", label: "Files", keywords: ["files", "directory"] },
        { title: "Default app for images", label: "Images", keywords: ["viewer", "photos"] },
        { title: "Default app for music", label: "Music", keywords: ["audio player"] },
        { title: "Default app for video", label: "Video", keywords: ["media player"] },
        { title: "Default PDF app", label: "PDF", keywords: ["documents"] },
    ],
    build,
};
