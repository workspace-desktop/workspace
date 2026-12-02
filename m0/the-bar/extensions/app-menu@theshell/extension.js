// Application Launcher — the Plasma Kickoff-style start menu: a compact panel
// anchored to its bar button with a category sidebar (Favorites, All, then
// only the XDG categories that actually have apps), a searchable app grid,
// and a bottom row of session/power actions (Sleep free; Restart/Shut Down
// confirm on the secure system modal, same flow as system-control).
//
// Per-placement settings (items[].settings):
//   { "favorites": ["firefox", "org.gnome.Nautilus"] }   // desktop ids, no .desktop
// With no favorites configured, a small set of well-known installed apps is
// detected so the default view is never empty.
//
// Launching inherits the bar's environment, so apps open INSIDE the shell.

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

function isClosedError(ctx, err) {
    try {
        return (
            err instanceof ctx.GLib.Error &&
            (err.matches(ctx.Gio.IOErrorEnum, ctx.Gio.IOErrorEnum.CLOSED) ||
                err.matches(ctx.Gio.DBusError, ctx.Gio.DBusError.DISCONNECTED))
        );
    } catch (e) {
        return false;
    }
}

export function enable(ctx) {
    const { Gtk, Gio, GLib, Gdk } = ctx;

    // One-time CSS (display-guarded: module state resets on reload).
    const display = Gdk.Display.get_default();
    if (display) {
        // ONE provider per display, but the TEXT reloads on every enable — a
        // hot-reloaded extension must be able to update its own styling
        // (EXTENSIONS.md#hot-reload), not serve the old sheet until restart.
        let provider = display._theshellAppMenuCssProvider;
        if (!provider) {
            provider = new Gtk.CssProvider();
            display._theshellAppMenuCssProvider = provider;
            Gtk.StyleContext.add_provider_for_display(display, provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
        provider.load_from_string(
            '.kickoff-sidebar { background: rgba(255,255,255,0.04); border-radius: 10px; padding: 4px; }' +
            '.kickoff-sidebar row { border-radius: 8px; padding: 7px 10px; }' +
            '.kickoff-sidebar row:selected { background: alpha(currentColor, 0.14); color: inherit; }' +
            '.kickoff-app { border-radius: 10px; padding: 8px 4px; background: transparent; border: none; }' +
            '.kickoff-app:hover { background: alpha(currentColor, 0.08); }' +
            '.kickoff-app label { font-size: 0.85em; }' +
            '.kickoff-power { border-radius: 8px; }');
    }

    const btn = new Gtk.Button({ halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER });
    const img = Gtk.Image.new_from_icon_name('start-here-symbolic');
    btn.set_child(img);
    const size = () => {
        const side = Math.max(20, (ctx.barSize > 0 ? ctx.barSize : 46) - 6);
        img.set_pixel_size(Math.max(16, side - 12));
        btn.set_size_request(side, side);
    };
    size();
    ctx.onBarChanged(() => size());
    btn.add_css_class('flat');
    btn.add_css_class('taskbar-item');
    btn.set_tooltip_text('Applications');
    btn.update_property([Gtk.AccessibleProperty.LABEL], ['Applications']);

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
                apps.push({
                    info,
                    name,
                    lower: `${name} ${info.get_description() || ''}`.toLowerCase(),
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

    // ---- panel ---------------------------------------------------------------------
    const pop = new Gtk.Popover();
    pop.add_css_class('theshell-menu');
    pop.set_parent(btn);

    const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
    v.set_size_request(560, 500);

    const search = new Gtk.SearchEntry({ placeholder_text: 'Search…' });
    v.append(search);

    const body = new Gtk.Box({ spacing: 10, vexpand: true });
    const sidebar = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.SINGLE, valign: Gtk.Align.FILL });
    sidebar.add_css_class('kickoff-sidebar');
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

    // Sidebar rows: [label, icon, filter(app) | null] — null = favorites.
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
        const icon = new Gtk.Image({ pixel_size: 40 });
        const gicon = a.info.get_icon?.();
        if (gicon) icon.set_from_gicon(gicon);
        else icon.set_from_icon_name('application-x-executable');
        cv.append(icon);
        const lab = new Gtk.Label({
            label: a.name, wrap: true, max_width_chars: 12, justify: Gtk.Justification.CENTER,
        });
        lab.set_wrap_mode?.(2);
        lab.set_ellipsize?.(3);
        lab.set_lines?.(2);
        cv.append(lab);
        cell.set_child(cv);
        cell.set_tooltip_text(a.info.get_description() || a.name);
        ctx.connect(cell, 'clicked', () => {
            pop.popdown();
            try {
                ctx.launchApp(a.info); // on the Core, in app.slice — see ctx.launchApp
            } catch (e) {
                ctx.logError(e, `app-menu: launch failed for ${a.name}`);
            }
        });
        return cell;
    };

    const showApps = (list) => {
        for (let c = flow.get_first_child(); c; c = flow.get_first_child()) flow.remove(c);
        for (const a of list.slice(0, 120)) flow.append(appCell(a));
        if (!list.length) {
            const empty = new Gtk.Label({ label: 'No applications', margin_top: 24 });
            empty.add_css_class('dim-label');
            flow.append(empty);
        }
    };

    const currentList = () => {
        const q = search.get_text().trim().toLowerCase();
        if (q) return apps.filter((a) => a.lower.includes(q));
        const row = sidebar.get_selected_row();
        if (!row || row._filter === null) {
            const favs = favoriteIds();
            return favs
                .map((id) => apps.find((a) => a.info.get_id() === id))
                .filter(Boolean);
        }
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
    ctx.connect(search, 'activate', () => {
        const list = currentList();
        if (list.length) {
            pop.popdown();
            try {
                ctx.launchApp(list[0].info);
            } catch (e) {
                ctx.logError(e, 'app-menu: launch failed');
            }
        }
    });

    // ---- bottom: session/power row (system-control's confirm flow) -----------------
    const powerRow = new Gtk.Box({ spacing: 6 });
    const logind = (action) => {
        Gio.DBus.system.call(
            'org.freedesktop.login1', '/org/freedesktop/login1',
            'org.freedesktop.login1.Manager', action,
            new GLib.Variant('(b)', [true]), null, Gio.DBusCallFlags.NONE, -1, null,
            (conn, res) => {
                try {
                    conn.call_finish(res);
                } catch (err) {
                    ctx.logError(err, `app-menu: logind ${action} failed`);
                }
            });
    };
    const addPower = (label, icon, action, confirmBody) => {
        const b = new Gtk.Button();
        b.add_css_class('flat');
        b.add_css_class('kickoff-power');
        const h = new Gtk.Box({ spacing: 6 });
        h.append(new Gtk.Image({ icon_name: icon, pixel_size: 14 }));
        h.append(new Gtk.Label({ label }));
        b.set_child(h);
        ctx.connect(b, 'clicked', () => {
            pop.popdown();
            if (!confirmBody) {
                logind(action);
                return;
            }
            try {
                ctx.core.ConfirmRemote(label, confirmBody, (decision, err) => {
                    if (err) {
                        if (!isClosedError(ctx, err)) ctx.logError(err, `app-menu: Confirm(${label}) failed`);
                        return;
                    }
                    const choice = Array.isArray(decision) ? decision[0] : decision;
                    if (choice === 'confirm') logind(action);
                });
            } catch (e) {
                ctx.logError(e, `app-menu: Confirm(${label}) threw`);
            }
        });
        powerRow.append(b);
    };
    addPower('Sleep', 'weather-clear-night-symbolic', 'Suspend', '');
    addPower('Restart', 'view-refresh-symbolic', 'Reboot', 'Restart the computer.');
    addPower('Shut down', 'system-shutdown-symbolic', 'PowerOff', 'Shut down the computer.');
    powerRow.set_halign(Gtk.Align.END);
    v.append(powerRow);

    pop.set_child(v);

    ctx.connect(btn, 'clicked', () => {
        if (pop.get_visible()) {
            pop.popdown();
            return;
        }
        rescan();
        rebuildSidebar();
        search.set_text('');
        showApps(currentList());
        pop.popup();
        search.grab_focus();
    });
    ctx.onCleanup(() => {
        // Popdown BEFORE unparenting: tearing a mapped popover out of the
        // widget tree mid-display is undefined-behavior territory in GTK4.
        pop.popdown();
        pop.unparent();
    });

    return {
        widget: btn,
        contextMenu: () => [{ label: 'Open launcher', activate: () => btn.activate() }],
    };
}

export function disable() {}
