#!/usr/bin/env -S gjs -m
//
// the-launcher — a minimal app launcher for the shell.
//
// Lists every installed application: native .desktop apps, Flatpak and Snap (all of
// which export .desktop into XDG_DATA_DIRS, so Gio.AppInfo sees them) PLUS AppImages
// dropped in ~/Applications (which have no .desktop, so we scan for them). Shows a
// text list you can filter by typing, navigate with Up/Down, and launch with Enter
// or a click. Escape closes it.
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
import { installUserTheme } from '../the-theme/theme.js';

let _themeMonitor = null; // keeps the theme file watch alive
import system from 'system';

// ---- Discovery (shared with the app grid) -----------------------------------
// Extracted to apps.js so m0/the-grid sees the same app world; the launcher keeps
// its exact behaviour (discoverApps still returns A→Z with launch() closures).
import { discoverApps } from './apps.js';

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

// `GLib.unix_signal_add` is deprecated (moved to the GLibUnix platform library).
// Lazy-import it here (after the --list early-exit) so headless mode doesn't need it;
// fall back to the (deprecated but working) GLib function if the typelib is absent.
const GLibUnix = await import('gi://GLibUnix')
    .then((m) => m.default)
    .catch(() => ({ signal_add: (...args) => GLib.unix_signal_add(...args) }));

// ---- UI --------------------------------------------------------------------

const app = new Gtk.Application({
    application_id: 'org.theshell.Launcher',
    flags: Gio.ApplicationFlags.NON_UNIQUE,
});

app.connect('activate', () => {
    // Resident launcher: build the window once, keep the process alive (app.hold),
    // and SHOW/HIDE it on demand. The Core pre-warms one launcher at startup and
    // toggles it with SIGUSR1, so Super+Space is instant — the gjs/GTK/app-discovery
    // cost is paid once, here.
    app.hold();

    let apps = null; // discovered below (lazily on first show as a fallback)
    let win = null; // built once on first show, then reused
    let search = null;
    let list = null;
    let rows = [];

    const isVisible = () => win !== null && win.get_visible();

    const hideLauncher = () => {
        // Hide, do NOT destroy: destroying the resident process's only layer-shell
        // window tears down the GDK display connection ("Lost connection to Wayland
        // compositor") and the process exits. set_visible(false) keeps it resident.
        if (win) win.set_visible(false);
    };

    const buildWindow = () => {
        win = new Gtk.ApplicationWindow({ application: app, title: 'Applications' });
        win.add_css_class('theshell-launcher');
        if (!_themeMonitor) {
            // The body takes the theme background at the configured transparency
            // (the-theme); the list sits on it instead of painting an opaque view.
            const css = new Gtk.CssProvider();
            css.load_from_string(
                'window.theshell-launcher { background-color: @theshell_surface_bg; }' +
                'window.theshell-launcher scrolledwindow, window.theshell-launcher list { background: transparent; }');
            const display = Gdk.Display.get_default();
            if (display) Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
            _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib }, { translucent: true });
        }

        // Layer-shell: an overlay surface, centred, that takes keyboard focus so
        // Up/Down/Enter/typing work. If the compositor has no wlr-layer-shell (e.g.
        // run directly on the host for testing), is_supported() is false and we just
        // show a normal window.
        if (LayerShell && LayerShell.is_supported()) {
            LayerShell.init_for_window(win);
            LayerShell.set_namespace(win, 'theshell-launcher');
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
                row._app.launch();
                hideLauncher(); // hide once something started; the process stays resident
            } catch (e) {
                logError(e, `the-launcher: failed to launch ${row._app.name}`);
                // Stay open so the user can pick another app.
            }
        };

        list.connect('row-activated', (_l, row) => launch(row));

        // Type-to-filter: capture keystrokes into the search entry from anywhere in
        // the window, filter the list, and keep a visible row selected so Enter works.
        const term = () => search.get_text().toLowerCase();
        list.set_filter_func((row) => row._app.name.toLowerCase().includes(term()));
        search.set_key_capture_widget(win);
        const selectFirstVisible = () => {
            const first = rows.find((r) => r.get_mapped() && r.get_child_visible() !== false && r.is_visible());
            // Fallback: first row whose filter passes.
            const r = first || rows.find((row) => row._app.name.toLowerCase().includes(term()));
            if (r) list.select_row(r);
        };
        search.connect('search-changed', () => {
            list.invalidate_filter();
            selectFirstVisible();
        });
        // Enter in the search entry launches the current selection.
        search.connect('activate', () => launch(list.get_selected_row()));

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
        if (!apps) apps = discoverApps(); // fallback if a toggle beats the pre-warm
        if (!win) buildWindow();
        // Fresh filter + first row each show.
        search.set_text('');
        list.invalidate_filter();
        if (rows.length) list.select_row(rows[0]);
        win.set_visible(true);
        win.present();
        search.grab_focus();
    };

    // Install the SIGUSR1 handler BEFORE the slow discoverApps() below: the default
    // disposition for SIGUSR1 is "terminate", so a Super+Space that arrives before
    // the handler is installed would kill this pre-warmed process. GJS doesn't expose
    // signal-number constants; 10 = SIGUSR1 on Linux. GLibUnix.signal_add replaces the
    // deprecated GLib.unix_signal_add.
    GLibUnix.signal_add(GLib.PRIORITY_DEFAULT, 10, () => {
        // GUARD: if this callback throws, GJS removes the GSource, which drops the last
        // ref on the SIGUSR1 handler and resets it to SIG_DFL (= terminate) — so the
        // next Super+Space would KILL this process. Swallow any throw and always keep
        // the source alive.
        try {
            if (isVisible()) hideLauncher();
            else showLauncher();
        } catch (e) {
            logError(e, 'the-launcher: toggle failed');
        }
        return GLib.SOURCE_CONTINUE;
    });

    // Pre-warm the app list now so the first show is instant.
    apps = discoverApps();

    // Start hidden when pre-warmed by the Core; otherwise show immediately.
    if (!ARGV.includes('--start-hidden')) showLauncher();
});

// Run with only the program name — our flags (`--list`, `--start-hidden`) are read
// from ARGV directly, so don't forward them to GApplication (it would try to parse
// `--start-hidden` as an option and could suppress `activate`). `programInvocationName`
// is not an ESM global; it lives on the already-imported `system` module.
app.run([system.programInvocationName]);
