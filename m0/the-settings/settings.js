// the-settings — Workspace Settings: a GNOME-class settings app for the shell.
//
// Architecture:
//   - settings.js (this file) is the SHELL: window, searchable icon sidebar,
//     page stack. It knows nothing about any setting.
//   - pages/*.js are self-contained page modules ({ id, title, icon, group,
//     keywords, build(ctx) }). Pages are built LAZILY on first visit and each
//     build is crash-isolated: a broken page renders an error card, the rest
//     of the app keeps working (the shell's reliability doctrine).
//   - lib/widgets.js is the shared design system (boxed row groups, control
//     rows, placeholder banners) so every page reads as one app.
//
// Real settings talk to their real backends (the Core's bus interfaces, the
// hot-reloaded config.json/theme.css, system services); controls whose shell
// plumbing doesn't exist yet are shown honestly disabled with a "Planned"
// badge — the design is the roadmap.
//
// Process model: a UNIQUE GApplication (org.theshell.Settings): the first
// spawn opens the window, later spawns just present it.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { installUserTheme } from '../the-theme/theme.js';

import displays from './pages/displays.js';
import appearance from './pages/appearance.js';
import bars from './pages/bars.js';
import multitasking from './pages/multitasking.js';
import notifications from './pages/notifications.js';
import network from './pages/network.js';
import bluetooth from './pages/bluetooth.js';
import sound from './pages/sound.js';
import power from './pages/power.js';
import keyboard from './pages/keyboard.js';
import mouse from './pages/mouse.js';
import apps from './pages/apps.js';
import datetime from './pages/datetime.js';
import users from './pages/users.js';
import privacy from './pages/privacy.js';
import about from './pages/about.js';

// Sidebar order (groups appear in first-page order).
const PAGES = [
    network, bluetooth,
    displays, appearance, bars, multitasking, notifications,
    sound, power, keyboard, mouse,
    apps, datetime, users, privacy, about,
];

let _themeMonitor = null; // keeps the theme file watch alive

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());

// HANDLES_COMMAND_LINE so `run-settings.sh sound` reaches the PRIMARY
// instance even when Settings is already running: the remote invocation's
// arguments are forwarded and the existing window switches page.
const app = new Gtk.Application({
    application_id: 'org.theshell.Settings',
    flags: Gio.ApplicationFlags.HANDLES_COMMAND_LINE,
});
let win = null;
let selectPageById = null; // set once the window exists

function oops(message) {
    try {
        new Gtk.AlertDialog({ message: 'Could not save', detail: message }).show(win);
    } catch (e) {
        logError(e, 'the-settings: alert failed');
    }
}

// Crash-isolated page construction: one broken page must never take the app.
function buildPage(pageMod, ctx) {
    try {
        return pageMod.build(ctx);
    } catch (e) {
        logError(e, `the-settings: page '${pageMod.id}' failed to build`);
        const box = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 10,
            valign: Gtk.Align.CENTER,
            halign: Gtk.Align.CENTER,
        });
        const icon = Gtk.Image.new_from_icon_name('dialog-error-symbolic');
        icon.set_pixel_size(48);
        box.append(icon);
        const t = new Gtk.Label({ label: `The ${pageMod.title} page hit an error` });
        t.add_css_class('title-2');
        box.append(t);
        const d = new Gtk.Label({ label: `${e.message}`, wrap: true, max_width_chars: 60 });
        d.add_css_class('dim-label');
        box.append(d);
        return box;
    }
}

app.connect('command-line', (_a, commandLine) => {
    // get_arguments() is the FULL argv — the page name is argv[1].
    const args = commandLine.get_arguments().slice(1);
    app.activate();
    if (args[0] && selectPageById) selectPageById(args[0]);
    return 0;
});

app.connect('activate', () => {
    if (win) {
        win.present();
        return;
    }
    win = new Gtk.ApplicationWindow({
        application: app,
        title: 'Settings',
        default_width: 1040,
        default_height: 700,
    });
    win.add_css_class('theshell-settings');
    // Closing destroys the window (GTK default). Normally the app quits with
    // its last window, but if anything holds the application alive, a later
    // activation must rebuild rather than present() a disposed object.
    win.connect('destroy', () => {
        win = null;
        selectPageById = null;
    });

    // App stylesheet (APPLICATION priority) — the user's theme.css (USER
    // priority, installed below) can override any of its classes.
    try {
        const provider = new Gtk.CssProvider();
        provider.load_from_path(GLib.build_filenamev([SELF_DIR, 'style.css']));
        Gtk.StyleContext.add_provider_for_display(
            Gdk.Display.get_default(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    } catch (e) {
        logError(e, 'the-settings: style.css failed to load (continuing unstyled)');
    }
    _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib });

    const ctx = { getWindow: () => win, oops };

    // --- content stack (pages lazily built on first visit) ---
    const stack = new Gtk.Stack({
        hexpand: true,
        vexpand: true,
        transition_type: Gtk.StackTransitionType.CROSSFADE,
        transition_duration: 120,
    });
    const ensurePage = (pageMod) => {
        if (!stack.get_child_by_name(pageMod.id)) {
            stack.add_named(buildPage(pageMod, ctx), pageMod.id);
        }
        stack.set_visible_child_name(pageMod.id);
    };

    // --- sidebar: search + grouped nav ---
    const sidebar = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    sidebar.add_css_class('settings-sidebar');
    sidebar.set_size_request(230, -1);

    const search = new Gtk.SearchEntry({ placeholder_text: 'Search settings' });
    search.add_css_class('settings-search');
    sidebar.append(search);

    const nav = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.SINGLE });
    nav.add_css_class('navigation-sidebar');
    for (const pageMod of PAGES) {
        const row = new Gtk.ListBoxRow();
        const h = new Gtk.Box({ spacing: 0 });
        h.add_css_class('settings-nav-row');
        const icon = Gtk.Image.new_from_icon_name(pageMod.icon);
        h.append(icon);
        h.append(new Gtk.Label({ label: pageMod.title, xalign: 0 }));
        row.set_child(h);
        row._page = pageMod;
        nav.append(row);
    }
    // Group headers: shown on the first visible row of each group (recomputed
    // automatically when the search filter changes visibility).
    nav.set_header_func((row, before) => {
        const group = row._page.group;
        const prev = before?._page.group;
        if (group !== prev) {
            const l = new Gtk.Label({ label: group, xalign: 0 });
            l.add_css_class('settings-nav-group');
            row.set_header(l);
        } else {
            row.set_header(null);
        }
    });
    nav.set_filter_func((row) => {
        const q = search.get_text().trim().toLowerCase();
        if (!q) return true;
        const p = row._page;
        return p.title.toLowerCase().includes(q) ||
            p.group.toLowerCase().includes(q) ||
            (p.keywords || []).some((k) => k.includes(q));
    });
    search.connect('search-changed', () => {
        nav.invalidate_filter();
        nav.invalidate_headers();
        // Jump to the first hit so typing + Enter feels immediate.
        let row = nav.get_row_at_index(0);
        while (row && !row.get_mapped() && row.get_index() < PAGES.length) {
            row = nav.get_row_at_index(row.get_index() + 1);
        }
    });
    search.connect('activate', () => {
        for (let i = 0; i < PAGES.length; i++) {
            const row = nav.get_row_at_index(i);
            if (row && row.get_child_visible()) {
                nav.select_row(row);
                ensurePage(row._page);
                break;
            }
        }
    });
    nav.connect('row-selected', (_l, row) => {
        if (row) ensurePage(row._page);
    });

    const navScroll = new Gtk.ScrolledWindow({ vexpand: true });
    navScroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    navScroll.set_child(nav);
    sidebar.append(navScroll);

    const split = new Gtk.Box({ spacing: 0 });
    split.append(sidebar);
    split.append(new Gtk.Separator({ orientation: Gtk.Orientation.VERTICAL }));
    split.append(stack);
    win.set_child(split);

    // Page routing (`run-settings.sh sound`, gnome-control-center style) —
    // used at launch AND by later invocations via the command-line handler.
    selectPageById = (id) => {
        const idx = PAGES.findIndex((p) => p.id === `${id}`.toLowerCase());
        if (idx >= 0) nav.select_row(nav.get_row_at_index(idx));
    };

    // Open on Displays (the shell's flagship page) by default.
    nav.select_row(nav.get_row_at_index(Math.max(0, PAGES.indexOf(displays))));

    win.present();
});

app.run(['the-settings', ...ARGV]);
