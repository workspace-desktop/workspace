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
import dns from './pages/dns.js';
import sound from './pages/sound.js';
import power from './pages/power.js';
import keyboard from './pages/keyboard.js';
import mouse from './pages/mouse.js';
import apps from './pages/apps.js';
import datetime from './pages/datetime.js';
import users from './pages/users.js';
import privacy from './pages/privacy.js';
import about from './pages/about.js';
import startup from './pages/startup.js';
import profiles from './pages/profiles.js';
import extensions from './pages/extensions.js';
import fonts from './pages/fonts.js';
import virusScanning from './pages/virus-scanning.js';
import usbSecurity from './pages/usb-security.js';
import systemSnapshots from './pages/system-snapshots.js';

// Sidebar order (groups appear in first-page order).
const PAGES = [
    network, dns, bluetooth,
    displays, appearance, fonts, bars, extensions, profiles, multitasking, notifications,
    sound, power, keyboard, mouse,
    virusScanning, usbSecurity, systemSnapshots,
    apps, startup, datetime, users, privacy, about,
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
    // Default size clamped to the (logical) monitor: at 150% scale a small
    // screen has less logical space than our old 1040×700 default assumed.
    let defW = 1040;
    let defH = 700;
    try {
        const mon = Gdk.Display.get_default()?.get_monitors()?.get_item(0);
        const geo = mon?.get_geometry?.();
        if (geo?.width > 0) {
            defW = Math.min(defW, Math.max(560, geo.width - 80));
            defH = Math.min(defH, Math.max(420, geo.height - 80));
        }
    } catch (e) { /* no monitor info: keep defaults */ }
    win = new Gtk.ApplicationWindow({
        application: app,
        title: 'Settings',
        default_width: defW,
        default_height: defH,
    });
    win.add_css_class('theshell-settings');
    // Themed cog everywhere the window surfaces (alt-tab, docks, previews).
    try { win.set_icon_name('preferences-system'); } catch (e) { /* theme-less env */ }
    // DETERMINISTIC window controls: the default titlebar takes its button set
    // from gtk-decoration-layout, which comes from whatever environment the app
    // happens to run in (host portal when nested, nothing on a bare TTY) — the
    // close button literally disappeared under some combinations (user report).
    // Pin the layout for THIS app so a close button always exists; our CSS
    // rounds it regardless of the underlying widget theme.
    try {
        const gs = Gtk.Settings.get_default();
        if (gs) gs.gtk_decoration_layout = ':close';
    } catch (e) { /* keep whatever the environment provides */ }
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

    // Page teardown. `Gtk.Widget::destroy` is NOT usable for this in GJS: it is
    // emitted from dispose, and the JS wrapper holds a reference, so it does not
    // fire when the window closes — it fires whenever the GC gets around to it,
    // if ever. Pages that poll or hold a bus subscription therefore register
    // here instead, and the window drives teardown on close-request.
    const teardowns = new Set();
    const runTeardowns = () => {
        for (const fn of teardowns) {
            try { fn(); } catch (e) { logError(e, 'the-settings: a page teardown threw'); }
        }
        teardowns.clear();
    };
    win.connect('close-request', () => {
        runTeardowns();
        return false; // let the close proceed
    });
    app.connect('shutdown', runTeardowns);

    const ctx = { getWindow: () => win, oops, onTeardown: (fn) => teardowns.add(fn) };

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
    sidebar.set_size_request(200, -1);

    const search = new Gtk.SearchEntry({ placeholder_text: 'Search settings' });
    search.add_css_class('settings-search');
    sidebar.append(search);

    // Deep-search results: individual SETTINGS inside pages (from each page's
    // static `sections` index), GNOME-style — "Refresh Rate · Displays".
    const results = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.NONE, visible: false });
    results.add_css_class('settings-search-results');
    sidebar.append(results);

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
    const rebuildResults = () => {
        let child = results.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            results.remove(child);
            child = next;
        }
        const q = search.get_text().trim().toLowerCase();
        if (!q) {
            results.set_visible(false);
            return;
        }
        const matches = [];
        for (const p of PAGES) {
            for (const s of (p.sections || [])) {
                const hay = [s.title, ...(s.keywords || [])].join(' ').toLowerCase();
                if (hay.includes(q)) matches.push({ page: p, setting: s.title });
                if (matches.length >= 8) break;
            }
            if (matches.length >= 8) break;
        }
        for (const m of matches) {
            const row = new Gtk.ListBoxRow();
            const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
            v.append(new Gtk.Label({ label: m.setting, xalign: 0 }));
            const pg = new Gtk.Label({ label: m.page.title, xalign: 0 });
            pg.add_css_class('settings-search-result-page');
            v.append(pg);
            row.set_child(v);
            row._page = m.page;
            results.append(row);
        }
        results.set_visible(matches.length > 0);
    };
    results.connect('row-activated', (_l, row) => {
        if (row?._page) {
            const idx = PAGES.indexOf(row._page);
            if (idx >= 0) nav.select_row(nav.get_row_at_index(idx));
        }
    });
    // row-activated needs activatable rows; make clicks work via activate-on-single-click.
    results.set_activate_on_single_click(true);

    search.connect('search-changed', () => {
        nav.invalidate_filter();
        nav.invalidate_headers();
        rebuildResults();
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
        if (isNarrow) sidebarRevealer.set_reveal_child(false);
        if (row) ensurePage(row._page);
    });

    const navScroll = new Gtk.ScrolledWindow({ vexpand: true });
    navScroll.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    navScroll.set_child(nav);
    sidebar.append(navScroll);

    // Adaptive layout, GNOME-style: below ~660 logical px the sidebar
    // collapses behind a hamburger (small screens at 150% scale have less
    // logical width than the two-pane layout needs). Picking a page while
    // collapsed re-hides the sidebar.
    const sidebarRevealer = new Gtk.Revealer({
        transition_type: Gtk.RevealerTransitionType.SLIDE_RIGHT,
        reveal_child: true,
        child: sidebar,
    });
    const hamburger = new Gtk.Button({ icon_name: 'open-menu-symbolic', halign: Gtk.Align.START });
    hamburger.add_css_class('flat');
    hamburger.set_tooltip_text('Pages');
    const narrowBar = new Gtk.Box({ visible: false });
    narrowBar.append(hamburger);
    const contentCol = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true });
    contentCol.append(narrowBar);
    contentCol.append(stack);

    let isNarrow = false;
    hamburger.connect('clicked', () =>
        sidebarRevealer.set_reveal_child(!sidebarRevealer.get_reveal_child()));
    const updateAdaptive = (w) => {
        const narrow = w > 0 && w < 660;
        if (narrow === isNarrow) return;
        isNarrow = narrow;
        narrowBar.set_visible(narrow);
        sidebarRevealer.set_reveal_child(!narrow);
    };
    // Breakpoint on the MONITOR's logical width, not the window's: GTK never
    // lets the window shrink below its natural minimum, so the window width
    // alone can never fall under the breakpoint (chicken and egg). Re-measured
    // when the window maps, when its surface enters or leaves a monitor, and
    // when that monitor's geometry or the monitor list changes. This replaced
    // a 500 ms poll that woke the process for as long as Settings was open.
    // (GdkSurface::layout proved unreliable under the nested compositor.)
    const measureAdaptive = () => {
        if (!win) return;
        let w = 0;
        try {
            const surface = win.get_surface();
            const mon = surface
                ? Gdk.Display.get_default()?.get_monitor_at_surface?.(surface)
                : null;
            w = mon?.get_geometry?.()?.width || 0;
            watchMonitor(mon);
        } catch (e) { /* not mapped yet */ }
        updateAdaptive(w || win.get_width());
    };
    // The monitor whose geometry decides the breakpoint, and its handler.
    let watchedMon = null;
    let watchedMonSig = 0;
    const watchMonitor = (mon) => {
        if (mon === watchedMon) return;
        if (watchedMon && watchedMonSig) watchedMon.disconnect(watchedMonSig);
        watchedMon = mon || null;
        watchedMonSig = watchedMon
            ? watchedMon.connect('notify::geometry', measureAdaptive)
            : 0;
    };
    // Surface handlers live as long as the surface: GTK makes a new one each
    // time the window is realized, so connect on realize.
    win.connect('realize', () => {
        const surface = win.get_surface();
        if (!surface) return;
        surface.connect('enter-monitor', measureAdaptive);
        surface.connect('leave-monitor', measureAdaptive);
    });
    win.connect('map', measureAdaptive);
    // Without a monitor the window width decides; GTK updates default-width
    // as the window is resized.
    win.connect('notify::default-width', measureAdaptive);
    // Monitor enter can land just after map on Wayland: measure once more
    // when the first frame is out. One-shot, not a poll.
    // Teardown removes the timer, so it never measures a closed window.
    let mapTimer = 0;
    win.connect('map', () => {
        if (mapTimer) GLib.source_remove(mapTimer);
        mapTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 500, () => {
            mapTimer = 0;
            measureAdaptive();
            return GLib.SOURCE_REMOVE;
        });
    });
    const monitors = Gdk.Display.get_default()?.get_monitors?.();
    const monitorsSig = monitors ? monitors.connect('items-changed', measureAdaptive) : 0;
    ctx.onTeardown(() => {
        if (mapTimer) GLib.source_remove(mapTimer);
        mapTimer = 0;
        watchMonitor(null);
        if (monitors && monitorsSig) monitors.disconnect(monitorsSig);
    });

    const split = new Gtk.Box({ spacing: 0 });
    split.append(sidebarRevealer);
    const splitSep = new Gtk.Separator({ orientation: Gtk.Orientation.VERTICAL });
    splitSep.add_css_class('settings-split-sep');
    split.append(splitSep);
    split.append(contentCol);
    win.set_child(split);

    // Page routing (`run-settings.sh sound`, gnome-control-center style) —
    // used at launch AND by later invocations via the command-line handler.
    // A page opened by name can sit below the sidebar's fold (Keyboard on a short
    // window): scroll its row into view once the sidebar has a size, so the
    // sidebar shows where you are. Tries for about a second, then gives up. The
    // timer goes when the window closes; `closed` keeps a late tick from touching
    // the closed window.
    let revealSource = 0;
    let closed = false;
    const stopReveal = () => {
        if (revealSource) GLib.source_remove(revealSource);
        revealSource = 0;
    };
    // Through the page teardowns: they run on close-request and on app shutdown.
    teardowns.add(() => {
        closed = true;
        stopReveal();
    });
    const revealRow = (row) => {
        stopReveal();
        if (closed || !row) return;
        let tries = 0;
        revealSource = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 50, () => {
            if (closed) {
                revealSource = 0;
                return GLib.SOURCE_REMOVE;
            }
            const adj = navScroll.get_vadjustment();
            const h = row.get_height();
            if ((h <= 0 || adj.get_page_size() <= 0) && ++tries < 20) return GLib.SOURCE_CONTINUE;
            revealSource = 0;
            const [ok, , y] = row.translate_coordinates(nav, 0, 0);
            if (!ok || h <= 0) return GLib.SOURCE_REMOVE;
            const top = adj.get_value();
            const page = adj.get_page_size();
            if (y < top) adj.set_value(y);
            else if (y + h > top + page) adj.set_value(y + h - page);
            return GLib.SOURCE_REMOVE;
        });
    };
    selectPageById = (id) => {
        const idx = PAGES.findIndex((p) => p.id === `${id}`.toLowerCase());
        if (idx < 0) return;
        const row = nav.get_row_at_index(idx);
        nav.select_row(row);
        revealRow(row);
    };

    // Open on Displays (the shell's flagship page) by default.
    nav.select_row(nav.get_row_at_index(Math.max(0, PAGES.indexOf(displays))));

    win.present();
});

// runAsync, not run: displays.js has a top-level await, so this module runs inside
// a promise job. A blocking run() there keeps every later promise from continuing,
// and the pages wait forever for answers they already have.
await app.runAsync(['the-settings', ...ARGV]);
