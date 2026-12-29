// Workspace Settings shell: unique GApplication (org.workspacedesktop.Settings),
// searchable sidebar, and lazy, crash-isolated page modules from pages/index.js.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { AskDialog } from './lib/dialog.js';
import { installUserTheme } from '../workspace-theme/theme.js';
import { holdClicks } from '../workspace-theme/clicks.js';

import { PAGES } from './pages/index.js';
import { findRows } from './lib/find-rows.js';
import { labOn } from './lib/labs.js';
import { activeConfig, clearCard } from './lib/widgets.js';
import { gamepadKnown, watchGamepads } from './lib/gamepads.js';

const WIDGET_ID = /^[a-z0-9](?:[a-z0-9-]{0,46}[a-z0-9])?$/;
function hasPlacedWidgets() {
    try {
        const dir = GLib.Dir.open(
            GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'widgets', 'desktop']),
            0
        );
        try {
            for (let name; (name = dir.read_name());) {
                if (name.endsWith('.json') && WIDGET_ID.test(name.slice(0, -5))) return true;
            }
        } finally {
            dir.close();
        }
    } catch { /* no desktop widgets folder */ }
    return false;
}

let _themeMonitor = null; // keeps the theme file watch alive

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());

// A question window takes its app id from here. Without it the window would be another
// app in the bars, named "gjs".
GLib.set_prgname('org.workspacedesktop.Settings');

// HANDLES_COMMAND_LINE so `run-settings.sh sound` reaches the PRIMARY
// instance even when Settings is already running: the remote invocation's
// arguments are forwarded and the existing window switches page.
const app = new Gtk.Application({
    application_id: 'org.workspacedesktop.Settings',
    flags: Gio.ApplicationFlags.HANDLES_COMMAND_LINE,
});
let win = null;
let selectPageById = null; // set once the window exists

function oops(message, title = 'Could not save') {
    try {
        new AskDialog({ message: title, detail: message }).show(win);
    } catch (e) {
        logError(e, 'workspace-settings: alert failed');
    }
}

/** The small "Labs" label of a feature that is not finished. */
function labBadge() {
    const badge = new Gtk.Label({ label: 'Labs', valign: Gtk.Align.CENTER, halign: Gtk.Align.START,
        tooltip_text: 'Not finished. It can change, break or go away.' });
    badge.add_css_class('settings-lab-badge');
    return badge;
}

/** Put the label next to the title of a Labs page. */
function markLab(widget) {
    const find = (w) => {
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
            if (c instanceof Gtk.Label && c.has_css_class('settings-page-title')) return c;
            const hit = find(c);
            if (hit) return hit;
        }
        return null;
    };
    const title = find(widget);
    if (!title) return;
    const header = title.get_parent();
    const before = title.get_prev_sibling();
    header.remove(title);
    const line = new Gtk.Box({ spacing: 10, hexpand: title.hexpand });
    title.hexpand = false;
    line.append(title);
    line.append(labBadge());
    header.insert_child_after(line, before);
}

// Crash-isolated page construction: one broken page must never take the app.
function buildPage(pageMod, ctx) {
    try {
        return pageMod.build(ctx);
    } catch (e) {
        logError(e, `workspace-settings: page '${pageMod.id}' failed to build`);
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

// Rows the overview and the launcher searches can open, from search-index.json:
// page id -> Map(row id -> { title, requires }). Read on the first request.
let rowIndex = null;
function knownRows() {
    if (rowIndex) return rowIndex;
    rowIndex = new Map();
    try {
        const [, bytes] = GLib.file_get_contents(GLib.build_filenamev([SELF_DIR, 'search-index.json']));
        for (const p of JSON.parse(new TextDecoder().decode(bytes)).pages ?? []) {
            rowIndex.set(p.id, new Map((p.rows ?? []).map((r) => [r.id, r])));
        }
    } catch (e) {
        logError(e, 'workspace-settings: search-index.json is unreadable');
    }
    return rowIndex;
}

app.connect('command-line', (_a, commandLine) => {
    // get_arguments() is the FULL argv: the page id is argv[1], an optional
    // row id argv[2] (`run-settings.sh bars bar-edge`). Only ids the pages and
    // search-index.json list are acted on; anything else opens nothing.
    const args = commandLine.get_arguments().slice(1);
    app.activate();
    if (args[0] && selectPageById) selectPageById(args[0], args[1] ?? null);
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
    win.add_css_class('workspace-settings');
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
        logError(e, 'workspace-settings: style.css failed to load (continuing unstyled)');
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
            try { fn(); } catch (e) { logError(e, 'workspace-settings: a page teardown threw'); }
        }
        teardowns.clear();
    };
    win.connect('close-request', () => {
        runTeardowns();
        return false; // let the close proceed
    });
    app.connect('shutdown', runTeardowns);

    const ctx = {
        getWindow: () => win, oops, onTeardown: (fn) => teardowns.add(fn),
        hasPage: id => PAGES.some(p => p.id === id),
        hasRow: (id, row) => knownRows().get(id)?.has(row) === true,
        openPage: (id, row) => selectPageById?.(id, row),
    };

    // --- content stack (pages lazily imported and built on first visit) ---
    const stack = new Gtk.Stack({
        hexpand: true,
        vexpand: true,
        transition_type: Gtk.StackTransitionType.CROSSFADE,
        transition_duration: 120,
    });
    let staged = false;
    let stackClosed = false;
    teardowns.add(() => { stackClosed = true; });
    const loadPage = (pageMod) => {
        if (pageMod._mod) return Promise.resolve(pageMod._mod);
        if (pageMod.build) {
            pageMod._mod = pageMod;
            return Promise.resolve(pageMod);
        }
        return (pageMod._loading ??= pageMod.load().then((m) => {
            pageMod._mod = m.default;
            return m.default;
        }));
    };
    const ensurePage = (pageMod) => {
        if (!stack.get_child_by_name(pageMod.id)) {
            if (pageMod._mod || pageMod.build) {
                const built = buildPage(pageMod._mod ?? pageMod, ctx);
                if (pageMod.lab) markLab(built);
                stack.add_named(built, pageMod.id);
            } else {
                const slot = new Gtk.Box({
                    orientation: Gtk.Orientation.VERTICAL,
                    hexpand: true,
                    vexpand: true,
                });
                stack.add_named(slot, pageMod.id);
                slot._loading = true;
                const ready = loadPage(pageMod).then((mod) => {
                    if (stackClosed || !win) return;
                    const built = buildPage(mod, ctx);
                    if (pageMod.lab) markLab(built);
                    built.hexpand = true;
                    built.vexpand = true;
                    slot.append(built);
                    return built;
                }).catch((e) => {
                    if (stackClosed || !win) return;
                    logError(e, `workspace-settings: page '${pageMod.id}' failed to load`);
                    const err = buildPage({ ...pageMod, build: () => { throw e; } }, ctx);
                    err.hexpand = true;
                    err.vexpand = true;
                    slot.append(err);
                }).finally(() => { slot._loading = false; });
                // What others ask of the page waits until it is there.
                for (const name of ['_openItem', 'offerModel'])
                    slot[name] = (id) => { ready.then((built) => built?.[name]?.(id)).catch(logError); };
            }
        }
        // A staged page paints its own sections over several frames. A
        // crossfade would hide its first frame and keep its work alive on exit.
        const fade = !staged && !pageMod.staged;
        stack.set_visible_child_full(pageMod.id, fade ? stack.transition_type : Gtk.StackTransitionType.NONE);
        staged = pageMod.staged;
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
    holdClicks(Gtk, results);

    // Game controller is in the sidebar once one is connected, was set up here
    // before, or somebody opened the page by name.
    let gamepadSeen = gamepadKnown();
    let stopWatching = null;
    const showGamepad = () => {
        if (gamepadSeen) return;
        gamepadSeen = true;
        stopWatching?.();
        stopWatching = null;
        nav.invalidate_filter();
        nav.invalidate_headers();
    };
    if (!gamepadSeen) {
        stopWatching = watchGamepads((pads) => { if (pads?.length) showGamepad(); });
        teardowns.add(() => stopWatching?.());
    }

    // A Labs page is in the sidebar while its feature is on, or once somebody
    // opened it by name.
    const opened = new Set();
    let labs = {};
    const readLabs = () => {
        const doc = activeConfig();
        const placed = hasPlacedWidgets();
        labs = Object.fromEntries(PAGES.filter((p) => p.lab).map((p) => [p.lab, labOn(doc, p.lab, placed)]));
    };
    readLabs();
    const shown = (p) => (!p.whenGamepad || gamepadSeen) && (!p.lab || labs[p.lab] || opened.has(p.lab));
    ctx.labsChanged = () => {
        const row = nav.get_selected_row();
        const top = () => row?.compute_bounds(nav)[1]?.get_y() ?? 0;
        const before = top();
        opened.clear();
        readLabs();
        nav.invalidate_filter();
        nav.invalidate_headers();
        // Rows came or went above it. Keep the selected row where it is.
        let frames = 0;
        nav.add_tick_callback(() => {
            const moved = top() - before;
            if (moved === 0 && ++frames < 10) return true;
            navScroll.vadjustment.value += moved;
            return false;
        });
    };

    const nav = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.SINGLE });
    nav.add_css_class('navigation-sidebar');
    holdClicks(Gtk, nav);
    for (const pageMod of PAGES) {
        const row = new Gtk.ListBoxRow();
        const h = new Gtk.Box({ spacing: 0 });
        h.add_css_class('settings-nav-row');
        const icon = Gtk.Image.new_from_icon_name(pageMod.icon);
        h.append(icon);
        h.append(new Gtk.Label({ label: pageMod.title, xalign: 0, hexpand: true }));
        if (pageMod.lab) h.append(labBadge());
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
    let matches = [];
    nav.set_filter_func((row) => {
        const q = search.get_text().trim().toLowerCase();
        const p = row._page;
        if (!q) return shown(p);
        if (p.lab && !shown(p)) return false;
        return p.title.toLowerCase().includes(q) ||
            p.group.toLowerCase().includes(q) ||
            (p.keywords || []).some((k) => k.includes(q)) ||
            matches.some((m) => m.page === p);
    });
    const find = () => {
        const pages = PAGES.filter((p) => !p.lab || shown(p)).map((page) => ({
            page,
            rows: [...(knownRows().get(page.id)?.values() ?? [])].filter((r) => !r.requires || GLib.find_program_in_path(r.requires)),
        }));
        matches = findRows(pages, search.get_text().trim().toLowerCase());
        nav.invalidate_filter();
        nav.invalidate_headers();
        clearCard(results);
        for (const m of matches.slice(0, 8)) {
            const row = new Gtk.ListBoxRow();
            const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
            v.append(new Gtk.Label({ label: m.row.title, xalign: 0 }));
            const pg = new Gtk.Label({ label: m.page.title, xalign: 0 });
            pg.add_css_class('settings-search-result-page');
            v.append(pg);
            row.set_child(v);
            row._match = m;
            results.append(row);
        }
        results.set_visible(matches.length > 0);
    };
    results.connect('row-activated', (_l, row) => {
        if (row?._match) selectPageById(row._match.page.id, row._match.row.id);
    });
    // row-activated needs activatable rows; make clicks work via activate-on-single-click.
    results.set_activate_on_single_click(true);

    search.connect('search-changed', find);
    search.connect('activate', () => {
        find();   // Enter can come before the list has followed the last letters.
        const q = search.get_text().trim().toLowerCase();
        // A page of that name first, then the best setting, then a page with that keyword.
        const byName = PAGES.some((p) => p.title.toLowerCase().includes(q) && (!p.lab || shown(p)));
        if (q && !byName && matches.length) {
            selectPageById(matches[0].page.id, matches[0].row.id);
            return;
        }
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
        if (row?._page.whenGamepad) showGamepad();
        if (row?._page.lab && !shown(row._page)) {
            opened.add(row._page.lab);
            nav.invalidate_filter();
            nav.invalidate_headers();
        }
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
    // Scroll a row of the visible page into view and flash it in the accent,
    // for a row opened from a search. The row is the one whose title label
    // matches; a group title stands for its whole group. The page may not be
    // laid out yet, so this tries for about a second.
    let highlightSource = 0;
    let highlighted = null;
    const stopHighlight = () => {
        if (highlightSource) GLib.source_remove(highlightSource);
        highlightSource = 0;
        highlighted?.remove_css_class('settings-search-highlight');
        highlighted = null;
    };
    teardowns.add(stopHighlight);
    const findLabel = (w, want) => {
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
            if (c instanceof Gtk.Label && c.get_label().trim().toLowerCase() === want) return c;
            const hit = findLabel(c, want);
            if (hit) return hit;
        }
        return null;
    };
    // A page that fills part of itself in later (Displays waits for its screen
    // list) moves the row after the first scroll, so the row stays in view for
    // as long as it is lit, about 1.8 s. A scroll by the user ends that.
    const HIGHLIGHT_TICKS = 30;
    const highlightRow = (pageWidget, title) => {
        stopHighlight();
        let tries = 0;
        let ticks = 0;
        let setTo = null;
        let userScrolled = false;
        highlightSource = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 60, () => {
            if (closed) {
                highlightSource = 0;
                return GLib.SOURCE_REMOVE;
            }
            // The first visit loads the page. Its rows come after that.
            if (pageWidget._loading) return GLib.SOURCE_CONTINUE;
            if (!highlighted) {
                const label = findLabel(pageWidget, title.toLowerCase());
                let target = label;
                for (let w = label; w && w !== pageWidget; w = w.get_parent()) {
                    if (w.has_css_class('settings-row')) {
                        target = w;
                        break;
                    }
                    if (w.has_css_class('settings-group-title')) target = w.get_parent();
                }
                const h = target?.get_height() ?? 0;
                if ((!target || h <= 0) && ++tries < 20) return GLib.SOURCE_CONTINUE;
                if (!target || h <= 0) {
                    highlightSource = 0;
                    return GLib.SOURCE_REMOVE;
                }
                target.add_css_class('settings-search-highlight');
                highlighted = target;
            }
            const target = highlighted;
            let scroller = target.get_parent();
            while (scroller && !(scroller instanceof Gtk.ScrolledWindow)) scroller = scroller.get_parent();
            if (scroller && !userScrolled) {
                const adj = scroller.get_vadjustment();
                if (setTo !== null && Math.abs(adj.get_value() - setTo) > 1) {
                    userScrolled = true;
                } else {
                    const h = target.get_height();
                    const [ok, , y] = target.translate_coordinates(scroller.get_child(), 0, 0);
                    if (ok && h > 0) {
                        adj.set_value(Math.max(0, y - (adj.get_page_size() - h) / 3));
                        setTo = adj.get_value();
                    }
                }
            }
            if (++ticks < HIGHLIGHT_TICKS) return GLib.SOURCE_CONTINUE;
            highlightSource = 0;
            highlighted?.remove_css_class('settings-search-highlight');
            highlighted = null;
            return GLib.SOURCE_REMOVE;
        });
    };
    selectPageById = (id, rowId = null) => {
        const pageId = `${id}`.toLowerCase();
        const idx = PAGES.findIndex((p) => p.id === pageId);
        if (idx < 0) return;
        const row = nav.get_row_at_index(idx);
        nav.select_row(row);
        revealRow(row);
        const target = rowId === null ? null : knownRows().get(pageId)?.get(`${rowId}`);
        const pageWidget = stack.get_child_by_name(pageId);
        if (target && pageWidget) highlightRow(pageWidget, target.label ?? target.title);
        // A page of things (the widgets) can open one of them by its id.
        else if (rowId !== null) pageWidget?._openItem?.(`${rowId}`);
        return pageWidget;
    };

    // Open on Displays (the shell's flagship page) by default.
    nav.select_row(nav.get_row_at_index(Math.max(0, PAGES.findIndex((p) => p.id === 'displays'))));

    win.present();
});

// runAsync, not run: displays.js has a top-level await, so this module runs inside
// a promise job. A blocking run() there keeps every later promise from continuing,
// and the pages wait forever for answers they already have.
await app.runAsync(['workspace-settings', ...ARGV]);
