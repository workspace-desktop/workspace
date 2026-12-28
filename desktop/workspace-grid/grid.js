#!/usr/bin/env -S gjs -m
//
// workspace-grid — the paginated APP GRID (M4), GNOME-style.
//
// A fullscreen overlay layer surface showing:
//   - the search field, where the window picker draws its own;
//   - a see-through band over the WORKSPACE ROW the Core draws under the search
//     field (the live workspaces, shrunk, GNOME's app grid): drag an app onto a
//     workspace to launch it THERE (the drop activates that workspace first, so the
//     new window maps onto it, GNOME's drag-to-workspace), or click one to switch to
//     it and leave. Overview1.GridLayout says where the band and each workspace
//     card are;
//   - a PAGINATED grid of every app the shell knows (native / Flatpak / Snap via
//     .desktop, AppImages from ~/Applications — the launcher's shared discovery),
//     sortable A→Z / newest / oldest / CUSTOM. Custom mode is drag-to-arrange:
//     drop an app on another app to make a FOLDER (GNOME-style), drop on a folder to
//     file it, drag before a cell to reorder. Right-click for the same actions.
//     Arrangement persists in ~/.local/state/workspace/grid/layout.json.
//
// Process model: a UNIQUE GApplication (org.workspacedesktop.Grid), started on demand by the
// bar's app-grid button or by the Core (`--show`) when Overview1 enters stage 2. The
// first spawn shows the grid; a later spawn while it runs lands on that instance,
// where a bare one TOGGLES visibility and `--show` only shows. The dock button
// calls the `toggle` action over D-Bus instead while a grid runs. `--prewarm` (the
// Core when the overview opens, the dock button on hover) starts it hidden and
// ready: window, first page and one frame nobody sees (see prewarm). After its
// idle timeout closed (5 minutes, 60 s in low memory mode or when it was never
// shown, never with shell.keepGridLoaded; lifecycle.js) the process exits, and
// the next open starts a new one. A cold start reads the app list from a cache
// (cache-io.js) and scans after its first frame.
// The overview coordinates through org.workspacedesktop.Overview1: showing the grid asks the
// Core for the APP_GRID stage (blurred backdrop and the workspace row behind us),
// hiding returns to HIDDEN; a StateChanged from elsewhere (double-Super) shows/hides
// us remotely. The Core draws our fade and slide in step with its own motion, so
// the window itself stays opaque and still; after a hide it stays mapped until the
// Core's fade-out is over.
//
// Run inside the Core's session:  ./run-grid.sh   (or spawn org.workspacedesktop.Grid twice)

import { mark, onTraceSignal, shotWidget, tracing } from './trace.js';
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { installUserTheme } from '../workspace-theme/theme.js';
import { onAccentChange } from '../workspace-theme/accent-icons.js';
import { resolveConfigPath } from '../workspace-theme/config-path.js';
import { readSearchField, searchFieldCss } from '../workspace-theme/search-field.js';
import { GRID_CSS, SORT_BAR_TOP } from './style.js';

let _themeMonitor = null; // keeps the theme file watch alive

import GObject from 'gi://GObject';
import system from 'system';

import Graphene from 'gi://Graphene';
// Loaded for its side effect: GJS hands a draw func a cairo context only once
// the cairo module is in.
import 'cairo';

import { discoverApps, launchingFrom, reportLaunchScreens } from '../workspace-launcher/apps.js';
import { rankApps } from '../workspace-launcher/app-search.js';
import {
    canIdleExit, gridIdleExitMs, keepGridLoaded, resolveInvocation,
} from './lifecycle.js';
import { lowMemoryMode } from '../workspace-theme/idle-exit.js';
import { sameEntries } from './app-cache.js';
import { appOf, currentFingerprint, entryOf, readCache, writeCache } from './cache-io.js';
import * as IconCache from './icon-cache.js';
import { cellSize, gridShape, SPACING } from './shape.js';
import { buildGridInspection, exportGridInspector } from './inspect.js';

mark('modules-loaded');
const LayerShell = await import('gi://Gtk4LayerShell')
    .then((m) => m.default)
    .catch(() => null);

// ---- Persistent layout -------------------------------------------------------------

const STATE_DIR = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'grid']);
const STATE_PATH = GLib.build_filenamev([STATE_DIR, 'layout.json']);
const SORTS = ['custom', 'alpha', 'newest', 'oldest'];

// Coerce a parsed `folders` map to the { fid: { name:string, apps:[string] } } shape
// every consumer assumes — a hand-edited layout.json with a null or non-object folder,
// or a non-array `apps`, must degrade to a valid folder, not crash the grid on open
// (the use sites run outside loadLayout's try/catch).
function sanitizeFolders(raw) {
    if (typeof raw !== 'object' || raw === null) return {};
    const out = {};
    for (const [fid, f] of Object.entries(raw)) {
        if (typeof f !== 'object' || f === null) continue;
        out[fid] = {
            name: typeof f.name === 'string' ? f.name : 'Folder',
            apps: Array.isArray(f.apps) ? f.apps.filter((id) => typeof id === 'string') : [],
        };
    }
    return out;
}

// { sort, order: ["app:<id>" | "folder:<fid>", …], folders: { fid: { name, apps: [ids] } } }
function loadLayout() {
    try {
        const [ok, bytes] = GLib.file_get_contents(STATE_PATH);
        if (!ok) throw new Error('unreadable');
        const raw = JSON.parse(new TextDecoder().decode(bytes));
        return {
            sort: SORTS.includes(raw.sort) ? raw.sort : 'alpha',
            order: Array.isArray(raw.order) ? raw.order.filter((t) => typeof t === 'string') : [],
            folders: sanitizeFolders(raw.folders),
        };
    } catch (e) {
        return { sort: 'alpha', order: [], folders: {} };
    }
}
function saveLayout(layout) {
    try {
        GLib.mkdir_with_parents(STATE_DIR, 0o755);
        GLib.file_set_contents(STATE_PATH, `${JSON.stringify(layout, null, 2)}\n`);
    } catch (e) {
        logError(e, 'workspace-grid: could not save layout.json');
    }
}

// ---- D-Bus (workspaces + overview coordination) --------------------------------------

const WorkspacesProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.workspacedesktop.Workspaces1">
  <method name="Activate"><arg type="u" direction="in"/></method>
  <property name="ActiveWorkspace" type="u" access="read"/>
  <signal name="ActiveChanged"><arg type="u"/></signal>
  <signal name="WorkspacesChanged"><arg type="u"/></signal>
</interface></node>`);
const OverviewProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.workspacedesktop.Overview1">
  <method name="SetState"><arg type="u" direction="in"/><arg type="b" direction="in"/></method>
  <property name="State" type="u" access="read"/>
  <signal name="StateChanged"><arg type="u"/><arg type="d"/></signal>
</interface></node>`);

// GNOME-ish density: fewer, BIGGER cells, the icons are the interface. The page
// shape and icon size follow the room the grid has (shape.js, applyLayout).
let COLS = 8;
let ROWS = 3;
let PER_PAGE = COLS * ROWS;
let ICON = 96; // app icon px, GNOME's grid size where it fits
const folderMini = () => Math.round(ICON * 0.41); // 2x2 folder preview icons, in proportion

// ---- Layout from the Core ------------------------------------------------------------
//
// Overview1.GridLayout says where the search field, the workspace row, each workspace
// card in it and the icons go on our screen, so they line up with what the Core
// draws, and how long a stage change takes. Fetched on every open and when the
// workspaces change; until the first answer (or with an older Core) these defaults
// stand in, with no cards known.
const SCALARS = [
    'searchX', 'searchY', 'searchH', 'searchW', 'rowY', 'rowH', 'bodyY',
    'left', 'right', 'bottom', 'width', 'height', 'animMs', 'dark',
];
// `dark` is the overview's mode as the Core draws it (1 dark, 0 light), so the
// search field here matches the window picker's. An older Core sends none and
// the field stays dark, as that Core draws it.
let grid = {
    searchX: -1, searchY: 56, searchH: 36, searchW: 360, rowY: 110, rowH: 160, bodyY: 300,
    left: 0, right: 0, bottom: 0, width: 1920, height: 1080, animMs: 250, dark: 1, cards: null,
};
let applyLayout = () => {}; // set once the widgets exist
let applySearchMode = () => {}; // set once the search field's style exists
// What the sort bar and the page dots take, for the page area left between them.
const SORT_BAR_H = 32;
const DOTS_H = 12;

const okInt = (v) => Number.isInteger(v) && v >= 0 && v < 100000;

// Take a GridLayout answer (its a{si}) as the layout.
function takeLayout(m) {
    const next = { ...grid };
    for (const k of SCALARS) {
        if (okInt(m[k])) next[k] = m[k];
    }
    // The row's cards. An answer without them (an older Core) keeps
    // `null`: drops then launch as they would anywhere else.
    // One malformed card drops them all: a half-known row would switch
    // and launch on some workspaces and silently not on the rest.
    next.cards = null;
    if (okInt(m.cards) && m.cards <= 64) {
        const cards = [];
        for (let i = 0; i < m.cards; i++) {
            const c = { x: m[`cardX${i}`], y: m[`cardY${i}`], w: m[`cardW${i}`], h: m[`cardH${i}`] };
            if (![c.x, c.y, c.w, c.h].every(Number.isInteger)) {
                cards.length = 0;
                break;
            }
            cards.push(c);
        }
        if (cards.length === m.cards) next.cards = cards;
    }
    grid = next;
}

function fetchLayout() {
    Gio.DBus.session.call(
        'org.workspacedesktop.Core',
        '/org/workspacedesktop/Overview',
        'org.workspacedesktop.Overview1',
        'GridLayout',
        null,
        new GLib.VariantType('(a{si})'),
        Gio.DBusCallFlags.NONE,
        2000,
        null,
        (conn, res) => {
            try {
                takeLayout(conn.call_finish(res).deepUnpack()[0]);
                applySearchMode();
                applyLayout();
            } catch (e) {
                // Older Core or bus trouble: keep the last layout.
            }
        }
    );
}

// The first build waits for the layout (one round trip to the Core, a
// millisecond or two): built with the defaults, the pages would be cut again
// for the real screen right after the first frame, and the icons would jump.
// True when the answer came.
const LAYOUT_WAIT_MS = 250;
function fetchLayoutNow() {
    try {
        const r = Gio.DBus.session.call_sync(
            'org.workspacedesktop.Core', '/org/workspacedesktop/Overview', 'org.workspacedesktop.Overview1', 'GridLayout',
            null, new GLib.VariantType('(a{si})'), Gio.DBusCallFlags.NONE, LAYOUT_WAIT_MS, null);
        takeLayout(r.deepUnpack()[0]);
        return true;
    } catch (e) {
        return false; // Older Core or bus trouble: the defaults, fixed by the next answer.
    }
}

// The workspace whose card in the Core's row is under (x, y) in our window: its
// index, -1 for none, or null while the Core has not said where the cards are.
function cardAt(x, y) {
    if (!grid.cards) return null;
    return grid.cards.findIndex((c) => x >= c.x && x < c.x + c.w && y >= c.y && y < c.y + c.h);
}

// The Core opens an app on the grid's screen, not the pointer's (see apps.js).
reportLaunchScreens();
const app = new Gtk.Application({
    application_id: 'org.workspacedesktop.Grid',
    flags: Gio.ApplicationFlags.HANDLES_COMMAND_LINE,
});
app.add_main_option(
    'show',
    0,
    GLib.OptionFlags.NONE,
    GLib.OptionArg.NONE,
    'Show the app grid if Overview1 is in the app grid stage',
    null
);
app.add_main_option(
    'prewarm',
    0,
    GLib.OptionFlags.NONE,
    GLib.OptionArg.NONE,
    'Get ready to show the app grid soon, without showing it',
    null
);

let initialized = false;
let win = null;
let visible = false;
let layout = null;
let apps = []; // discovery result
let byId = new Map();
let appsFresh = 0; // monotonic µs of the last discovery (cache window below)
let accentDirty = false; // accent changed while hidden; rescan before next open
let ws = null; // Workspaces1 proxy
let overview = null; // Overview1 proxy
let activeWs = 0; // the current workspace, followed through ActiveChanged
let overviewState = null; // last observed Overview1 stage
let rebuild = () => {};
let resetView = () => {}; // the per-open reset when the grid is already built (see show)
let resetSearch = () => {}; // empties the search field and its results (set in ensureWindow)
let inspectWindow = () => ({ pageCount: 0, currentPage: null, folderOpen: false, searchActive: false });
let gridBuilt = false; // pages exist from a previous open; show() resets instead of rebuilding
let weSetOverview = false;
let pendingLaunches = 0;
let shownOnce = false; // the grid was on screen at least once
let layoutFresh = false; // the layout was just fetched for the first build
let warmPaintPending = false; // the pre-warm frame is mapped (see prewarm)
let warmPainted = false; // the pre-warm frame was painted

// Read the live Overview1.State property directly because State sets
// EmitsChangedSignal=false and a cached proxy value can lag a remote --show.
function readOverviewState() {
    try {
        const r = Gio.DBus.session.call_sync(
            'org.workspacedesktop.Core',
            '/org/workspacedesktop/Overview',
            'org.freedesktop.DBus.Properties',
            'Get',
            new GLib.Variant('(ss)', ['org.workspacedesktop.Overview1', 'State']),
            new GLib.VariantType('(v)'),
            Gio.DBusCallFlags.NONE,
            250,
            null
        );
        const v = r.deep_unpack()[0].deep_unpack();
        return Number.isInteger(v) ? v : null;
    } catch (e) {
        return null;
    }
}

// `echo` = also drive the Core's Overview1 stage (false when we're FOLLOWING a
// StateChanged that already happened — echoing it back would loop).
// (Re)run discovery. Synchronous (Gio.AppInfo.get_all reads every XDG data dir), so
// callers keep it OFF the show path when a cached list exists — a stale cache
// refreshes in an idle after the grid is already on screen.
function refreshApps() {
    mark('discover-start');
    apps = discoverApps();
    byId = new Map(apps.map((a) => [a.id, a]));
    appsFresh = GLib.get_monotonic_time();
    mark('discover-end');
}

// The app list for a first frame: the cache when it matches the app folders
// (one stat per folder), else a scan. Either way the list is checked and the
// cache written after the first frame (rescan).
function loadApps() {
    const fingerprint = currentFingerprint();
    const cached = readCache(fingerprint);
    if (cached) {
        apps = cached.map(appOf);
        byId = new Map(apps.map((a) => [a.id, a]));
        appsFresh = GLib.get_monotonic_time();
        mark('apps-from-cache');
        afterFirstPaint(() => rescan(cached));
    } else {
        refreshApps();
        afterFirstPaint(() => writeCache(apps.map(entryOf), fingerprint));
    }
}

// Scan again; rebuild the pages and rewrite the cache only when the list
// changed (an entry edited in place leaves the folder stamps alone). `known`
// is the list as cached, when the current one came from the cache.
function rescan(known = null) {
    const fingerprint = currentFingerprint();
    const before = known ?? apps.map(entryOf);
    refreshApps();
    const after = apps.map(entryOf);
    const changed = !sameEntries(before, after);
    if (changed || known === null) writeCache(after, fingerprint);
    if (changed && gridBuilt) rebuild();
}

// Run `fn` from an idle after the window's next frame is painted. Work that
// the first frame does not need waits for this.
function afterFirstPaint(fn) {
    const hook = () => {
        const clock = win?.get_frame_clock();
        if (!clock) return false;
        const id = clock.connect('after-paint', () => {
            clock.disconnect(id);
            GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
                fn();
                return GLib.SOURCE_REMOVE;
            });
        });
        return true;
    };
    if (win && hook()) return;
    // Not realized yet: after the map, which comes with the first present.
    if (!win) {
        GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
            fn();
            return GLib.SOURCE_REMOVE;
        });
        return;
    }
    const mapId = win.connect('map', () => {
        win.disconnect(mapId);
        if (!hook()) fn();
    });
}

// The app list for an open: loaded on the first, checked again after the first
// frame when it is older than half a minute.
function prepareApps() {
    if (appsFresh === 0) {
        accentDirty = false;
        loadApps();
    } else if (accentDirty) {
        accentDirty = false;
        rescan();
    } else if (GLib.get_monotonic_time() - appsFresh > 30e6) {
        // Show the list we have at once; new installs appear a beat later
        // instead of freezing the click.
        afterFirstPaint(() => rescan());
    }
}

// After a hide the window stays mapped while the Core fades it out: the stage
// motion's length (GridLayout's animMs, which follows WORKSPACE_ANIMATION_SCALE)
// plus room for a late frame. A show in the meantime cancels the unmap.
const UNMAP_SLACK_MS = 350;
let unmapTimer = 0;
function cancelUnmap() {
    if (unmapTimer) {
        GLib.source_remove(unmapTimer);
        unmapTimer = 0;
    }
}

// Release GTK, icon, and Mesa GL memory once the app grid stays closed and
// unmapped for its idle timeout. Quick reopens within the window stay instant.
// `lowMemory` follows config.json `shell.lowMemory` through the theme watch.
let idleExitTimer = 0;
let lowMemory = false;
let keepLoaded = false;
function setShellConfig(shell) {
    const low = lowMemoryMode(shell);
    const keep = keepGridLoaded(shell);
    if (low === lowMemory && keep === keepLoaded) return;
    lowMemory = low;
    keepLoaded = keep;
    // An armed timer starts again with the new timeout. Turning "keep
    // loaded" off arms one when nothing else would.
    if (idleExitTimer || !keep) scheduleIdleExit();
}
const idleState = () => ({
    visible,
    unmapPending: unmapTimer !== 0 || warmPaintPending,
    pendingLaunches,
    overviewOpen: overviewState === 1 || overviewState === 2,
});
function cancelIdleExit() {
    if (idleExitTimer) {
        GLib.source_remove(idleExitTimer);
        idleExitTimer = 0;
    }
}
function scheduleIdleExit() {
    cancelIdleExit();
    if (!canIdleExit(idleState())) return;
    // A grid that was never on screen (a pre-warm nobody used, a --show that
    // came after stage 2 ended) has the short timeout.
    const ms = gridIdleExitMs({ keepLoaded, lowMemory, shown: shownOnce });
    if (ms === null) return;
    idleExitTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        idleExitTimer = 0;
        if (!canIdleExit(idleState())) {
            return GLib.SOURCE_REMOVE;
        }
        // Stage 2 may have begun while the timer ran, its StateChanged still in
        // flight. Quitting now would leave the Core showing an app grid nobody
        // draws, so ask the Core directly and stay to show it.
        if (readOverviewState() === 2) {
            show(false);
            weSetOverview = true;
            return GLib.SOURCE_REMOVE;
        }
        try {
            Gio.DBus.session.flush_sync(null);
        } catch (e) { /* best-effort */ }
        app.quit();
        return GLib.SOURCE_REMOVE;
    });
}

function show(echo = true) {
    ensureWindow();
    if (!win) return;
    cancelIdleExit();
    // Every open starts unfiltered, also one that comes back within the unmap
    // delay while the window is still mapped with the last query.
    resetSearch();
    // The first build fetched it already.
    if (!layoutFresh) fetchLayout();
    layoutFresh = false;
    prepareApps();
    // Keep previously built pages across reopens within the idle window.
    // Close any open folder and return to page 0 instead of rebuilding cells.
    if (gridBuilt) {
        resetView();
    } else {
        rebuild();
    }
    visible = true;
    shownOnce = true;
    afterFirstPaint(checkIcons);
    cancelUnmap();
    // Opaque and in place: the Core fades and slides us in with its stage motion.
    win.set_opacity(1);
    win.set_visible(true);
    mark('present');
    win.present();
    tracePaints();
    if (echo) {
        // Ask the Core for the APP_GRID stage (backdrop and workspace row behind us).
        // Fire-and-forget; an older Core rejects state 2 and the grid still works.
        weSetOverview = true;
        overview?.SetStateRemote(2, true, () => {});
    }
}
// Get ready for an open that is likely soon (the overview opened, the pointer
// is on the dock's app grid button): build the window and its first page, and
// paint one frame. The Core neither draws a grid surface nor gives it input
// outside the app grid stage (grid_put_away), so that frame is never seen; it
// sets up the GL renderer, the shaders, the fonts and the icon textures, which
// is most of a cold open. The window then unmaps and the grid waits for its
// idle exit.
function prewarm() {
    ensureWindow();
    if (!win) return;
    // The open can come a minute later, when the screens or the style have changed.
    layoutFresh = false;
    if (appsFresh === 0) prepareApps();
    if (!gridBuilt) rebuild();
    if (!shownOnce && !warmPainted && !visible && !warmPaintPending) {
        warmPaintPending = true;
        mark('warm-paint');
        win.set_visible(true);
        afterFirstPaint(checkIcons);
        afterFirstPaint(() => {
            warmPaintPending = false;
            warmPainted = true;
            // A show() during the frame keeps the window mapped.
            if (!visible) win.set_visible(false);
            mark('warm-done');
            scheduleIdleExit();
        });
    }
    scheduleIdleExit();
}

// With WORKSPACE_GRID_TRACE: a mark for each frame painted in the next two
// seconds, to see when the first frame and the last one of an open land.
let tracePaintSub = 0;
let traceOpens = 0;
function tracePaints(noShots = false) {
    if (!tracing || tracePaintSub) return;
    const clock = win.get_frame_clock();
    if (!clock) {
        const id = win.connect('map', () => {
            win.disconnect(id);
            tracePaints();
        });
        return;
    }
    let n = 0;
    const open = ++traceOpens;
    tracePaintSub = clock.connect('after-paint', () => {
        mark(`paint-${++n}`);
        if (n !== 1 || noShots) return;
        // Before any idle work queued for after the first frame.
        GLib.idle_add(GLib.PRIORITY_HIGH_IDLE, () => {
            shotWidget(Gtk, win.get_child(), `open${open}-first`);
            return GLib.SOURCE_REMOVE;
        });
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => {
            if (visible) shotWidget(Gtk, win.get_child(), `open${open}-later`);
            return GLib.SOURCE_REMOVE;
        });
    });
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 2000, () => {
        clock.disconnect(tracePaintSub);
        tracePaintSub = 0;
        return GLib.SOURCE_REMOVE;
    });
}
function hide(echo = true) {
    if (!win) return;
    visible = false;
    resetSearch();
    // The Core fades us out; unmap once that is over, unless a show() came first.
    cancelUnmap();
    cancelIdleExit();
    unmapTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, grid.animMs + UNMAP_SLACK_MS, () => {
        unmapTimer = 0;
        if (!visible) {
            win.set_visible(false);
            scheduleIdleExit();
        }
        return GLib.SOURCE_REMOVE;
    });
    if (echo && weSetOverview) {
        overview?.SetStateRemote(0, true, () => {});
    }
    weSetOverview = false;
}
function toggle() {
    if (visible) hide();
    else show();
}

// Switch to workspace `i`, then `launch` once the Core says it is current.
// Activate only queues the switch, so launching on its reply could still map the
// window on the workspace being left. Waits for the ActiveChanged for `i` (at
// once when `i` is already current), with a fallback after two seconds so a lost
// signal never swallows the launch.
const ACTIVATE_WAIT_MS = 2000;
function launchOnWorkspace(i, launch) {
    if (i === activeWs) {
        launch();
        return;
    }
    pendingLaunches += 1;
    let done = false;
    let timer = 0;
    let sub = 0;
    const finish = () => {
        if (done) return;
        done = true;
        pendingLaunches = Math.max(0, pendingLaunches - 1);
        if (sub) ws.disconnectSignal(sub);
        if (timer) GLib.source_remove(timer);
        try {
            launch();
        } finally {
            if (!idleExitTimer && canIdleExit(idleState())) {
                scheduleIdleExit();
            }
        }
    };
    sub = ws.connectSignal('ActiveChanged', (_p, _s, [id]) => {
        if (id === i) finish();
    });
    timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ACTIVATE_WAIT_MS, () => {
        timer = 0;
        finish();
        return GLib.SOURCE_REMOVE;
    });
    ws.ActivateRemote(i, () => {});
}

// ---- UI building ----------------------------------------------------------------------

// The screen scale the icons are cached for (icon-cache.js iconScale).
let iconScale = 1;
// Icons on built cells that the icon cache has not checked yet in this process.
let iconsToCheck = [];
const iconsChecked = new Set();

function appIcon(a, size) {
    // The pre-scaled copy from the icon cache when there is one (always at
    // the page icon size; a folder's small preview shows it downscaled), else
    // the theme's icon. Icon-less entries (AppImages carry no icon without
    // unpacking) share one generic-executable placeholder.
    const texture = a.icon ? IconCache.cachedTexture(a.icon, ICON, iconScale) : null;
    let img;
    if (texture) img = Gtk.Image.new_from_paintable(texture);
    else if (a.icon) img = Gtk.Image.new_from_gicon(a.icon);
    else img = Gtk.Image.new_from_icon_name('application-x-executable');
    img.set_pixel_size(size);
    if (a.icon) {
        const key = a.icon.to_string();
        if (key && !iconsChecked.has(key)) {
            iconsChecked.add(key);
            iconsToCheck.push(a.icon);
        }
    }
    return img;
}

// Hand the icons of newly built cells to the icon cache, after the frame
// that shows them. A new page size starts the checks over.
function checkIcons() {
    if (!iconsToCheck.length || !win?.get_realized()) return;
    IconCache.refresh(iconsToCheck, ICON, iconScale, win.get_renderer());
    iconsToCheck = [];
}

// The grid's display entries for the CURRENT sort: folder tokens first (creation
// order), then loose apps per the mode; custom follows layout.order with unknown
// (new) apps appended A→Z.
function displayEntries() {
    const folderTokens = Object.keys(layout.folders).map((fid) => `folder:${fid}`);
    const inFolders = new Set(
        Object.values(layout.folders).flatMap((f) => (Array.isArray(f.apps) ? f.apps : []))
    );
    const loose = apps.filter((a) => !inFolders.has(a.id));

    if (layout.sort === 'custom') {
        const known = new Set(layout.order);
        const ordered = layout.order.filter((t) =>
            t.startsWith('folder:') ? layout.folders[t.slice(7)] : byId.has(t) && !inFolders.has(t)
        );
        const newcomers = [
            ...folderTokens.filter((t) => !known.has(t)),
            ...loose.map((a) => a.id).filter((id) => !known.has(id)),
        ];
        return [...ordered, ...newcomers];
    }
    const cmp = {
        alpha: (a, b) => a.name.toLowerCase().localeCompare(b.name.toLowerCase()),
        newest: (a, b) => b.mtime - a.mtime,
        oldest: (a, b) => a.mtime - b.mtime,
    }[layout.sort];
    return [...folderTokens, ...loose.sort(cmp).map((a) => a.id)];
}

function persistCustomOrder(entries) {
    layout.sort = 'custom';
    layout.order = entries;
    saveLayout(layout);
}

function folderOf(appId) {
    for (const [fid, f] of Object.entries(layout.folders)) {
        if (Array.isArray(f.apps) && f.apps.includes(appId)) return fid;
    }
    return null;
}

function makeFolder(seedIds, name = null) {
    let fid = `f${Date.now() % 1000000}`;
    while (layout.folders[fid]) fid += 'x';
    layout.folders[fid] = { name: name || 'Folder', apps: [...new Set(seedIds)] };
    // In custom order, the folder takes the first seed's slot.
    const first = layout.order.indexOf(seedIds[0]);
    layout.order = layout.order.filter((t) => !seedIds.includes(t));
    if (first >= 0) layout.order.splice(Math.min(first, layout.order.length), 0, `folder:${fid}`);
    else layout.order.push(`folder:${fid}`);
    saveLayout(layout);
}

function ensureInitialized() {
    if (initialized) return false;
    initialized = true;
    app.hold();

    ws = WorkspacesProxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces');
    overview = OverviewProxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Overview');
    activeWs = ws.ActiveWorkspace ?? 0;
    overviewState = Number.isInteger(overview.State) ? overview.State : null;
    // The cards are drawn smaller for the workspaces that are not current, and
    // the row changes with the count: ask for the layout again.
    ws.connectSignal('ActiveChanged', (_p, _s, [id]) => {
        activeWs = id;
        if (visible) fetchLayout();
    });
    ws.connectSignal('WorkspacesChanged', () => {
        if (visible) fetchLayout();
    });
    // A new mode, scale, rotation or primary screen moves the row and resizes
    // this window: ask again while open, so clicks and drops land where the Core
    // draws. Kept for the process's life, like the other subscriptions.
    Gio.DBus.session.signal_subscribe(
        'org.workspacedesktop.Core',
        'org.workspacedesktop.Outputs1',
        'Changed',
        '/org/workspacedesktop/Outputs',
        null,
        Gio.DBusSignalFlags.NONE,
        () => {
            if (visible) fetchLayout();
        }
    );
    // Double-Super (TTY sessions) / other clients drive the stage remotely: FOLLOW
    // every transition without echoing it back (the stage is already where it
    // should be; an echo would ping-pong).
    overview.connectSignal('StateChanged', (_p, _s, [state]) => {
        overviewState = state;
        // An open overview may lead to the app grid: no idle exit meanwhile,
        // and a fresh countdown once it closes.
        if (!visible) {
            if (state === 0) scheduleIdleExit();
            else cancelIdleExit();
        }
        if (state === 2 && !visible) {
            show(false);
            weSetOverview = true; // OUR Esc/hide must still return the stage to HIDDEN
        } else if (state === 2) {
            // Our own SetState landed. The Core maps the overview dash with the stage
            // change, which can move the row, so ask again now.
            fetchLayout();
        } else if (state !== 2 && visible) {
            hide(false);
        }
    });
    return true;
}

// Build the layer-shell window, CSS, theme watch, and widget tree lazily on
// first show, so a --show that arrives after stage 2 ended never allocates a
// GL context, icon theme caches, or widgets.
function ensureWindow() {
    if (win) return;
    mark('window-start');
    if (!layout) layout = loadLayout();
    layoutFresh = fetchLayoutNow();
    iconScale = IconCache.iconScale();
    mark('layout-fetched');

    win = new Gtk.ApplicationWindow({ application: app, title: 'Applications' });
    if (LayerShell && LayerShell.is_supported()) {
        LayerShell.init_for_window(win);
        LayerShell.set_namespace(win, 'workspace-grid');
        LayerShell.set_layer(win, LayerShell.Layer.OVERLAY);
        for (const e of ['TOP', 'BOTTOM', 'LEFT', 'RIGHT']) {
            LayerShell.set_anchor(win, LayerShell.Edge[e], true);
        }
        // EXCLUSIVE, not ON_DEMAND: this is a modal overlay (typing goes to it,
        // Esc closes it), and the compositor treats only exclusive layers as
        // modal owners of the keyboard. An on-demand layer gets the keyboard when
        // it maps or is clicked and gives it back when a window is clicked — right
        // for a bar or the wallpaper's edit HUD, wrong for a full-screen overlay.
        LayerShell.set_keyboard_mode(win, LayerShell.KeyboardMode.EXCLUSIVE);
        LayerShell.set_exclusive_zone(win, -1);
    }

    const css = new Gtk.CssProvider();
    css.load_from_string(GRID_CSS);
    // The search field in the overview's mode, as the Core reports it in each
    // layout answer. Reloaded only when the mode changes.
    const searchCss = new Gtk.CssProvider();
    let searchDark = grid.dark !== 0;
    searchCss.load_from_string(searchFieldCss(readSearchField(GLib, searchDark), 'grid-search'));
    applySearchMode = () => {
        const dark = grid.dark !== 0;
        if (dark === searchDark) return;
        searchDark = dark;
        searchCss.load_from_string(searchFieldCss(readSearchField(GLib, dark), 'grid-search'));
    };
    const display = Gdk.Display.get_default();
    if (display) {
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        Gtk.StyleContext.add_provider_for_display(display, searchCss, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib }, { translucent: true, onShell: setShellConfig });
        _themeMonitor.push({
            cancel: onAccentChange(() => {
                iconsChecked.clear();
                iconsToCheck = [];
                if (visible) {
                    accentDirty = false;
                    rescan();
                } else if (appsFresh > 0) {
                    accentDirty = true;
                }
            }),
        });
    }
    win.add_css_class('workspace-grid-window');
    mark('css-theme-done');

    // The grid surface fills the whole output (exclusive_zone -1); the Core draws
    // the bars over it and gives them their clicks. Everything is placed from Overview1.GridLayout (applyLayout below) so the
    // search field sits where the window picker draws its own and the band over
    // the Core's workspace row lines up with the row.
    const root = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 0 });
    win.set_child(root);

    // --- search ------------------------------------------------------------------
    // GNOME keeps the search field on the app grid too — same spot as the
    // overview's pill, but THIS one is real: it captures typing anywhere on
    // the grid, filters live, Enter launches the top hit. Its box has the
    // field's exact height, so the rows below start where the Core expects.
    // Placed at the Core's searchX, so it sits exactly on the picker's search
    // field while the two cross-fade.
    const searchBox = new Gtk.Box({ halign: Gtk.Align.START, valign: Gtk.Align.START });
    const search = new Gtk.SearchEntry({
        placeholder_text: 'Type to search',
        halign: Gtk.Align.START,
        valign: Gtk.Align.CENTER,
        width_request: 360,
    });
    search.add_css_class('grid-search');
    searchBox.append(search);
    root.append(searchBox);

    // --- workspace row -----------------------------------------------------------
    // See-through: the Core draws the live workspaces here. As in GNOME, a click on
    // another workspace switches to it and stays, a click on the current one (or
    // between them) leaves; an app dropped on one launches there.
    // A drawing area: the outline around the card a dragged app would land on is
    // painted in it, so no widget is moved or resized for it (a resized child
    // kept an earlier, larger size request now and then).
    const rowZone = new Gtk.DrawingArea({ hexpand: true });
    rowZone.add_css_class('row-zone');
    root.append(rowZone);
    let ring = null; // { x, y, w, h } in the row's coordinates, or null
    rowZone.set_draw_func((area, cr) => {
        if (!ring) return;
        const rgba = typeof area.get_color === 'function' ? area.get_color() : null;
        const [r, g, b, a] = rgba ? [rgba.red, rgba.green, rgba.blue, rgba.alpha] : [0.25, 0.85, 0.45, 0.95];
        const line = 3;
        const rad = 10;
        const x = ring.x + line / 2;
        const y = ring.y + line / 2;
        const w = Math.max(0, ring.w - line);
        const h = Math.max(0, ring.h - line);
        cr.newSubPath();
        cr.arc(x + w - rad, y + rad, rad, -Math.PI / 2, 0);
        cr.arc(x + w - rad, y + h - rad, rad, 0, Math.PI / 2);
        cr.arc(x + rad, y + h - rad, rad, Math.PI / 2, Math.PI);
        cr.arc(x + rad, y + rad, rad, Math.PI, 1.5 * Math.PI);
        cr.closePath();
        cr.setSourceRGBA(r, g, b, a * 0.13);
        cr.fillPreserve();
        cr.setSourceRGBA(r, g, b, a);
        cr.setLineWidth(line);
        cr.stroke();
        cr.$dispose();
    });
    // Row coordinates to window (= surface) coordinates. compute_point is GTK 4.10+;
    // older GTK has translate_coordinates.
    const toWindow = (x, y) => {
        if (typeof rowZone.compute_point === 'function') {
            const [ok, p] = rowZone.compute_point(win, new Graphene.Point({ x, y }));
            if (ok) return [p.x, p.y];
        }
        const [ok, tx, ty] = rowZone.translate_coordinates(win, x, y);
        return ok ? [tx, ty] : [x, y];
    };
    const rowClick = new Gtk.GestureClick();
    rowClick.connect('released', (_g, nPress, x, y) => {
        if (nPress !== 1 || !visible) return;
        const i = cardAt(...toWindow(x, y));
        if (i !== null && i >= 0 && i !== activeWs) ws.ActivateRemote(i, () => {});
        else hide();
    });
    rowZone.add_controller(rowClick);
    // Only a card takes a drop: the pointer shows no drop over the gaps, and a
    // drop there is refused. Without the cards' places (an older Core) the row
    // takes the drop and launches the app where it would launch anyway.
    const rowDrop = Gtk.DropTarget.new(GObject.TYPE_STRING, Gdk.DragAction.MOVE);
    // Window coordinates to the row's own, for placing the outline.
    const rowOrigin = () => {
        const [wx, wy] = toWindow(0, 0);
        return [wx, wy];
    };
    // What the outline shows now, so pointer motion over one card changes nothing
    // until the card or its place (a fresh GridLayout) changes.
    let ringOn = '';
    const showRing = (i) => {
        const c = i !== null && i >= 0 && grid.cards ? grid.cards[i] : null;
        const key = c ? `${c.x},${c.y},${c.w},${c.h}` : '';
        if (key === ringOn) return;
        ringOn = key;
        if (c) {
            const [ox, oy] = rowOrigin();
            ring = { x: c.x - ox, y: c.y - oy, w: c.w, h: c.h };
        } else {
            ring = null;
        }
        rowZone.queue_draw();
    };
    rowDrop.connect('motion', (_t, x, y) => {
        const i = cardAt(...toWindow(x, y));
        showRing(i);
        return i === -1 ? 0 : Gdk.DragAction.MOVE;
    });
    rowDrop.connect('leave', () => showRing(null));
    // Ask for the cards' places again as a drag comes in: the Core answers with
    // the row exactly as it is drawn now.
    rowDrop.connect('enter', (_t, x, y) => {
        fetchLayout();
        const i = cardAt(...toWindow(x, y));
        showRing(i);
        return i === -1 ? 0 : Gdk.DragAction.MOVE;
    });
    rowDrop.connect('drop', (_t, value, x, y) => {
        showRing(null);
        const a = byId.get(`${value}`);
        if (!a || !visible) return false; // folders don't launch onto workspaces
        const i = cardAt(...toWindow(x, y));
        if (i === -1) return false;
        const launch = () => {
            try {
                launchingFrom(win, () => a.launch());
            } catch (e) {
                logError(e, `workspace-grid: failed to launch ${a.name}`);
            }
        };
        // GNOME semantics: switch there, then launch: the window maps on the
        // (now active) target workspace, and the user follows their app.
        if (i === null) launch();
        else launchOnWorkspace(i, launch);
        hide();
        return true;
    });
    rowZone.add_controller(rowDrop);

    // --- sort bar ------------------------------------------------------------------
    // Everything below the row: the part a theme may tint (`.workspace-grid`).
    const body = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, vexpand: true });
    body.add_css_class('workspace-grid');
    root.append(body);
    const sortBar = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER });
    sortBar.add_css_class('sort-bar');
    body.append(sortBar);

    // --- pages ----------------------------------------------------------------------
    const stack = new Gtk.Stack({
        vexpand: true,
        transition_type: Gtk.StackTransitionType.SLIDE_LEFT_RIGHT,
    });
    body.append(stack);
    const dots = new Gtk.Box({ spacing: 8, halign: Gtk.Align.CENTER });
    body.append(dots);

    // Set once the folder view exists (below); applyLayout runs before that.
    let syncFolderMargins = () => {};
    applyLayout = () => {
        const side = 48 + Math.max(grid.left, grid.right);
        syncFolderMargins();
        searchBox.set_margin_top(grid.searchY);
        // Older Cores send no searchX: centre on the window like they do.
        searchBox.set_margin_start(grid.searchX >= 0 ? grid.searchX : Math.max(0, Math.round((grid.width - grid.searchW) / 2)));
        searchBox.set_size_request(-1, grid.searchH);
        search.set_size_request(grid.searchW, -1);
        rowZone.set_margin_top(Math.max(0, grid.rowY - grid.searchY - grid.searchH));
        rowZone.set_size_request(-1, grid.rowH);
        body.set_margin_top(Math.max(0, grid.bodyY - grid.rowY - grid.rowH));
        for (const w of [sortBar, stack, dots]) {
            w.set_margin_start(side);
            w.set_margin_end(side);
        }
        // The sort bar keeps clear of the sheet's top edge.
        sortBar.set_margin_top(SORT_BAR_TOP);
        stack.set_margin_top(18);
        dots.set_margin_top(18);
        dots.set_margin_bottom(24 + grid.bottom);
        // Page shape and icon size for the room left: the width between the side
        // margins, the height under the sort bar and above the dots.
        const room = gridShape(
            grid.width - 2 * side,
            grid.height - grid.bodyY - SORT_BAR_TOP - SORT_BAR_H - 18 - 18 - DOTS_H - 24 - grid.bottom
        );
        if (room.cols !== COLS || room.rows !== ROWS || room.icon !== ICON) {
            COLS = room.cols;
            ROWS = room.rows;
            PER_PAGE = COLS * ROWS;
            ICON = room.icon;
            iconsChecked.clear();
            if (gridBuilt) rebuild();
        }
    };
    applyLayout();

    // Cells from the icon cache show a picture, not a theme icon, and stay for
    // the next open: build them again for another theme.
    Gtk.Settings.get_default()?.connect('notify::gtk-icon-theme-name', () => {
        iconsChecked.clear();
        if (!gridBuilt) return;
        rebuild();
        if (visible) afterFirstPaint(checkIcons);
    });

    let pageNames = [];
    // A page's cells (24 buttons, boxes, images, labels, two drag controllers each)
    // are built the first time the page is turned to, not all at rebuild: with a
    // couple of hundred apps that was seven pages of widgets resident from the
    // first show, six of them never looked at. `pageBuilders` holds the recipe
    // for each not-yet-built page; `showPage` is the one way to turn.
    let pageBuilders = new Map();
    const showPage = (name) => {
        const build = pageBuilders.get(name);
        if (build) {
            pageBuilders.delete(name);
            build();
            if (gridBuilt) afterFirstPaint(checkIcons);
        }
        stack.set_visible_child_name(name);
    };
    const flipPage = (dir) => {
        if (search.get_text()) return; // results own the stack while searching
        const cur = pageNames.indexOf(stack.get_visible_child_name());
        const next = Math.min(Math.max(cur + dir, 0), pageNames.length - 1);
        if (next !== cur) {
            showPage(pageNames[next]);
            syncDots();
        }
    };
    // Search results live in a dedicated stack page: while a query is active
    // the sort bar and dots hide and the page shows the matches, GNOME-style.
    const searchGrid = new Gtk.Grid({
        row_spacing: SPACING,
        column_spacing: SPACING,
        halign: Gtk.Align.CENTER,
        valign: Gtk.Align.CENTER,
        vexpand: true,
        hexpand: true,
    });
    stack.add_named(searchGrid, 'search');
    let searchMatches = [];
    let searched = '';
    const applySearch = () => {
        const q = search.get_text().trim();
        searched = q;
        const searching = q.length > 0;
        sortBar.set_visible(!searching);
        dots.set_visible(!searching);
        for (let c = searchGrid.get_first_child(); c; c = searchGrid.get_first_child()) {
            searchGrid.remove(c);
        }
        if (!searching) {
            searchMatches = []; // Enter in an empty field starts nothing
            if (pageNames.length) showPage(pageNames[0]);
            syncDots();
            return;
        }
        // Names, GenericName, Keywords, the program, Categories and Comment,
        // best first (workspace-launcher/app-search.js, the overview's rules too).
        searchMatches = rankApps(apps, q, { limit: PER_PAGE });
        searchMatches.forEach((a, i) => {
            const cell = makeCell(a.id, false);
            if (cell) searchGrid.attach(cell, i % COLS, Math.floor(i / COLS), 1, 1);
        });
        stack.set_visible_child_name('search');
    };
    search.connect('search-changed', applySearch);
    // The accent ring, as the Core draws it around a field with a query. On
    // every edit, not after search-changed's delay, so it shows with the text.
    search.connect('changed', () => {
        if (search.get_text()) search.add_css_class('has-query');
        else search.remove_css_class('has-query');
    });
    resetSearch = () => {
        // search-changed comes after a delay; drop the results now so Enter
        // cannot launch one from before.
        searchMatches = [];
        if (search.get_text()) search.set_text('');
        applySearch();
    };
    search.connect('activate', () => {
        // search-changed comes after a delay. Enter runs what the field says now.
        if (search.get_text().trim() !== searched) applySearch();
        const a = searchMatches[0];
        if (!a || !visible) return;
        try {
            launchingFrom(win, () => a.launch());
            hide();
        } catch (e) {
            logError(e, `workspace-grid: failed to launch ${a.name}`);
        }
    });
    // Typing anywhere on the grid lands in the field — no click-to-focus.
    search.set_key_capture_widget(win);
    // A fresh open starts unfiltered.
    win.connect('notify::visible', () => {
        if (!win.get_visible()) search.set_text('');
    });

    onTraceSignal(() => {
        mark('flip');
        flipPage(1);
        tracePaints(true);
    });

    const scroll = new Gtk.EventControllerScroll({
        flags: Gtk.EventControllerScrollFlags.VERTICAL,
    });
    scroll.connect('scroll', (_c, _dx, dy) => {
        flipPage(dy > 0 ? 1 : -1);
        return true;
    });
    win.add_controller(scroll);

    function syncDots() {
        for (let c = dots.get_first_child(), i = 0; c; c = c.get_next_sibling(), i++) {
            c.remove_css_class('current');
            if (pageNames[i] === stack.get_visible_child_name()) c.add_css_class('current');
        }
    }

    // --- cells ------------------------------------------------------------------------

    // A cell that LAUNCHES an app (or opens a folder). `token` identifies it for DnD.
    function makeCell(token, inFolderView) {
        const isFolder = token.startsWith('folder:');
        const fid = isFolder ? token.slice(7) : null;
        const a = isFolder ? null : byId.get(token);
        if (!isFolder && !a) return null;

        const btn = new Gtk.Button();
        btn.add_css_class('flat');
        btn.add_css_class('grid-cell');
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
        let face;
        if (isFolder) {
            // Mini 2×2 preview of the folder's first apps.
            const mini = new Gtk.Grid({ row_spacing: 2, column_spacing: 2, halign: Gtk.Align.CENTER });
            const members = (layout.folders[fid].apps || []).map((id) => byId.get(id)).filter(Boolean);
            members.slice(0, 4).forEach((m, i) => {
                mini.attach(appIcon(m, folderMini()), i % 2, Math.floor(i / 2), 1, 1);
            });
            if (!members.length) mini.attach(Gtk.Image.new_from_icon_name('folder'), 0, 0, 1, 1);
            face = mini;
        } else {
            face = appIcon(a, ICON);
        }
        v.append(face);
        const label = new Gtk.Label({
            label: isFolder ? layout.folders[fid].name : a.name,
            ellipsize: 3, // Pango.EllipsizeMode.END
            // About the label width shape.js counts with for this icon size.
            max_width_chars: ICON < 48 ? 9 : 12,
            justify: Gtk.Justification.CENTER,
        });
        label.add_css_class('grid-label');
        v.append(label);
        btn.set_child(v);
        // Every cell the size shape.js counted with, so a page is as wide as planned.
        btn.set_size_request(cellSize(ICON).w, -1);
        btn.set_tooltip_text(isFolder ? layout.folders[fid].name : a.name);

        btn.connect('clicked', () => {
            // Mapped but fading out after a hide: not a target any more.
            if (!visible) return;
            if (isFolder) {
                openFolderView(fid);
                return;
            }
            try {
                launchingFrom(win, () => a.launch());
                hide();
            } catch (e) {
                logError(e, `workspace-grid: failed to launch ${a.name}`);
            }
        });

        // Drag source: every cell can be dragged (apps AND folders reorder; only apps
        // enter folders / land on workspaces).
        const src = new Gtk.DragSource({ actions: Gdk.DragAction.MOVE });
        src.connect('prepare', () => Gdk.ContentProvider.new_for_value(token));
        // Without a picture GTK shows the token itself under the pointer. This one
        // stays when the page is built again during the drag.
        src.connect('drag-begin', (drag) => {
            const picture = new Gtk.WidgetPaintable({ widget: face }).get_current_image();
            drag.set_icon(picture, face.get_width() / 2, face.get_height() / 2);
        });
        btn.add_controller(src);

        // Drop target: reorder before this cell; app-on-app makes a folder; app-on-
        // folder files it. All drops flip the sort to CUSTOM (that's what arranging is).
        const drop = Gtk.DropTarget.new(GObject.TYPE_STRING, Gdk.DragAction.MOVE);
        drop.connect('enter', () => (btn.add_css_class('drop-hover'), Gdk.DragAction.MOVE));
        drop.connect('leave', () => btn.remove_css_class('drop-hover'));
        drop.connect('drop', (_t, value) => {
            btn.remove_css_class('drop-hover');
            const dragged = `${value}`;
            if (dragged === token) return false;
            if (inFolderView) return false; // arranging inside folders: not in v1
            const entries = displayEntries().filter((t) => t !== dragged);
            const isApp = !dragged.startsWith('folder:');
            if (isApp && isFolder) {
                // File the app into this folder.
                const f = layout.folders[fid];
                const from = folderOf(dragged);
                if (from) {
                    layout.folders[from].apps = layout.folders[from].apps.filter((x) => x !== dragged);
                }
                f.apps = [...new Set([...(f.apps || []), dragged])];
                persistCustomOrder(entries);
            } else if (isApp && !isFolder && !token.startsWith('folder:')) {
                // App dropped ON an app: found a folder of the two (GNOME-style).
                makeFolder([token, dragged], byId.get(token)?.name?.split(' ')[0] || 'Folder');
                persistCustomOrder(displayEntries());
            } else {
                // Reorder: insert the dragged entry BEFORE this cell.
                const at = entries.indexOf(token);
                entries.splice(at < 0 ? entries.length : at, 0, dragged);
                persistCustomOrder(entries);
            }
            rebuild();
            return true;
        });
        btn.add_controller(drop);

        // Right-click: the same actions, discoverable.
        const rc = new Gtk.GestureClick({ button: 3 });
        rc.connect('pressed', (_g, _n, x, y) => {
            const pop = new Gtk.Popover({ has_arrow: false });
            pop.set_parent(btn);
            pop.set_pointing_to(new Gdk.Rectangle({ x, y, width: 1, height: 1 }));
            pop.connect('closed', () => pop.unparent());
            const menu = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2,
                margin_top: 4, margin_bottom: 4, margin_start: 4, margin_end: 4 });
            const item = (labelText, cb) => {
                const b = new Gtk.Button({ label: labelText, has_frame: false });
                b.get_child().set_halign(Gtk.Align.START);
                b.connect('clicked', () => {
                    pop.popdown();
                    cb();
                });
                menu.append(b);
            };
            if (isFolder) {
                item('Open', () => openFolderView(fid));
                item('Ungroup folder', () => {
                    delete layout.folders[fid];
                    layout.order = layout.order.filter((t) => t !== token);
                    saveLayout(layout);
                    rebuild();
                });
            } else {
                item('Open', () => btn.activate());
                if (inFolderView) {
                    item('Remove from folder', () => {
                        const from = folderOf(token);
                        if (from) {
                            layout.folders[from].apps = layout.folders[from].apps.filter((x) => x !== token);
                            saveLayout(layout);
                            rebuild();
                            openFolderView(from);
                        }
                    });
                } else {
                    item('Create folder', () => {
                        makeFolder([token], a.name.split(' ')[0]);
                        rebuild();
                    });
                }
            }
            pop.set_child(menu);
            pop.popup();
        });
        btn.add_controller(rc);

        return btn;
    }

    // A folder's contents as a modal page over the stack.
    let folderView = null;
    // An open folder follows the side and bottom room as the rest does.
    syncFolderMargins = () => {
        if (!folderView) return;
        const side = 48 + Math.max(grid.left, grid.right);
        folderView.set_margin_start(side);
        folderView.set_margin_end(side);
        folderView.set_margin_bottom(24 + grid.bottom);
    };
    function closeFolderView() {
        if (folderView) {
            body.remove(folderView);
            folderView = null;
            stack.set_visible(true);
            dots.set_visible(true);
        }
    }
    function openFolderView(fid) {
        closeFolderView();
        const f = layout.folders[fid];
        if (!f) return;
        stack.set_visible(false);
        dots.set_visible(false);
        const side = 48 + Math.max(grid.left, grid.right);
        folderView = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 12,
            vexpand: true,
            margin_start: side,
            margin_end: side,
            margin_top: 18,
            margin_bottom: 24 + grid.bottom,
        });
        const head = new Gtk.Box({ spacing: 8 });
        const back = new Gtk.Button({ icon_name: 'go-previous-symbolic' });
        back.connect('clicked', () => {
            closeFolderView();
            rebuild();
        });
        head.add_css_class('folder-head');
        head.append(back);
        head.append(new Gtk.Label({ label: f.name, hexpand: true }));
        folderView.append(head);
        const g = new Gtk.Grid({
            row_spacing: SPACING,
            column_spacing: SPACING,
            halign: Gtk.Align.CENTER,
            valign: Gtk.Align.CENTER,
            vexpand: true,
        });
        (f.apps || []).forEach((id, i) => {
            const cell = makeCell(id, true);
            if (cell) g.attach(cell, i % COLS, Math.floor(i / COLS), 1, 1);
        });
        folderView.append(g);
        body.append(folderView);
    }

    // --- rebuild everything (sort bar, pages) ------------------------------------------
    inspectWindow = () => {
        const curName = stack.get_visible_child_name();
        const searchActive = curName === 'search';
        const curIdx = pageNames.indexOf(curName);
        return {
            pageCount: pageNames.length,
            currentPage: searchActive || curIdx < 0 ? null : curIdx,
            folderOpen: folderView !== null,
            searchActive,
        };
    };
    resetView = () => {
        closeFolderView();
        if (pageNames.length) stack.set_visible_child_name(pageNames[0]);
        syncDots();
    };
    rebuild = () => {
        closeFolderView();

        // Sort bar.
        for (let c = sortBar.get_first_child(); c; c = sortBar.get_first_child()) sortBar.remove(c);
        for (const [label, mode] of [
            ['Custom', 'custom'],
            ['A to Z', 'alpha'],
            ['Newest', 'newest'],
            ['Oldest', 'oldest'],
        ]) {
            const b = new Gtk.Button({ label });
            if (layout.sort === mode) b.add_css_class('suggested-action');
            b.connect('clicked', () => {
                layout.sort = mode;
                if (mode === 'custom' && layout.order.length === 0) {
                    layout.order = displayEntries(); // seed custom from the current view
                }
                saveLayout(layout);
                rebuild();
            });
            sortBar.append(b);
        }

        // Pages.
        for (const name of pageNames) {
            const child = stack.get_child_by_name(name);
            if (child) stack.remove(child);
        }
        for (let c = dots.get_first_child(); c; c = dots.get_first_child()) dots.remove(c);
        pageNames = [];
        pageBuilders = new Map();
        const entries = displayEntries();
        const pages = Math.max(1, Math.ceil(entries.length / PER_PAGE));
        for (let p = 0; p < pages; p++) {
            const name = `page${p}`;
            pageNames.push(name);
            // Built on first turn (see showPage); the stack child exists from the
            // start so the dots and the page count are right.
            const slice = entries.slice(p * PER_PAGE, (p + 1) * PER_PAGE);
            const g = new Gtk.Grid({
                row_spacing: SPACING,
                column_spacing: SPACING,
                halign: Gtk.Align.CENTER,
                valign: Gtk.Align.CENTER, // big screens: the block floats centred, GNOME-style
                vexpand: true,
                hexpand: true,
            });
            stack.add_named(g, name);
            pageBuilders.set(name, () => {
                slice.forEach((token, i) => {
                    const cell = makeCell(token, false);
                    if (cell) g.attach(cell, i % COLS, Math.floor(i / COLS), 1, 1);
                });
            });
            const dot = new Gtk.Button();
            dot.add_css_class('flat');
            dot.add_css_class('page-dot');
            dot.connect('clicked', () => {
                showPage(name);
                syncDots();
            });
            dots.append(dot);
        }
        showPage(pageNames[0]);
        mark('rebuild-done');
        gridBuilt = true;
        stack.set_visible(true);
        dots.set_visible(true);
        syncDots();
        // Every rebuild turns to the first page (a new shape, a folder made from
        // a search result, a drop): a live query keeps its results instead.
        if (search.get_text()) applySearch();
    };

    // Clicking the darkened BACKDROP dismisses, GNOME-style. Every interactive
    // element in the grid is a Gtk.Button (app icons, folder cards, dots) or lives
    // in a Popover (context menus), and the workspace row handles its own clicks,
    // so a released click whose picked widget chain contains none of these is
    // empty space. Capture phase: the
    // gesture must see clicks that no child claims, without stealing the ones
    // they do.
    const bgClick = new Gtk.GestureClick();
    bgClick.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
    bgClick.connect('released', (_g, nPress, x, y) => {
        if (nPress !== 1) return;
        if (!visible) return;
        let w = win.pick(x, y, Gtk.PickFlags.DEFAULT);
        for (; w && w !== win; w = w.get_parent()) {
            if (w === rowZone) return;
            if (w instanceof Gtk.Button || w instanceof Gtk.Popover
                || w instanceof Gtk.SearchEntry || w instanceof Gtk.Entry) return;
        }
        hide();
    });
    win.add_controller(bgClick);

    // Esc hides; PageUp/Down flip; close-request hides (stay resident).
    const keys = new Gtk.EventControllerKey();
    keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
    keys.connect('key-pressed', (_c, keyval) => {
        if (keyval === Gdk.KEY_Escape) {
            if (search.get_text()) {
                search.set_text('');
                return true;
            }
            hide();
            return true;
        }
        if (keyval === Gdk.KEY_Page_Down) return flipPage(1), true;
        if (keyval === Gdk.KEY_Page_Up) return flipPage(-1), true;
        return false;
    });
    win.add_controller(keys);
    win.connect('close-request', () => {
        hide();
        return true;
    });
    mark('widgets-built');
}

function handleInvocation({ showFlag = false, prewarmFlag = false } = {}) {
    mark('invocation');
    const firstRun = ensureInitialized();
    const state = (showFlag || prewarmFlag) && !visible ? readOverviewState() : overviewState;
    if (state !== null) overviewState = state;
    const action = resolveInvocation({
        showFlag,
        prewarmFlag,
        firstRun,
        visible,
        overviewState: state,
    });
    if (action === 'show') {
        show(true);
    } else if (action === 'show-follow') {
        show(false);
        weSetOverview = true;
    } else if (action === 'toggle') {
        toggle();
    } else if (action === 'idle-cancel') {
        scheduleIdleExit();
    } else if (action === 'prewarm') {
        // Low memory mode keeps the grid out of memory until it is opened. A
        // grid that runs anyway (it was opened lately) just waits.
        if (!win && lowMemoryNow()) {
            if (firstRun) {
                GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
                    if (!win) app.quit(); // nobody opened it meanwhile
                    return GLib.SOURCE_REMOVE;
                });
            } else {
                scheduleIdleExit();
            }
            return;
        }
        prewarm();
    }
}

// `shell.lowMemory` read now, for a grid that has not loaded its theme (and
// with it the config watch) yet.
function lowMemoryNow() {
    try {
        const path = resolveConfigPath();
        if (!path) return false;
        const [, bytes] = GLib.file_get_contents(path);
        return lowMemoryMode(JSON.parse(new TextDecoder().decode(bytes)).shell);
    } catch (e) {
        return false;
    }
}

// The dock's button calls these over D-Bus (org.gtk.Actions) when the grid
// runs, instead of starting a process that only hands its arguments over:
// `toggle` is a click, `prewarm` the pointer coming onto the button.
for (const [name, opts] of [['toggle', {}], ['prewarm', { prewarmFlag: true }]]) {
    const action = new Gio.SimpleAction({ name });
    action.connect('activate', () => handleInvocation(opts));
    app.add_action(action);
}

let unexportInspect = () => {};
app.connect('startup', () => {
    mark('gtk-startup');
    unexportInspect = exportGridInspector(app, () => {
        const w = inspectWindow();
        return buildGridInspection({
            windowCreated: Boolean(win),
            visible,
            shownOnce,
            warmPainted,
            gridBuilt,
            overviewState,
            sort: layout?.sort ?? 'alpha',
            appCount: apps.length,
            folders: layout?.folders ?? {},
            pageCount: w.pageCount,
            currentPage: w.currentPage,
            folderOpen: w.folderOpen,
            searchActive: w.searchActive,
            shape: { cols: COLS, rows: ROWS, perPage: PER_PAGE, iconPx: ICON },
            keepLoaded,
            lowMemory,
            idleExitScheduled: idleExitTimer !== 0,
        });
    });
});
app.connect('shutdown', () => unexportInspect());
app.connect('activate', () => handleInvocation());
app.connect('command-line', (_app, cmdline) => {
    const opts = cmdline.get_options_dict();
    handleInvocation({ showFlag: opts.contains('show'), prewarmFlag: opts.contains('prewarm') });
    // Release the remote that sent this now. Without it the remote waits for
    // the object to be collected, about 10 s at 48 MB RSS. done() is GLib 2.80+.
    cmdline.done?.();
    return 0;
});

// runAsync, not run: this module has top-level awaits, and under a blocking run()
// no promise would ever settle. An AppImage starts after a check with promises.
await app.runAsync([system.programInvocationName, ...ARGV]);
