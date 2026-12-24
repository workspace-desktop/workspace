#!/usr/bin/env -S gjs -m
//
// workspace-launcher — a minimal app launcher for the shell.
//
// Lists every installed application: native .desktop apps, Flatpak and Snap (all of
// which export .desktop into XDG_DATA_DIRS, so Gio.AppInfo sees them) PLUS AppImages
// dropped in ~/Applications (which have no .desktop, so we scan for them). Shows a
// text list you can filter by typing, navigate with Up/Down, and launch with Enter
// or a click. Escape closes it.
//
// A search also asks the providers in ../workspace-search (calculator, Settings rows,
// shell actions). Their results come in groups with headers; Tab and Shift+Tab
// jump between groups.
//
// Run inside the Core's session (overlay layer-shell surface):
//   WAYLAND_DISPLAY=wayland-1 GDK_BACKEND=wayland GSK_RENDERER=gl \
//     LD_PRELOAD=/usr/lib/libgtk4-layer-shell.so.0 gjs -m launcher.js
//
// Headless check (no window — prints the discovered apps and exits):
//   gjs -m launcher.js --list
//
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { installUserTheme } from '../workspace-theme/theme.js';
import { holdClicks } from '../workspace-theme/clicks.js';

let _themeMonitor = null; // keeps the theme file watch alive
import system from 'system';

// ---- Discovery (shared with the app grid) -----------------------------------
// Extracted to apps.js so desktop/workspace-grid sees the same app world; the launcher keeps
// its exact behaviour (discoverApps still returns A→Z with launch() closures).
import { discoverApps, launchingFrom, reportLaunchScreens, spawnArgvOnCore } from './apps.js';
import { rankApps } from './app-search.js';
import { SearchSession } from '../workspace-search/session.js';
import { toggleSubtitle } from '../workspace-search/providers.js';
import { idleExitMs, lowMemoryMode } from '../workspace-theme/idle-exit.js';

// ---- Headless mode ---------------------------------------------------------

if (ARGV.includes('--list')) {
    const apps = discoverApps();
    for (const a of apps) print(`${a.kind.padEnd(8)} ${a.name}`);
    print(`\n${apps.length} apps`);
    system.exit(0);
}

// Lazy-load gtk4-layer-shell only for the UI path (NOT --list), so the headless
// listing works on systems without the layer-shell typelib. null => plain window.
const LayerShell = await import('gi://Gtk4LayerShell')
    .then((m) => m.default)
    .catch(() => null);

// Newer GLib has this function in GLibUnix, 2.84 and older only in GLib.
// Import it here (after the --list early-exit), so that headless mode needs no GLibUnix.
const onSignal = await import('gi://GLibUnix').then((m) => m.default.signal_add).catch(() => null)
    ?? GLib.unix_signal_add;

// ---- UI --------------------------------------------------------------------

/** Apps shown while searching: the other groups follow them, so keep it short. */
const SEARCH_APP_LIMIT = 6;
const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const SHELL_ROOT = GLib.getenv('WORKSPACE_ROOT') || GLib.path_get_dirname(SELF_DIR);

// The Core opens an app on the launcher's screen, not the pointer's (see apps.js).
reportLaunchScreens();
const app = new Gtk.Application({
    application_id: 'org.workspacedesktop.Launcher',
    flags: Gio.ApplicationFlags.NON_UNIQUE,
});

app.connect('activate', () => {
    // Hold the application alive across show and hide. By default the launcher
    // stays running so Super+Space is instant. In low memory mode (config.json
    // `shell.lowMemory`) it exits after its idle timeout hidden
    // (workspace-theme/idle-exit.js), and the next Super+Space pays a cold start.
    app.hold();

    let apps = null; // discovered lazily on first show
    let win = null; // built once on first show, then reused
    let search = null;
    let list = null;
    let applySearchNow = () => {}; // set in buildWindow
    let rows = [];
    let session = null; // the search providers, built with the window
    let idleExitId = 0;
    let lowMemory = false;

    const isVisible = () => win !== null && win.get_visible();

    const cancelIdleExit = () => {
        if (idleExitId) {
            GLib.source_remove(idleExitId);
            idleExitId = 0;
        }
    };

    let running = 0; // actions that have no answer yet
    const scheduleIdleExit = () => {
        cancelIdleExit();
        const ms = idleExitMs('launcher', lowMemory);
        if (ms === null || isVisible()) return;
        idleExitId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            idleExitId = 0;
            // Core may still ask "Restart?". The answer needs this program.
            if (!isVisible()) running ? scheduleIdleExit() : app.quit();
            return GLib.SOURCE_REMOVE;
        });
    };

    // Follows config.json without a restart: turning low memory mode on while
    // hidden starts the timer, turning it off stops it.
    const setLowMemory = (shell) => {
        const low = lowMemoryMode(shell);
        if (low === lowMemory) return;
        lowMemory = low;
        if (!isVisible()) scheduleIdleExit();
    };

    const hideLauncher = () => {
        // Hide rather than destroy so quick reopens reuse the window without
        // tearing down the Wayland connection; in low memory mode the idle timer
        // exits later.
        if (win) win.set_visible(false);
        scheduleIdleExit();
    };

    const buildWindow = () => {
        win = new Gtk.ApplicationWindow({ application: app, title: 'Applications' });
        win.add_css_class('workspace-launcher');
        if (!_themeMonitor) {
            // The body takes the theme background at the configured transparency
            // (workspace-theme); the list sits on it instead of painting an opaque view.
            const css = new Gtk.CssProvider();
            css.load_from_string(
                'window.workspace-launcher { background-color: @workspace_surface_bg; }' +
                'window.workspace-launcher scrolledwindow, window.workspace-launcher list { background: transparent; }' +
                'window.workspace-launcher .search-header { font-size: 0.85em; font-weight: bold; opacity: 0.6;' +
                ' margin: 10px 8px 2px 8px; }' +
                'window.workspace-launcher .search-subtitle { font-size: 0.9em; opacity: 0.6; }');
            const display = Gdk.Display.get_default();
            if (display) Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
            _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib }, { translucent: true, onShell: setLowMemory });
        }

        // Layer-shell: an overlay surface, centred, that takes keyboard focus so
        // Up/Down/Enter/typing work. If the compositor has no wlr-layer-shell (e.g.
        // run directly on the host for testing), is_supported() is false and we just
        // show a normal window.
        if (LayerShell && LayerShell.is_supported()) {
            LayerShell.init_for_window(win);
            LayerShell.set_namespace(win, 'workspace-launcher');
            LayerShell.set_layer(win, LayerShell.Layer.OVERLAY);
            LayerShell.set_keyboard_mode(win, LayerShell.KeyboardMode.EXCLUSIVE);
        }

        win.set_default_size(480, 560);

        const root = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            margin_top: 12,
            margin_bottom: 12,
            margin_start: 12,
            margin_end: 12,
            spacing: 8,
        });

        search = new Gtk.SearchEntry({ placeholder_text: 'Type to filter…' });
        root.append(search);

        list = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.SINGLE });
        holdClicks(Gtk, list);
        const scroller = new Gtk.ScrolledWindow({ vexpand: true });
        scroller.set_child(list);
        root.append(scroller);

        // One row per app; stash the app object on the row for activation.
        rows = [];
        for (const a of apps) {
            const row = new Gtk.ListBoxRow();
            row._app = a;
            const label = new Gtk.Label({
                // Escape the app name: it comes from .desktop/filenames and can contain
                // <, >, & which would otherwise be parsed as (broken) Pango markup.
                // `kind` is one of our fixed tags, so it's safe.
                label: `${GLib.markup_escape_text(a.name, -1)}    <span alpha="55%">${a.kind}</span>`,
                use_markup: true,
                xalign: 0,
                margin_top: 6,
                margin_bottom: 6,
                margin_start: 8,
                margin_end: 8,
            });
            row.set_child(label);
            list.append(row);
            rows.push(row);
        }

        const launch = (row) => {
            if (!row || !row._app) return;
            try {
                launchingFrom(win, () => row._app.launch());
                hideLauncher(); // hide once something started; the process stays resident
            } catch (e) {
                logError(e, `workspace-launcher: failed to launch ${row._app.name}`);
                // Stay open so the user can pick another app.
            }
        };

        session = new SearchSession({ GLib, Gio }, { surface: 'launcher', root: SHELL_ROOT });
        let providerRows = [];

        // A calculator, Settings or action result. The subtitle label is kept
        // on the row so a toggle can show its new state in place.
        const providerRow = (item, kind) => {
            const row = new Gtk.ListBoxRow();
            row._item = item;
            row._group = kind;
            const box = new Gtk.Box({ spacing: 10, margin_top: 4, margin_bottom: 4, margin_start: 8, margin_end: 8 });
            if (item.icon) box.append(new Gtk.Image({ icon_name: item.icon, pixel_size: 20 }));
            const text = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true });
            text.append(new Gtk.Label({ label: item.title, xalign: 0, ellipsize: 3 /* END */ }));
            // A toggle shows its state when it is known; otherwise the read
            // the query started calls onToggleState below.
            const sub = item.actionKind === 'toggle' ? toggleSubtitle(session.toggleState(item.action)) : item.subtitle ?? '';
            row._sub = new Gtk.Label({ label: sub, xalign: 0, ellipsize: 3, visible: !!sub });
            row._sub.add_css_class('search-subtitle');
            text.append(row._sub);
            box.append(text);
            row.set_child(box);
            return row;
        };
        const setSubtitle = (row, text) => {
            row._sub.set_label(text);
            row._sub.set_visible(!!text);
        };
        session.onToggleState = (id, on) => {
            for (const r of providerRows) {
                if (r._item.action === id && r._item.actionKind === 'toggle') setSubtitle(r, toggleSubtitle(on));
            }
        };

        const openSettings = (item) => {
            const script = GLib.build_filenamev([SHELL_ROOT, 'workspace-settings', 'run-settings.sh']);
            const argv = item.row ? [script, item.page, item.row] : [script, item.page];
            launchingFrom(win, () => spawnArgvOnCore(argv, 'settings', null,
                [`CORE_WAYLAND_DISPLAY=${GLib.getenv('WAYLAND_DISPLAY') || 'wayland-1'}`], 'Settings'));
        };

        // Run a result. Toggles flip in place and keep the launcher open;
        // everything else hides it first, so a confirmation prompt or the
        // screenshot tool is not covered by it.
        const activate = (row) => {
            if (!row) return;
            if (row._app) {
                launch(row);
                return;
            }
            const item = row._item;
            if (!item) return;
            try {
                if (item.kind === 'calculator') {
                    win.get_clipboard().set_content(Gdk.ContentProvider.new_for_value(item.copy));
                    hideLauncher();
                } else if (item.kind === 'settings') {
                    openSettings(item);
                    hideLauncher();
                } else if (item.actionKind === 'toggle') {
                    // The new state comes through onToggleState.
                    session.runAction(item).catch((e) => logError(e, `workspace-launcher: ${item.action} failed`));
                } else {
                    hideLauncher();
                    running++;
                    session.runAction(item).catch((e) => logError(e, `workspace-launcher: ${item.action} failed`))
                        .finally(() => { running--; });
                }
            } catch (e) {
                logError(e, `workspace-launcher: result ${item.key} failed`);
            }
        };

        list.connect('row-activated', (_l, row) => activate(row));

        // Type-to-filter: capture keystrokes into the search entry from anywhere in
        // the window, show the matches best first (app-search.js, the same rules
        // as the overview and the app grid), and keep the top one selected so
        // Enter launches it. A search adds the provider rows, ordered and
        // headed by group (workspace-search/providers.js).
        let searching = false;
        let placeOf = new Map();
        const order = new Map(rows.map((r, i) => [r, i]));
        const placeIn = (row) => (row._item ? row._place : (searching ? placeOf.get(row._app) : order.get(row))) ?? 0;
        const shown = (row) => !!row._item || !searching || placeOf.has(row._app);
        const groupOf = (row) => (row._item ? row._group : 'apps');
        let headerOf = new Map(); // group kind -> header text for this search
        list.set_filter_func(shown);
        list.set_sort_func((a, b) => placeIn(a) - placeIn(b));
        list.set_header_func((row, before) => {
            const kind = searching ? groupOf(row) : null;
            if (!kind || (before && groupOf(before) === kind)) {
                row.set_header(null);
                return;
            }
            const text = headerOf.get(kind) ?? '';
            const old = row.get_header();
            if (old && old.get_label?.() === text) return;
            const label = new Gtk.Label({ label: text, xalign: 0 });
            label.add_css_class('search-header');
            row.set_header(label);
        });
        search.set_key_capture_widget(win);
        let lastQuery = '';
        const applySearch = () => {
            const q = search.get_text().trim();
            lastQuery = q;
            searching = q !== '';
            for (const r of providerRows) list.remove(r);
            providerRows = [];
            placeOf = new Map();
            headerOf = new Map();
            if (searching) {
                const groups = session.query(q, rankApps(apps, q, { limit: SEARCH_APP_LIMIT }));
                let place = 0;
                for (const g of groups) {
                    headerOf.set(g.kind, g.header);
                    for (const item of g.items) {
                        if (g.kind === 'apps') {
                            placeOf.set(item.app, place++);
                            continue;
                        }
                        const row = providerRow(item, g.kind);
                        row._place = place++;
                        list.append(row);
                        providerRows.push(row);
                    }
                }
            }
            list.invalidate_filter();
            list.invalidate_sort();
            list.invalidate_headers();
        };
        // The visible rows, top to bottom.
        const visibleRows = () => {
            const out = [];
            for (let i = 0, r; (r = list.get_row_at_index(i)); i++) if (shown(r)) out.push(r);
            return out;
        };
        const scrollTo = (row) => {
            const [ok, rect] = row.compute_bounds(list);
            if (!ok) return;
            const adj = scroller.get_vadjustment();
            const top = rect.get_y() - (row.get_header()?.get_height() ?? 0);
            const bottom = rect.get_y() + rect.get_height();
            if (top < adj.get_value()) adj.set_value(top);
            else if (bottom > adj.get_value() + adj.get_page_size()) adj.set_value(bottom - adj.get_page_size());
        };
        const selectRow = (row) => {
            if (!row) return;
            list.select_row(row);
            scrollTo(row);
        };
        // Up and Down step through the rows; Tab and Shift+Tab go to the
        // first row of the next or previous group. Focus stays in the entry.
        const moveSelection = (keyval) => {
            const vis = visibleRows();
            if (!vis.length) return;
            const cur = vis.indexOf(list.get_selected_row());
            if (keyval === Gdk.KEY_Down) selectRow(vis[Math.min(vis.length - 1, cur + 1)]);
            else if (keyval === Gdk.KEY_Up) selectRow(vis[Math.max(0, cur - 1)]);
            else if (keyval === Gdk.KEY_Tab) {
                const g = cur >= 0 ? groupOf(vis[cur]) : null;
                const next = vis.find((r, i) => i > cur && groupOf(r) !== g);
                selectRow(next ?? vis[0]);
            } else {
                // Shift+Tab: the start of this group, or of the previous one;
                // from the first group it wraps to the last, as Tab wraps.
                const g = cur >= 0 ? groupOf(vis[cur]) : null;
                const start = vis.findIndex((r) => groupOf(r) === g);
                const target = start >= 0 && start < cur ? start : start > 0 ? start - 1 : vis.length - 1;
                const pg = groupOf(vis[target]);
                selectRow(vis[vis.findIndex((r) => groupOf(r) === pg)]);
            }
        };
        const selectFirstVisible = () => {
            const first = visibleRows()[0];
            if (first) selectRow(first);
            else list.unselect_all();
        };
        search.connect('search-changed', () => {
            applySearch();
            selectFirstVisible();
        });
        // The first rates arrived while a sum in a currency is typed. Leave the
        // list alone when the user already moved down in it.
        session.onRates = () => {
            if (!searching || lastQuery !== search.get_text().trim()) return;
            if (visibleRows().indexOf(list.get_selected_row()) > 0) return;
            applySearch();
            selectFirstVisible();
        };
        applySearchNow = applySearch;
        // Enter in the search entry runs the current selection.
        // search-changed comes after a delay: a query typed just before Enter
        // is ranked first, so Enter runs its top match.
        search.connect('activate', () => {
            if (search.get_text().trim() !== lastQuery) {
                applySearch();
                selectFirstVisible();
            }
            activate(list.get_selected_row());
        });

        // Escape hides the launcher. Use the CAPTURE phase so this runs BEFORE the
        // GtkSearchEntry's built-in Escape handling, which otherwise eats Escape to
        // clear the search (so Escape did nothing until focus left the entry).
        const keys = new Gtk.EventControllerKey();
        keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
        keys.connect('key-pressed', (_c, keyval) => {
            if (keyval === Gdk.KEY_Escape) {
                hideLauncher();
                return true;
            }
            if ([Gdk.KEY_Up, Gdk.KEY_Down, Gdk.KEY_Tab, Gdk.KEY_ISO_Left_Tab].includes(keyval)) {
                moveSelection(keyval);
                return true;
            }
            return false;
        });
        win.add_controller(keys);

        // A compositor/WM close just hides (keep the window for reuse). Returning true
        // stops the default destroy, so the resident window survives for next time.
        win.connect('close-request', () => {
            hideLauncher();
            return true;
        });

        win.set_child(root);
    };

    const showLauncher = () => {
        cancelIdleExit();
        if (!apps) apps = discoverApps();
        if (!win) {
            buildWindow();
            // The theme watch in buildWindow may have armed the low memory
            // timer while the window was not yet visible.
            cancelIdleExit();
        }
        // Fresh filter + first row each show. The search switches, rates and
        // toggle states are read again too.
        session.refresh();
        search.set_text('');
        applySearchNow();
        if (rows.length) list.select_row(rows[0]);
        win.set_visible(true);
        win.present();
        search.grab_focus();
    };

    // The Core sends SIGUSR1 to hide the window and SIGUSR2 to show it. Install
    // the handlers before any slow work because the default disposition for both
    // terminates the process. 10 is SIGUSR1 and 12 is SIGUSR2 on Linux. Each
    // handler guards against throws so GJS never removes the source and resets
    // the signal back to SIG_DFL.
    onSignal(GLib.PRIORITY_DEFAULT, 10, () => {
        try {
            if (isVisible()) hideLauncher();
        } catch (e) {
            logError(e, 'workspace-launcher: hide failed');
        }
        return GLib.SOURCE_CONTINUE;
    });
    onSignal(GLib.PRIORITY_DEFAULT, 12, () => {
        try {
            if (!isVisible()) showLauncher();
        } catch (e) {
            logError(e, 'workspace-launcher: show failed');
        }
        return GLib.SOURCE_CONTINUE;
    });

    // Every start is on demand (Super+Space), so open right away.
    showLauncher();
});

// Run with only the program name: `--list` is read from ARGV directly, so don't
// forward it to GApplication, which would try to parse it as an option.
// `programInvocationName` is not an ESM global; it lives on the already-imported
// `system` module. runAsync, not run: this module has top-level awaits, and
// under a blocking run() no promise would ever settle again (the search's
// toggle states are read with promises).
await app.runAsync([system.programInvocationName]);
