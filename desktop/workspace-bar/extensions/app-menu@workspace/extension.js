import { MENU_GAP, barPopover, positionAway } from '../../popover.js';
import { powerMenu } from '../../power-menu.js';
import { isClosedError } from '../../subprocess.js';

// Application Launcher, a start menu on a bar button. Four styles, chosen per
// placement:
//
//  - "kickoff" (default): the Plasma Kickoff-style panel. A category sidebar
//    (Favorites, All, then only the XDG categories that actually have apps), a
//    searchable app grid, and a bottom row of session/power actions.
//  - "tiles": a narrow rail (Settings, then Power at the bottom left), the
//    alphabetical list of every app with letter headings, and a grid of large
//    pinned tiles on the right.
//  - "centered": opens over the middle of the screen. A search field, a
//    "Pinned" grid of app icons, a "Recent files" list
//    (Gtk.RecentManager, the source the Dash uses; the section stays hidden
//    when there are none), and Settings and Power at the bottom.
//  - "columns": the user's picture and name on top, then two columns: the pinned
//    apps with a button for the full list and a search field, and beside them the
//    user's folders, Settings and Search. Log out and Shut down are at the bottom.
//
// Restart, Shut down and Log out confirm on the secure system modal, and so does Sleep
// while an app blocks it. A note in the menu names that app before the click. The same
// flow as system-control, see power-menu.js.
//
// Per-placement settings (items[].settings):
//   { "style": "kickoff" | "tiles" | "centered" | "columns",
//     "favorites": ["firefox", "org.gnome.Nautilus"],  // desktop ids, no .desktop
//     "icon": "workspace-logo-symbolic",               // the button's theme icon
//     "label": "Start",  // a word next to the icon (default none; bars on a side edge hide it)
//     "search": true }   // a search field next to the button (default false)
// With no favorites configured, a small set of well-known installed apps is
// detected so the default view is never empty.
//
// Launching inherits the bar's environment, so apps open INSIDE the shell.

import { desktopAppIcon, onAccentChange } from '../../../workspace-theme/accent-icons.js';
import { holdClicks } from '../../../workspace-theme/clicks.js';
import { recentFiles as readRecentFiles } from '../../../workspace-theme/privacy.js';
import { rankApps } from '../../../workspace-launcher/app-search.js';
import { searchFieldsOfInfo } from '../../../workspace-launcher/apps.js';
import { imagePixels } from '../../../workspace-settings/lib/image.js';

const CATEGORIES = [
    // [sidebar label, icon, XDG category matchers]
    ['Development', 'applications-engineering-symbolic', ['Development']],
    ['Education', 'applications-science-symbolic', ['Education']],
    ['Games', 'applications-games-symbolic', ['Game']],
    ['Graphics', 'applications-graphics-symbolic', ['Graphics']],
    ['Internet', 'network-workgroup-symbolic', ['Network']],
    ['Multimedia', 'applications-multimedia-symbolic', ['AudioVideo', 'Audio', 'Video']],
    ['Office', 'x-office-document-symbolic', ['Office']],
    ['Science and math', 'accessories-calculator-symbolic', ['Science', 'Math']],
    ['Settings', 'preferences-system-symbolic', ['Settings']],
    ['System', 'computer-symbolic', ['System']],
    ['Utilities', 'applications-utilities-symbolic', ['Utility']],
];

const DEFAULT_FAVORITE_IDS = [
    'firefox', 'org.mozilla.firefox', 'chromium', 'google-chrome',
    'org.gnome.Nautilus', 'org.kde.dolphin', 'thunar',
    'org.gnome.Console', 'org.gnome.Terminal', 'org.kde.konsole', 'kitty', 'alacritty', 'foot',
    'org.gnome.TextEditor', 'org.kde.kate', 'code', 'codium',
];

const STYLES = ['kickoff', 'tiles', 'centered', 'columns'];
// A theme icon name, nothing that could be read as a path.
const ICON_NAME = /^[A-Za-z0-9_.-]{1,80}$/;
// Most results the taskbar search field lists.
const SEARCH_RESULTS = 8;
const LABEL_CHARS = 16;
// The user's picture: drawn at FACE px, kept at twice that for a scaled screen.
const FACE = 48;
const FACE_MAX_BYTES = 1024 * 1024;

// The user's folders in the "columns" style: [label, icon, Gio user directory].
const FOLDERS = [
    ['Documents', 'folder-documents-symbolic', 'DOCUMENTS'],
    ['Pictures', 'folder-pictures-symbolic', 'PICTURES'],
    ['Music', 'folder-music-symbolic', 'MUSIC'],
    ['Downloads', 'folder-download-symbolic', 'DOWNLOAD'],
];

/** The word next to the button's icon: one short line, or '' for none. */
export function buttonLabel(raw) {
    if (typeof raw !== 'string') return '';
    return [...raw.replace(/[\u0000-\u001f\u007f]/g, ' ').trim()].slice(0, LABEL_CHARS).join('');
}

/**
 * The folders to list, the home folder first. `pathOf(name)` is the path of an XDG
 * user directory or null. A directory turned off in user-dirs.dirs points at the
 * home folder, and two may share a path: each path is listed once.
 */
export function folderList(home, pathOf) {
    const seen = new Set([home]);
    const list = [{ label: 'Home', icon: 'user-home-symbolic', path: home }];
    for (const [label, icon, name] of FOLDERS) {
        const path = pathOf(name);
        if (!path || seen.has(path)) continue;
        seen.add(path);
        list.push({ label, icon, path });
    }
    return list;
}

// Search order: the shell's app search (workspace-launcher/app-search.js), the same
// rules as the overview, the launcher and the app grid. Apps carry their
// search fields in `search`.
export function rankMatches(apps, query, limit = Infinity) {
    return rankApps(apps, `${query}`, { limit });
}

// The heading letter an app files under in the "tiles" list: A to Z (an
// accented letter files under its base letter), or "#" for anything else.
// The test is on the whole uppercased string: "ß" uppercases to "SS", which is
// not one letter.
export function headingOf(name) {
    const c = `${name}`.trim().normalize('NFD').charAt(0).toUpperCase();
    return /^[A-Z]$/.test(c) ? c : '#';
}

// The "tiles" list rows: apps grouped under their heading letter, "#" first
// and then A to Z, keeping the given order inside each group. The locale sort
// puts "Ångström" after "Zulu" in some locales, so grouping by the sorted
// order alone would give two A sections.
export function groupByHeading(apps) {
    const groups = new Map();
    for (const a of apps) {
        const h = headingOf(a.name);
        if (!groups.has(h)) groups.set(h, []);
        groups.get(h).push(a);
    }
    // "#" sorts before "A" in plain code unit order.
    const keys = [...groups.keys()].sort();
    const rows = [];
    for (const k of keys) {
        rows.push({ letter: k });
        for (const a of groups.get(k)) rows.push({ app: a });
    }
    return rows;
}

export function enable(ctx) {
    const { Gtk, Gio, GLib, Gdk } = ctx;
    const style = STYLES.includes(ctx.settings?.style) ? ctx.settings.style : 'kickoff';
    const iconName = typeof ctx.settings?.icon === 'string' && ICON_NAME.test(ctx.settings.icon)
        ? ctx.settings.icon
        : 'workspace-logo-symbolic';
    const withSearch = ctx.settings?.search === true;
    const word = buttonLabel(ctx.settings?.label);

    // One-time CSS (display-guarded: module state resets on reload).
    const display = Gdk.Display.get_default();
    if (display) {
        // ONE provider per display, but the TEXT reloads on every enable — a
        // hot-reloaded extension must be able to update its own styling
        // (EXTENSIONS.md#hot-reload), not serve the old sheet until restart.
        let provider = display._workspaceAppMenuCssProvider;
        if (!provider) {
            // Square corners where the menu sits on the bar, in every theme.
            const corners = new Gtk.CssProvider();
            corners.load_from_string(
                '.start-on-bottom > contents, .start-on-bottom .start-footer { border-bottom-left-radius: 0; border-bottom-right-radius: 0; }' +
                '.start-on-top > contents, .start-on-top .start-header { border-top-left-radius: 0; border-top-right-radius: 0; }');
            Gtk.StyleContext.add_provider_for_display(display, corners, Gtk.STYLE_PROVIDER_PRIORITY_USER + 1);
            provider = new Gtk.CssProvider();
            display._workspaceAppMenuCssProvider = provider;
            Gtk.StyleContext.add_provider_for_display(display, provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
        provider.load_from_string(
            '.kickoff-sidebar { background: rgba(255,255,255,0.04); border-radius: 10px; padding: 4px; }' +
            '.kickoff-sidebar row { border-radius: 8px; padding: 7px 10px; }' +
            '.kickoff-sidebar row:selected { background: alpha(currentColor, 0.14); color: inherit; }' +
            '.kickoff-app { border-radius: 10px; padding: 8px 4px; background: transparent; border: none; }' +
            '.kickoff-app:hover { background: alpha(currentColor, 0.08); }' +
            '.kickoff-app label { font-size: 0.85em; }' +
            '.kickoff-power { border-radius: 8px; }' +
            // "tiles": flat and square, the rail and the list share the panel.
            '.start-rail { padding: 2px; }' +
            '.start-rail button { border-radius: 0; padding: 8px; }' +
            // A ListView paints the GTK theme's view background; the panel's shows instead.
            '.start-list, .start-list row { background: transparent; color: inherit; }' +
            '.start-list row { border-radius: 0; padding: 5px 8px; }' +
            '.start-list row:hover { background: alpha(currentColor, 0.08); }' +
            '.start-list .start-letter { font-weight: 700; padding: 8px 8px 2px 8px; opacity: 0.8; }' +
            '.start-tile { border-radius: 0; padding: 6px; min-width: 96px; min-height: 96px; background: alpha(currentColor, 0.10); }' +
            '.start-tile:hover { background: alpha(currentColor, 0.18); }' +
            '.start-tile label { font-size: 0.85em; }' +
            // "centered": rounded cells, quiet section headings.
            '.start-heading { font-weight: 700; margin: 4px 6px 0 6px; }' +
            '.start-cell { border-radius: 8px; padding: 8px 4px; background: transparent; }' +
            '.start-cell:hover { background: alpha(currentColor, 0.08); }' +
            '.start-cell label { font-size: 0.82em; }' +
            '.start-recent { border-radius: 8px; padding: 6px 8px; }' +
            '.start-recent:hover { background: alpha(currentColor, 0.08); }' +
            '.start-footer button { border-radius: 8px; padding: 6px 10px; }' +
            // "columns": the folders sit on a quiet panel beside the apps.
            '.start-header { padding: 2px 4px 10px 4px; }' +
            '.start-user { font-weight: 700; font-size: 1.2em; }' +
            '.start-face { border-radius: 8px; }' +
            '.start-apps { padding-right: 8px; }' +
            '.start-places { background: alpha(currentColor, 0.06); border-radius: 10px; padding: 8px; }' +
            '.start-app { border-radius: 8px; padding: 6px 8px; }' +
            '.start-app:hover { background: alpha(currentColor, 0.08); }' +
            '.start-columns .start-footer { padding-top: 10px; }' +
            '.start-word { font-weight: 700; }' +
            '.start-columns scrollbar, .start-columns scrollbar trough { background: transparent; border: none; }' +
            // The taskbar search field: a button drawn like an entry.
            '.bar-surface button.start-search-field { background: alpha(currentColor, 0.10); border-radius: 0; padding: 4px 10px; }' +
            '.bar-surface button.start-search-field:hover { background: alpha(currentColor, 0.16); }' +
            '.start-search row { border-radius: 6px; padding: 6px 8px; }');
    }

    const btn = new Gtk.Button({ halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER });
    const img = Gtk.Image.new_from_icon_name(iconName);
    // The menu hangs under the button, so the word has a class of its own.
    const wordLabel = new Gtk.Label({ label: word });
    wordLabel.add_css_class('start-word');
    if (word) {
        const both = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER });
        both.append(img);
        both.append(wordLabel);
        btn.set_child(both);
    } else {
        btn.set_child(img);
    }
    const size = () => {
        const side = Math.max(20, (ctx.barSize > 0 ? ctx.barSize : 46) - 6);
        // A bar on a side edge has no room for a word.
        const worded = word !== '' && ctx.barEdge !== 'left' && ctx.barEdge !== 'right';
        img.set_pixel_size(Math.max(16, side - (worded ? 14 : 12)));
        wordLabel.set_visible(worded);
        btn.set_valign(worded ? Gtk.Align.FILL : Gtk.Align.CENTER);
        if (worded) btn.add_css_class('start-labelled');
        else btn.remove_css_class('start-labelled');
        btn.set_size_request(side, side);
    };
    size();
    ctx.onBarChanged(() => size());
    btn.add_css_class('flat');
    btn.add_css_class('taskbar-item');
    btn.add_css_class('start-button');
    btn.set_tooltip_text('Applications');
    btn.update_property([Gtk.AccessibleProperty.LABEL], [word || 'Applications']);

    // ---- app inventory (rebuilt each open — installs are rare, opens are cheap) ----
    let apps = []; // { info, name, lower, categories }
    const rescan = () => {
        apps = [];
        for (const info of Gio.AppInfo.get_all()) {
            try {
                if (!info.should_show()) continue;
                const name = info.get_display_name() || info.get_name() || '';
                if (!name) continue;
                const cats = (info.get_categories?.() || '').split(';').filter(Boolean);
                let fields = null;
                apps.push({
                    info,
                    name,
                    // Built on the first search, not on every open.
                    get search() {
                        fields ??= searchFieldsOfInfo(info);
                        return fields;
                    },
                    categories: cats,
                });
            } catch (e) { /* one broken .desktop must not empty the menu */ }
        }
        apps.sort((a, b) => a.name.localeCompare(b.name));
    };

    const favoriteIds = () => {
        const conf = Array.isArray(ctx.settings?.favorites) ? ctx.settings.favorites : null;
        const ids = (conf && conf.length ? conf : DEFAULT_FAVORITE_IDS).map((s) => `${s}`);
        const have = new Set();
        const out = [];
        for (const id of ids) {
            const norm = id.endsWith('.desktop') ? id.slice(0, -8) : id;
            if (have.has(norm)) continue;
            have.add(norm);
            if (apps.some((a) => a.info.get_id() === `${norm}.desktop`)) out.push(`${norm}.desktop`);
        }
        return out;
    };

    // ---- shared actions ------------------------------------------------------------
    const launch = (a, popover) => {
        popover?.popdown();
        try {
            ctx.launchApp(a.info); // on the Core, in app.slice, see ctx.launchApp
        } catch (e) {
            ctx.logError(e, `app-menu: launch failed for ${a.name}`);
        }
    };
    const favoriteApps = () => favoriteIds()
        .map((id) => apps.find((a) => a.info.get_id() === id))
        .filter(Boolean);
    let openIcons = [];
    let stopAccent = null;
    const liveLists = new Set();
    const setAppImage = (icon, info) => {
        const gicon = desktopAppIcon(info);
        if (gicon) icon.set_from_gicon(gicon);
        else icon.set_from_icon_name('application-x-executable');
    };
    const appIconOf = (a, size) => {
        const icon = new Gtk.Image({ pixel_size: size });
        setAppImage(icon, a.info);
        if (openIcons.length > 256) openIcons = openIcons.filter(({ icon: img }) => iconAttached(img));
        openIcons.push({ icon, info: a.info });
        return icon;
    };
    // Cells rebuilt at every open connect with plain widget.connect, never
    // ctx.connect: the host keeps every ctx handler (and so its widget) until the
    // extension unloads, which would keep each open's cells alive for good. A
    // plain handler goes with its widget, and launch() catches its own errors.
    const clear = (w) => {
        openIcons = openIcons.filter(({ icon }) => !icon.is_ancestor(w));
        for (let c = w.get_first_child(); c; c = w.get_first_child()) w.remove(c);
    };

    const powers = powerMenu(ctx);
    // For a note under entries that sit at the right.
    const underEnd = { halign: Gtk.Align.END, xalign: 1, justify: Gtk.Justification.RIGHT };
    // [label, icon, id in power-menu.js]
    const POWER = [
        ['Sleep', 'weather-clear-night-symbolic', 'suspend'],
        ['Restart', 'view-refresh-symbolic', 'restart'],
        ['Shut down', 'system-shutdown-symbolic', 'power-off'],
    ];
    const confirmThen = (label, body, run) => {
        try {
            ctx.core.ConfirmRemote(label, body, (decision, err) => {
                if (err) {
                    if (!isClosedError(ctx, err)) ctx.logError(err, `app-menu: Confirm(${label}) failed`);
                    return;
                }
                const choice = Array.isArray(decision) ? decision[0] : decision;
                if (choice === 'confirm') run();
            });
        } catch (e) {
            ctx.logError(e, `app-menu: Confirm(${label}) threw`);
        }
    };
    const logOut = () => confirmThen('Log out', 'End your session and return to the login screen.', () => {
        // The Core ends before it can answer, so a closed connection is the success.
        ctx.core.QuitRemote((_r, err) => {
            if (err && !isClosedError(ctx, err)) ctx.logError(err, 'app-menu: Quit failed');
        });
    });
    // The settings app, spawned the way system-control's gear does it.
    const openSettings = () => {
        try {
            const shellRoot = GLib.getenv('WORKSPACE_ROOT');
            const selfDir = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
            const script = shellRoot
                ? GLib.build_filenamev([shellRoot, 'workspace-settings', 'run-settings.sh'])
                : GLib.build_filenamev([selfDir, '..', '..', '..', 'workspace-settings', 'run-settings.sh']);
            ctx.spawnDetached([script], 'settings',
                [`CORE_WAYLAND_DISPLAY=${GLib.getenv('WAYLAND_DISPLAY') || 'wayland-1'}`]);
        } catch (e) {
            ctx.logError(e, 'app-menu: could not open settings');
        }
    };
    const iconButton = (icon, label, onClick, withLabel = false) => {
        const b = new Gtk.Button();
        b.add_css_class('flat');
        const h = new Gtk.Box({ spacing: 8 });
        h.append(new Gtk.Image({ icon_name: icon, pixel_size: 16 }));
        if (withLabel) h.append(new Gtk.Label({ label, xalign: 0 }));
        b.set_child(h);
        b.set_tooltip_text(label);
        b.update_property([Gtk.AccessibleProperty.LABEL], [label]);
        ctx.connect(b, 'clicked', onClick);
        return b;
    };

    // ---- panel ---------------------------------------------------------------------
    // The columns menu sits on a bar that runs along the whole top or bottom edge.
    const onBar = () => style === 'columns' && ctx.barFill === true && ['top', 'bottom'].includes(ctx.barEdge)
        && Object.values(ctx.barMargin ?? {}).every((m) => !m);
    const pop = barPopover(Gtk, { gap: () => (onBar() ? 0 : MENU_GAP) });
    pop.add_css_class('workspace-menu');
    pop.add_css_class(`start-${style}`);
    pop.set_parent(btn);

    // Each style builds its panel once and returns { child, onOpen, focus }:
    // onOpen refills it from the fresh app inventory right before it shows.
    const buildKickoff = () => {
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
        v.set_size_request(560, 500);

        const search = new Gtk.SearchEntry({ placeholder_text: 'Search…' });
        v.append(search);

        const body = new Gtk.Box({ spacing: 10, vexpand: true });
        const sidebar = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.SINGLE, valign: Gtk.Align.FILL });
        sidebar.add_css_class('kickoff-sidebar');
        holdClicks(Gtk, sidebar);
        const sideScroll = new Gtk.ScrolledWindow({ propagate_natural_width: true });
        sideScroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
        sideScroll.set_child(sidebar);
        body.append(sideScroll);

        const flow = new Gtk.FlowBox({
            valign: Gtk.Align.START,
            max_children_per_line: 4,
            min_children_per_line: 4,
            selection_mode: Gtk.SelectionMode.NONE,
            homogeneous: true,
            column_spacing: 4,
            row_spacing: 4,
        });
        const appScroll = new Gtk.ScrolledWindow({ hexpand: true, vexpand: true });
        appScroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
        appScroll.set_child(flow);
        body.append(appScroll);
        v.append(body);

        // Sidebar rows: [label, icon, filter(app) | null]; null = favorites.
        const rows = [];
        const addRow = (label, icon, filter) => {
            const row = new Gtk.ListBoxRow();
            const h = new Gtk.Box({ spacing: 8 });
            h.append(new Gtk.Image({ icon_name: icon, pixel_size: 16 }));
            h.append(new Gtk.Label({ label, xalign: 0 }));
            row.set_child(h);
            row._filter = filter;
            sidebar.append(row);
            rows.push(row);
        };

        const rebuildSidebar = () => {
            for (const r of rows) sidebar.remove(r);
            rows.length = 0;
            addRow('Favorites', 'starred-symbolic', null);
            addRow('All applications', 'view-grid-symbolic', () => true);
            for (const [label, icon, matchers] of CATEGORIES) {
                if (!apps.some((a) => matchers.some((m) => a.categories.includes(m)))) continue;
                addRow(label, icon, (a) => matchers.some((m) => a.categories.includes(m)));
            }
            sidebar.select_row(rows[0]);
        };

        const appCell = (a) => {
            const cell = new Gtk.Button();
            cell.add_css_class('kickoff-app');
            const cv = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4 });
            cv.append(appIconOf(a, 40));
            const lab = new Gtk.Label({
                label: a.name, wrap: true, max_width_chars: 12, justify: Gtk.Justification.CENTER,
            });
            lab.set_wrap_mode?.(2);
            lab.set_ellipsize?.(3);
            lab.set_lines?.(2);
            cv.append(lab);
            cell.set_child(cv);
            cell.set_tooltip_text(a.info.get_description() || a.name);
            cell.connect('clicked', () => launch(a, pop)); // see clear()
            return cell;
        };

        const showApps = (list) => {
            clear(flow);
            for (const a of list.slice(0, 120)) flow.append(appCell(a));
            if (!list.length) {
                const empty = new Gtk.Label({ label: 'No applications', margin_top: 24 });
                empty.add_css_class('dim-label');
                flow.append(empty);
            }
        };

        const currentList = () => {
            const q = search.get_text().trim();
            if (q) return rankMatches(apps, q);
            const row = sidebar.get_selected_row();
            if (!row || row._filter === null) return favoriteApps();
            return apps.filter(row._filter);
        };

        ctx.connect(sidebar, 'row-selected', () => {
            if (search.get_text()) {
                // Picking a category clears an active search (the search view
                // otherwise hides what the click asked for).
                search.set_text('');
            }
            showApps(currentList());
        });
        ctx.connect(search, 'search-changed', () => showApps(currentList()));
        ctx.connect(search, 'stop-search', () => pop.popdown());
        // search-changed lags the text by GTK's search delay. Enter fills the
        // grid now, so it launches what is shown.
        ctx.connect(search, 'activate', () => {
            const list = currentList();
            showApps(list);
            if (list.length) launch(list[0], pop);
        });

        // ---- bottom: session/power row (system-control's confirm flow) -------------
        const powerRow = new Gtk.Box({ spacing: 6 });
        for (const [label, icon, id] of POWER) {
            const b = powers.button(id, new Gtk.Button());
            b.add_css_class('flat');
            b.add_css_class('kickoff-power');
            const h = new Gtk.Box({ spacing: 6 });
            h.append(new Gtk.Image({ icon_name: icon, pixel_size: 14 }));
            h.append(new Gtk.Label({ label }));
            b.set_child(h);
            ctx.connect(b, 'clicked', () => {
                pop.popdown();
                powers.run(id, label);
            });
            powerRow.append(b);
        }
        powerRow.set_halign(Gtk.Align.END);
        v.append(powerRow);
        v.append(powers.note(undefined, underEnd));

        return {
            child: v,
            focus: search,
            onOpen: () => {
                rebuildSidebar();
                search.set_text('');
                showApps(currentList());
            },
            onClosed: () => clear(flow),
        };
    };

    const powerButton = ([label, icon, id]) => powers.button(id, iconButton(icon, label, () => {
        pop.popdown();
        powers.run(id, label);
    }, true));

    // The power choices, hidden until the Power button opens them inline. A
    // nested popover would need a popup on a popup; an inline row needs nothing.
    const powerChoices = (orientation) => {
        const box = new Gtk.Box({ orientation, spacing: 2, visible: false });
        for (const entry of POWER) box.append(powerButton(entry));
        return box;
    };

    // Every app, A to Z under letter headings, or the matches of a search.
    const appList = (scrolling = {}) => {
        // A ListView recycles its rows: only the ones on screen exist, so a few
        // hundred installed apps cost a screenful of rows and icons, not all of them.
        // `rows` holds what each position shows; the model carries only indices.
        let rows = []; // { letter } or { app }
        const boundItems = new Map();
        const model = new Gtk.StringList();
        const factory = new Gtk.SignalListItemFactory();
        ctx.connect(factory, 'setup', (_f, item) => {
            const rh = new Gtk.Box({ spacing: 10 });
            rh.append(new Gtk.Image({ pixel_size: 24 }));
            rh.append(new Gtk.Label({ xalign: 0, ellipsize: 3, hexpand: true }));
            item.set_child(rh);
        });
        ctx.connect(factory, 'bind', (_f, item) => {
            const entry = rows[Number(item.get_item()?.get_string())];
            const rh = item.get_child();
            const icon = rh?.get_first_child();
            const label = icon?.get_next_sibling();
            if (!entry || !label) return;
            item.set_activatable(!!entry.app);
            icon.set_visible(!!entry.app);
            if (entry.app) {
                setAppImage(icon, entry.app.info);
                boundItems.set(item, { icon, info: entry.app.info });
                label.set_label(entry.app.name);
                label.remove_css_class('start-letter');
                rh.set_tooltip_text(entry.app.info.get_description() || entry.app.name);
            } else {
                boundItems.delete(item);
                label.set_label(entry.letter);
                label.add_css_class('start-letter');
                rh.set_tooltip_text(null);
            }
        });
        ctx.connect(factory, 'unbind', (_f, item) => {
            boundItems.delete(item);
        });
        const refreshIcons = () => {
            for (const { icon, info } of boundItems.values()) setAppImage(icon, info);
        };
        liveLists.add(refreshIcons);
        ctx.onCleanup(() => {
            boundItems.clear();
            liveLists.delete(refreshIcons);
        });
        const list = new Gtk.ListView({
            model: new Gtk.NoSelection({ model }),
            factory,
            single_click_activate: true,
        });
        list.add_css_class('start-list');
        holdClicks(Gtk, list);
        const scroll = new Gtk.ScrolledWindow({ vexpand: true, ...scrolling });
        scroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
        scroll.set_child(list);
        const empty = new Gtk.Label({ label: 'No apps', margin_top: 24, visible: false, vexpand: true, valign: Gtk.Align.START });
        empty.add_css_class('dim-label');
        const widget = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        widget.append(empty);
        widget.append(scroll);
        const setRows = (next) => {
            rows = next;
            model.splice(0, model.get_n_items(), next.map((_r, i) => `${i}`));
        };
        ctx.connect(list, 'activate', (_l, pos) => {
            const entry = rows[pos];
            if (entry?.app) launch(entry.app, pop);
        });
        return {
            widget,
            // Search results keep their rank order and get no headings.
            show: (query) => {
                const shown = query ? rankMatches(apps, query) : apps;
                setRows(query ? shown.map((a) => ({ app: a })) : groupByHeading(shown));
                empty.set_visible(!shown.length);
                scroll.set_visible(shown.length > 0);
            },
            toTop: () => scroll.get_vadjustment().set_value(0),
            launchFirst: () => {
                const first = rows.find((r) => r.app)?.app;
                if (first) launch(first, pop);
            },
            clear: () => {
                boundItems.clear();
                setRows([]);
            },
        };
    };

    const buildTiles = () => {
        // The note is there before Power opens the choices, so opening them moves nothing.
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
        const h = new Gtk.Box({ spacing: 8 });
        h.set_size_request(640, 520);

        // Left rail: Settings, then Power at the bottom left.
        const rail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        rail.add_css_class('start-rail');
        rail.append(new Gtk.Box({ vexpand: true }));
        const power = powerChoices(Gtk.Orientation.VERTICAL);
        rail.append(power);
        rail.append(iconButton('preferences-system-symbolic', 'Settings', () => {
            pop.popdown();
            openSettings();
        }));
        rail.append(iconButton('system-shutdown-symbolic', 'Power', () => power.set_visible(!power.get_visible())));
        h.append(rail);

        // Middle: every app, A to Z under letter headings; typing filters it.
        const listCol = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
        listCol.set_size_request(250, -1);
        const search = new Gtk.SearchEntry({ placeholder_text: 'Search apps' });
        listCol.append(search);
        const list = appList();
        listCol.append(list.widget);
        h.append(listCol);

        // Right: the pinned tiles.
        const tileCol = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8, hexpand: true });
        const heading = new Gtk.Label({ label: 'Pinned', xalign: 0 });
        heading.add_css_class('start-heading');
        tileCol.append(heading);
        const tiles = new Gtk.FlowBox({
            valign: Gtk.Align.START,
            max_children_per_line: 3,
            min_children_per_line: 3,
            selection_mode: Gtk.SelectionMode.NONE,
            homogeneous: true,
            column_spacing: 4,
            row_spacing: 4,
        });
        const tileScroll = new Gtk.ScrolledWindow({ vexpand: true });
        tileScroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
        tileScroll.set_child(tiles);
        tileCol.append(tileScroll);
        h.append(tileCol);

        const query = () => search.get_text().trim();
        ctx.connect(search, 'search-changed', () => list.show(query()));
        // Escape in the focused entry reaches GtkSearchEntry first.
        ctx.connect(search, 'stop-search', () => pop.popdown());
        // search-changed lags the text by GTK's search delay. Enter fills the
        // list now and launches its first app, so it launches what the list shows.
        ctx.connect(search, 'activate', () => {
            if (!query()) return;
            list.show(query());
            list.launchFirst();
        });

        const fillTiles = () => {
            clear(tiles);
            for (const a of favoriteApps()) {
                const tile = new Gtk.Button();
                tile.add_css_class('start-tile');
                const tv = new Gtk.Box({
                    orientation: Gtk.Orientation.VERTICAL, spacing: 6, valign: Gtk.Align.CENTER,
                });
                tv.append(appIconOf(a, 36));
                const lab = new Gtk.Label({ label: a.name, max_width_chars: 11, ellipsize: 3 });
                tv.append(lab);
                tile.set_child(tv);
                tile.set_tooltip_text(a.name);
                tile.connect('clicked', () => launch(a, pop));
                tiles.append(tile);
            }
        };

        v.append(h);
        v.append(powers.note());

        return {
            child: v,
            focus: search,
            onOpen: () => {
                power.set_visible(false);
                search.set_text('');
                list.show('');
                fillTiles();
                list.toTop();
            },
            onClosed: () => {
                list.clear();
                clear(tiles);
            },
        };
    };

    // Recently used files, newest first, the Dash's source. Existence is checked
    // later off the main loop (fillRecent) so a hung network mount cannot stall
    // the bar.
    const recentFiles = (limit) => readRecentFiles(Gtk, { limit });

    const buildCentered = () => {
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
        v.set_size_request(600, -1);
        const search = new Gtk.SearchEntry({ placeholder_text: 'Search apps' });
        v.append(search);

        const pinnedHead = new Gtk.Label({ label: 'Pinned', xalign: 0 });
        pinnedHead.add_css_class('start-heading');
        v.append(pinnedHead);
        const grid = new Gtk.FlowBox({
            valign: Gtk.Align.START,
            max_children_per_line: 6,
            min_children_per_line: 6,
            selection_mode: Gtk.SelectionMode.NONE,
            homogeneous: true,
            column_spacing: 2,
            row_spacing: 2,
        });
        grid.set_size_request(-1, 190);
        v.append(grid);

        const recentHead = new Gtk.Label({ label: 'Recent files', xalign: 0 });
        recentHead.add_css_class('start-heading');
        v.append(recentHead);
        const recent = new Gtk.FlowBox({
            valign: Gtk.Align.START,
            max_children_per_line: 2,
            min_children_per_line: 2,
            selection_mode: Gtk.SelectionMode.NONE,
            homogeneous: true,
            column_spacing: 4,
            row_spacing: 2,
        });
        v.append(recent);

        v.append(new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL }));
        const footer = new Gtk.Box({ spacing: 4 });
        footer.add_css_class('start-footer');
        footer.append(new Gtk.Box({ hexpand: true }));
        const power = powerChoices(Gtk.Orientation.HORIZONTAL);
        footer.append(power);
        footer.append(iconButton('preferences-system-symbolic', 'Settings', () => {
            pop.popdown();
            openSettings();
        }));
        footer.append(iconButton('system-shutdown-symbolic', 'Power', () => power.set_visible(!power.get_visible())));
        v.append(footer);
        v.append(powers.note(undefined, underEnd));

        const cell = (a) => {
            const b = new Gtk.Button();
            b.add_css_class('start-cell');
            const cv = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
            cv.append(appIconOf(a, 32));
            cv.append(new Gtk.Label({ label: a.name, max_width_chars: 10, ellipsize: 3 }));
            b.set_child(cv);
            b.set_tooltip_text(a.info.get_description() || a.name);
            b.connect('clicked', () => launch(a, pop));
            return b;
        };
        // "Recent files" shows only while there are recent files and no search.
        const syncRecentHeading = () => {
            const showRecent = !search.get_text().trim() && recent.get_first_child() !== null;
            recentHead.set_visible(showRecent);
            recent.set_visible(showRecent);
        };
        // The apps the grid shows, in order.
        let gridShown = [];
        const fillGrid = () => {
            clear(grid);
            const q = search.get_text().trim();
            pinnedHead.set_label(q ? 'Results' : 'Pinned');
            const shown = q ? rankMatches(apps, q, 18) : favoriteApps().slice(0, 18);
            gridShown = shown;
            for (const a of shown) grid.append(cell(a));
            if (!shown.length) {
                const empty = new Gtk.Label({ label: q ? 'No apps' : 'No pinned apps', margin_top: 24 });
                empty.add_css_class('dim-label');
                grid.append(empty);
            }
            syncRecentHeading();
        };
        // At most RECENT_SHOWN entries, from at most RECENT_CHECKED candidates,
        // checked one at a time with an async stat in GIO's worker threads. Each
        // open cancels the previous check; a closed menu or a hot reload cancels it.
        // A stat on a hung network mount can block its worker for minutes and
        // ignores the cancellable, so each check also has a deadline: past it the
        // file is skipped, and the late answer is dropped.
        const RECENT_SHOWN = 6;
        const RECENT_CHECKED = 18;
        const RECENT_DEADLINE_MS = 2000;
        let recentCancel = null;
        let recentTimer = 0;
        const stopRecent = () => {
            recentCancel?.cancel();
            recentCancel = null;
            if (recentTimer) ctx.timeoutRemove(recentTimer);
            recentTimer = 0;
        };
        ctx.onCleanup(stopRecent);
        // URIs whose existence check has not answered yet, across opens. A check
        // stuck on a hung mount keeps its GIO worker even after its deadline, so
        // the same URI is not checked again until that one returns.
        const pendingChecks = new Set();
        const fillRecent = () => {
            stopRecent();
            clear(recent);
            const cancel = new Gio.Cancellable();
            recentCancel = cancel;
            const queue = recentFiles(RECENT_CHECKED);
            let shown = 0;
            const next = () => {
                if (cancel.is_cancelled() || shown >= RECENT_SHOWN || !queue.length) return;
                const f = queue.shift();
                // Only local files can be checked; anything else is shown as is,
                // which is what RecentInfo.exists() did for them too. GIO compares
                // the scheme without case, so "FILE:///x" and "file:/x" are local.
                const file = Gio.File.new_for_uri(f.uri);
                if (!file.has_uri_scheme('file')) {
                    addRecent(f);
                    next();
                    return;
                }
                if (pendingChecks.has(f.uri)) {
                    next(); // still stuck from an earlier open: skip it
                    return;
                }
                pendingChecks.add(f.uri);
                // The first of the answer and the deadline settles the check; the
                // other one does nothing. A cancelled run returns before touching
                // the timer: stopRecent removed it, and the id may belong to the
                // next run by now.
                let settled = false;
                const settle = (ok) => {
                    if (settled) return;
                    settled = true;
                    if (cancel.is_cancelled()) return;
                    // Only one check runs at a time, so the pending timer is this one's.
                    if (recentTimer) ctx.timeoutRemove(recentTimer);
                    recentTimer = 0;
                    if (ok) addRecent(f);
                    next();
                };
                recentTimer = ctx.timeoutAdd(RECENT_DEADLINE_MS, () => {
                    recentTimer = 0;
                    settle(false); // the host guards timer callbacks
                    return GLib.SOURCE_REMOVE;
                });
                file.query_info_async('standard::type', Gio.FileQueryInfoFlags.NONE,
                    GLib.PRIORITY_LOW, cancel, (src, res) => {
                        pendingChecks.delete(f.uri);
                        // Runs from the main loop outside any guard: nothing may throw out.
                        try {
                            let ok = false;
                            try {
                                src.query_info_finish(res);
                                ok = true;
                            } catch (e) {
                                ok = false; // gone, unreadable, or cancelled
                            }
                            settle(ok);
                        } catch (e) {
                            ctx.logError(e, 'app-menu: recent files');
                        }
                    });
            };
            const addRecent = (f) => {
                if (cancel.is_cancelled()) return;
                shown++;
                const b = new Gtk.Button();
                b.add_css_class('flat');
                b.add_css_class('start-recent');
                const rh = new Gtk.Box({ spacing: 10 });
                const icon = new Gtk.Image({ pixel_size: 28 });
                try {
                    icon.set_from_gicon(Gio.content_type_get_icon(f.mime || 'application/octet-stream'));
                } catch (e) {
                    icon.set_from_icon_name('text-x-generic');
                }
                rh.append(icon);
                const lines = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
                lines.append(new Gtk.Label({ label: f.name, xalign: 0, max_width_chars: 26, ellipsize: 3 }));
                if (f.when > 0) {
                    const when = GLib.DateTime.new_from_unix_local(f.when)?.format('%e %b %H:%M') || '';
                    const sub = new Gtk.Label({ label: when.trim(), xalign: 0 });
                    sub.add_css_class('dim-label');
                    sub.add_css_class('caption');
                    lines.append(sub);
                }
                rh.append(lines);
                b.set_child(rh);
                b.set_tooltip_text(f.name);
                b.connect('clicked', () => {
                    pop.popdown();
                    try {
                        // The entry's MIME type spares the launcher a
                        // synchronous file query (a hung mount would freeze the bar).
                        ctx.openUri(f.uri, { contentType: f.mime || null });
                    } catch (e) {
                        ctx.logError(e, 'app-menu: could not open a recent file');
                    }
                });
                recent.append(b);
                syncRecentHeading();
            };
            next();
        };
        ctx.connect(search, 'search-changed', fillGrid);
        ctx.connect(search, 'stop-search', () => pop.popdown());
        // search-changed lags the text by GTK's search delay. Enter fills the
        // grid now and launches its first cell, so it launches what is shown.
        ctx.connect(search, 'activate', () => {
            if (!search.get_text().trim()) return;
            fillGrid();
            const first = gridShown[0];
            if (first) launch(first, pop);
        });

        return {
            child: v,
            focus: search,
            onOpen: () => {
                power.set_visible(false);
                search.set_text('');
                fillRecent();
                fillGrid();
            },
            onClosed: () => {
                stopRecent();
                gridShown = [];
                clear(grid);
                clear(recent);
            },
        };
    };

    // The user's picture, from the files the lock screen reads. A separate process
    // decodes it, so a broken picture cannot harm the bar. The menu keeps it until the file changes.
    const faceCancel = new Gio.Cancellable();
    ctx.onCleanup(() => faceCancel.cancel());
    const facePaths = [
        `/var/lib/AccountsService/icons/${GLib.get_user_name()}`,
        GLib.build_filenamev([GLib.get_home_dir(), '.face']),
    ];
    let faceShown = '';
    const loadFace = (image, paths = facePaths) => {
        if (!paths.length) {
            faceShown = '';
            image.set_from_icon_name('avatar-default-symbolic');
            return;
        }
        const [path, ...rest] = paths;
        Gio.File.new_for_path(path).query_info_async('standard::type,standard::size,time::modified',
            Gio.FileQueryInfoFlags.NONE, GLib.PRIORITY_LOW, faceCancel, (file, res) => {
                if (faceCancel.is_cancelled()) return;
                let key = '';
                try {
                    const info = file.query_info_finish(res);
                    if (info.get_file_type() === Gio.FileType.REGULAR && info.get_size() <= FACE_MAX_BYTES)
                        key = `${path} ${info.get_attribute_uint64('time::modified')} ${info.get_size()}`;
                } catch (e) { /* no picture there */ }
                if (!key) {
                    loadFace(image, rest);
                    return;
                }
                if (key === faceShown) return;
                const side = FACE * 2;
                imagePixels(path, side, side, faceCancel, side * 2, 0).then((bytes) => {
                    if (faceCancel.is_cancelled()) return;
                    image.set_from_paintable(Gdk.MemoryTexture.new(side, side, Gdk.MemoryFormat.R8G8B8A8, bytes, side * 4));
                    faceShown = key;
                }).catch(() => {
                    if (!faceCancel.is_cancelled()) loadFace(image, rest);
                });
            });
    };

    const buildColumns = () => {
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        v.set_size_request(520, 520);

        const header = new Gtk.Box({ spacing: 12 });
        header.add_css_class('start-header');
        const picture = new Gtk.Image({ pixel_size: FACE, icon_name: 'avatar-default-symbolic', overflow: Gtk.Overflow.HIDDEN });
        picture.add_css_class('start-face');
        header.append(picture);
        const realName = GLib.get_real_name();
        const name = new Gtk.Label({
            label: realName && realName !== 'Unknown' ? realName : GLib.get_user_name(),
            xalign: 0, hexpand: true, ellipsize: 3,
        });
        name.add_css_class('start-user');
        header.append(name);
        v.append(header);

        const entryRow = (image, label, onClick) => {
            const b = new Gtk.Button();
            b.add_css_class('flat');
            b.add_css_class('start-app');
            const h = new Gtk.Box({ spacing: 10 });
            h.append(image);
            h.append(new Gtk.Label({ label, xalign: 0, ellipsize: 3, hexpand: true }));
            b.set_child(h);
            b.connect('clicked', onClick); // see clear()
            return b;
        };
        const iconOf = (icon_name, pixel_size) => new Gtk.Image({ icon_name, pixel_size });

        const body = new Gtk.Box({ vexpand: true });
        const left = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, hexpand: true });
        left.add_css_class('start-apps');
        const pinned = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        // The scrollbar stays visible, so a longer list shows that it goes on.
        const pinnedScroll = new Gtk.ScrolledWindow({ vexpand: true, overlay_scrolling: false });
        pinnedScroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
        pinnedScroll.set_child(pinned);
        const list = appList({ overlay_scrolling: false });
        const pages = new Gtk.Stack({ vexpand: true });
        pages.add_named(pinnedScroll, 'pinned');
        pages.add_named(list.widget, 'all');
        left.append(pages);

        const search = new Gtk.SearchEntry({ placeholder_text: 'Search apps' });
        // Typing searches wherever the focus is in the menu.
        search.set_key_capture_widget(v);
        // Enter then starts what was found, not the row that had the focus.
        ctx.connect(search, 'search-started', () => {
            search.get_delegate().grab_focus_without_selecting();
            search.set_position(-1);
        });
        const query = () => search.get_text().trim();
        const moreIcon = iconOf('go-next-symbolic', 16);
        moreIcon.set_size_request(32, -1); // in line with the app icons
        const more = entryRow(moreIcon, '', () => {
            const all = pages.get_visible_child_name() === 'pinned';
            search.set_text('');
            showPage(all);
            search.grab_focus();
        });
        const moreLabel = moreIcon.get_next_sibling();
        const showPage = (all) => {
            if (all) list.show(query());
            else list.clear();
            pages.set_visible_child_name(all ? 'all' : 'pinned');
            moreIcon.set_from_icon_name(all ? 'go-previous-symbolic' : 'go-next-symbolic');
            moreLabel.set_label(all ? 'Back' : 'All apps');
        };
        left.append(more);
        left.append(search);
        body.append(left);

        const places = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        places.add_css_class('start-places');
        places.set_size_request(200, -1);
        const place = (icon, label, run) => places.append(entryRow(iconOf(icon, 20), label, () => {
            pop.popdown();
            run();
        }));
        const pathOf = (dir) => GLib.get_user_special_dir(GLib.UserDirectory[`DIRECTORY_${dir}`]);
        for (const { label, icon, path } of folderList(GLib.get_home_dir(), pathOf)) {
            place(icon, label, () => {
                try {
                    ctx.openUri(Gio.File.new_for_path(path).get_uri(), { contentType: 'inode/directory' });
                } catch (e) {
                    ctx.logError(e, `app-menu: could not open ${label}`);
                }
            });
        }
        places.append(new Gtk.Box({ height_request: 12 }));
        place('preferences-system-symbolic', 'Settings', openSettings);
        // The overview's field searches apps, settings and more.
        place('system-search-symbolic', 'Search', () => {
            Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Overview',
                'org.workspacedesktop.Overview1', 'Toggle', null, null, Gio.DBusCallFlags.NONE, -1, null, (conn, res) => {
                    try {
                        conn.call_finish(res);
                    } catch (e) {
                        ctx.logError(e, 'app-menu: could not open the search');
                    }
                });
        });
        body.append(places);
        v.append(body);

        const footer = new Gtk.Box({ spacing: 8, halign: Gtk.Align.FILL });
        footer.add_css_class('start-footer');
        const beside = new Gtk.Box({ hexpand: true });
        beside.append(powers.note(undefined, { max_width_chars: 30, valign: Gtk.Align.CENTER }));
        footer.append(beside);
        const closing = (run) => () => {
            pop.popdown();
            run();
        };
        footer.append(iconButton('system-log-out-symbolic', 'Log out', closing(logOut), true));
        footer.append(powerButton(POWER.find(([label]) => label === 'Shut down')));
        v.append(footer);

        ctx.connect(search, 'search-changed', () => {
            // An emptied field leaves the full list as it is and shows it unfiltered.
            if (query() || pages.get_visible_child_name() === 'all') showPage(true);
        });
        ctx.connect(search, 'stop-search', () => pop.popdown());
        // search-changed lags the text by GTK's search delay, see buildTiles.
        ctx.connect(search, 'activate', () => {
            if (!query()) return;
            showPage(true);
            list.launchFirst();
        });

        return {
            child: v,
            focus: search,
            onOpen: () => {
                search.set_text('');
                showPage(false);
                clear(pinned);
                for (const a of favoriteApps()) pinned.append(entryRow(appIconOf(a, 32), a.name, () => launch(a, pop)));
                if (!pinned.get_first_child()) {
                    const none = new Gtk.Label({ label: 'No pinned apps', margin_top: 24 });
                    none.add_css_class('dim-label');
                    pinned.append(none);
                }
                pinnedScroll.get_vadjustment().set_value(0);
                loadFace(picture);
            },
            onClosed: () => {
                list.clear();
                clear(pinned);
            },
        };
    };

    // The search field's popover (search: true), which shares the app inventory.
    let searchPop = null;
    const iconAttached = (icon) => icon.is_ancestor(pop) || Boolean(searchPop && icon.is_ancestor(searchPop));
    const syncAccentSub = () => {
        const active = pop.get_visible() || !!searchPop?.get_visible();
        if (active) {
            if (!stopAccent) {
                stopAccent = onAccentChange(() => {
                    const kept = [];
                    for (const entry of openIcons) {
                        if (!iconAttached(entry.icon)) continue;
                        setAppImage(entry.icon, entry.info);
                        kept.push(entry);
                    }
                    openIcons = kept;
                    for (const refresh of liveLists) refresh();
                });
            }
            return;
        }
        if (stopAccent) {
            stopAccent();
            stopAccent = null;
        }
        openIcons = [];
    };
    const panel = { tiles: buildTiles, centered: buildCentered, columns: buildColumns, kickoff: buildKickoff }[style]();
    pop.set_child(panel.child);
    // The cells hold icon textures; dropping them while the menu is closed keeps
    // an idle bar small. Opening rebuilds them anyway.
    // The inventory goes too: the next open scans again.
    ctx.connect(pop, 'closed', () => {
        panel.onClosed();
        // The search popover shares the inventory; keep it while that one is open.
        if (!searchPop?.get_visible()) apps = [];
        syncAccentSub();
    });

    // "centered": point the popover at the middle of the bar's screen instead of
    // at the button. A fill bar is as wide as its screen, so its window is the
    // screen's width.
    const centerOnScreen = () => {
        const root = btn.get_root();
        if (!root) return;
        const [ok, bounds] = btn.compute_bounds(root);
        if (!ok) return;
        // Along the bar's own axis: a side bar's window is as tall as its screen.
        if (ctx.barEdge === 'left' || ctx.barEdge === 'right') {
            const y = Math.round(root.get_height() / 2 - bounds.get_y());
            pop.set_pointing_to(new Gdk.Rectangle({ x: 0, y: y - 1, width: btn.get_width(), height: 2 }));
            return;
        }
        const x = Math.round(root.get_width() / 2 - bounds.get_x());
        pop.set_pointing_to(new Gdk.Rectangle({ x: x - 1, y: 0, width: 2, height: btn.get_height() }));
    };
    // The columns menu on its bar starts where its button does.
    const sitOnBar = () => {
        pop.halign = onBar() ? Gtk.Align.START : Gtk.Align.FILL;
        for (const edge of ['top', 'bottom']) {
            if (onBar() && edge === ctx.barEdge) pop.add_css_class(`start-on-${edge}`);
            else pop.remove_css_class(`start-on-${edge}`);
        }
    };
    ctx.connect(btn, 'clicked', () => {
        if (pop.get_visible()) {
            pop.popdown();
            return;
        }
        powers.open(() => {
            if (!btn.get_mapped()) return;
            rescan();
            panel.onOpen();
            if (style !== 'kickoff') pop.set_position(positionAway(Gtk, ctx.barEdge));
            if (style === 'centered') centerOnScreen();
            if (style === 'columns') sitOnBar();
            pop.popup();
            syncAccentSub();
            panel.focus.grab_focus();
        });
    });
    ctx.onCleanup(() => {
        if (stopAccent) {
            stopAccent();
            stopAccent = null;
        }
        openIcons = [];
        liveLists.clear();
        // Popdown BEFORE unparenting: tearing a mapped popover out of the
        // widget tree mid-display is undefined-behavior territory in GTK4.
        pop.popdown();
        pop.unparent();
    });

    // ---- the taskbar search field (search: true) -----------------------------------
    // A button drawn like an entry. A real entry on the bar would need the bar to
    // take keyboard focus; the popover gets it through its grab instead.
    const buildSearchField = () => {
        const field = new Gtk.Button({ valign: Gtk.Align.CENTER });
        field.add_css_class('flat');
        field.add_css_class('start-search-field');
        const fh = new Gtk.Box({ spacing: 8 });
        fh.append(new Gtk.Image({ icon_name: 'system-search-symbolic', pixel_size: 16 }));
        const hint = new Gtk.Label({ label: 'Search', xalign: 0, hexpand: true });
        hint.add_css_class('dim-label');
        fh.append(hint);
        field.set_child(fh);
        field.set_size_request(200, -1);
        field.set_tooltip_text('Search apps');
        field.update_property([Gtk.AccessibleProperty.LABEL], ['Search apps']);

        const spop = barPopover(Gtk);
        searchPop = spop;
        spop.add_css_class('workspace-menu');
        spop.add_css_class('start-search');
        spop.set_parent(field);
        const sv = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
        sv.set_size_request(360, -1);
        const entry = new Gtk.SearchEntry({ placeholder_text: 'Search apps' });
        sv.append(entry);
        const results = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.NONE });
        sv.append(results);
        holdClicks(Gtk, results);
        const empty = new Gtk.Label({ label: 'Type to search apps', margin_top: 12, margin_bottom: 12 });
        empty.add_css_class('dim-label');
        sv.append(empty);
        spop.set_child(sv);

        const fill = () => {
            clear(results);
            const q = entry.get_text().trim();
            const shown = rankMatches(apps, q, SEARCH_RESULTS);
            for (const a of shown) {
                const row = new Gtk.ListBoxRow();
                const rh = new Gtk.Box({ spacing: 10 });
                rh.append(appIconOf(a, 24));
                rh.append(new Gtk.Label({ label: a.name, xalign: 0, ellipsize: 3 }));
                row.set_child(rh);
                row._app = a;
                results.append(row);
            }
            results.set_visible(shown.length > 0);
            empty.set_label(q ? 'No apps' : 'Type to search apps');
            empty.set_visible(!shown.length);
        };
        ctx.connect(entry, 'search-changed', fill);
        // search-changed lags the text by GTK's search delay. Enter fills the
        // results now and launches the first row, so it launches what is shown.
        ctx.connect(entry, 'activate', () => {
            fill();
            const first = results.get_row_at_index(0)?._app;
            if (first) launch(first, spop);
        });
        // Escape in the field.
        ctx.connect(entry, 'stop-search', () => spop.popdown());
        ctx.connect(results, 'row-activated', (_l, row) => {
            if (row?._app) launch(row._app, spop);
        });
        ctx.connect(spop, 'closed', () => {
            clear(results);
            if (!pop.get_visible()) apps = [];
            syncAccentSub();
        });
        ctx.connect(field, 'clicked', () => {
            if (spop.get_visible()) {
                spop.popdown();
                return;
            }
            powers.cancel();
            rescan();
            entry.set_text('');
            fill();
            spop.set_position(positionAway(Gtk, ctx.barEdge));
            spop.popup();
            syncAccentSub();
            entry.grab_focus();
        });
        ctx.onCleanup(() => {
            spop.popdown();
            spop.unparent();
        });
        return field;
    };

    let widget = btn;
    if (withSearch) {
        widget = new Gtk.Box({ spacing: 4 });
        widget.append(btn);
        widget.append(buildSearchField());
    }
    return {
        widget,
        contextMenu: () => [{ label: 'Open launcher', activate: () => btn.activate() }],
    };
}

export function disable() {}
