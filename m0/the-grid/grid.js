#!/usr/bin/env -S gjs -m
//
// the-grid — the paginated APP GRID (M4), GNOME-style.
//
// A fullscreen overlay layer surface showing:
//   - a WORKSPACE STRIP along the top (one card per workspace, active highlighted):
//     drag an app onto a card to launch it THERE (the drop activates that workspace
//     first, so the new window maps onto it — GNOME's drag-to-workspace), or click a
//     card to just switch;
//   - a PAGINATED grid of every app the shell knows (native / Flatpak / Snap via
//     .desktop, AppImages from ~/Applications — the launcher's shared discovery),
//     sortable A→Z / newest / oldest / CUSTOM. Custom mode is drag-to-arrange:
//     drop an app on another app to make a FOLDER (GNOME-style), drop on a folder to
//     file it, drag before a cell to reorder. Right-click for the same actions.
//     Arrangement persists in ~/.local/state/theshell/grid/layout.json.
//
// Process model: a UNIQUE GApplication (org.theshell.Grid). The first spawn shows the
// grid; every later spawn (the bar's app-grid button) lands as an `activate` on the
// resident instance, which TOGGLES visibility — reload-safe with zero pid tracking.
// The overview coordinates through org.theshell.Overview1: showing the grid asks the
// Core for the APP_GRID stage (backdrop + shrunken tile behind us; the Core cedes its
// own thumbnail strip in that stage), hiding returns to HIDDEN; a StateChanged from
// elsewhere (double-Super on a real TTY session) shows/hides us remotely.
//
// Run inside the Core's session:  ./run-grid.sh   (or spawn org.theshell.Grid twice)

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { installUserTheme } from '../the-theme/theme.js';

let _themeMonitor = null; // keeps the theme file watch alive
import GObject from 'gi://GObject';
import system from 'system';

import { discoverApps } from '../the-launcher/apps.js';

const LayerShell = await import('gi://Gtk4LayerShell')
    .then((m) => m.default)
    .catch(() => null);

// ---- Persistent layout -------------------------------------------------------------

const STATE_DIR = GLib.build_filenamev([GLib.get_user_state_dir(), 'theshell', 'grid']);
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
        logError(e, 'the-grid: could not save layout.json');
    }
}

// ---- D-Bus (workspaces + overview coordination) --------------------------------------

const WorkspacesProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.theshell.Workspaces1">
  <method name="Activate"><arg type="u" direction="in"/></method>
  <property name="ActiveWorkspace" type="u" access="read"/>
  <signal name="ActiveChanged"><arg type="u"/></signal>
</interface></node>`);
const OverviewProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.theshell.Overview1">
  <method name="SetState"><arg type="u" direction="in"/><arg type="b" direction="in"/></method>
  <signal name="StateChanged"><arg type="u"/><arg type="d"/></signal>
</interface></node>`);

const WORKSPACES = 4; // mirrors the Core's fixed set (Core1.GetSnapshot would confirm)
// GNOME-ish density: fewer, BIGGER cells — the icons are the interface.
const PER_PAGE = 24; // 8 × 3
const COLS = 8;
const ICON = 96; // app icon px — GNOME's grid size
const FOLDER_MINI = Math.round(ICON * 0.41); // 2x2 folder preview icons, in proportion

// ---- Wallpaper + window minis for the workspace strip ---------------------------------
//
// The strip shows each workspace as a CARD: the actual wallpaper (read from the shell
// config, same resolution rules as the-wallpaper's imageFor) with rudimentary window
// minis from Windows1's geometry field. Real thumbnails stay a wlr-screencopy job.

// Parse the `wallpaper` config once per open; null on any error → flat cards.
function loadWpConfig() {
    try {
        const path =
            GLib.getenv('THESHELL_CONFIG') ||
            GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);
        const [ok, bytes] = GLib.file_get_contents(path);
        if (!ok) return null;
        const wp = JSON.parse(new TextDecoder().decode(bytes)).wallpaper;
        return wp && typeof wp === 'object' ? wp : null;
    } catch (e) {
        return null;
    }
}

const pickImg = (entry) => {
    if (typeof entry === 'string') return entry;
    if (entry && typeof entry === 'object') {
        const v = entry.light || entry.dark;
        return typeof v === 'string' ? v : null;
    }
    return null;
};

// A { default, outputs } scope → a path for this monitor: per-output override → default.
function imgInScope(scope, connector) {
    if (!scope || typeof scope !== 'object') return null;
    const outputs = scope.outputs && typeof scope.outputs === 'object' ? scope.outputs : {};
    return pickImg(connector ? outputs[connector] : null) || pickImg(scope.default);
}

// The representative image (first sorted file) in a folder, or null — the strip is a
// preview, not a slideshow follower.
function folderFirstImage(dir) {
    if (!dir) return null;
    try {
        const en = Gio.File.new_for_path(dir).enumerate_children(
            'standard::name', Gio.FileQueryInfoFlags.NONE, null);
        const names = [];
        try {
            let info;
            while ((info = en.next_file(null))) {
                const n = info.get_name();
                if (/[.](png|jpe?g|webp|avif|bmp|gif|svg)$/i.test(n)) names.push(n);
            }
        } finally {
            en.close(null); // enumerators hold a kernel fd — never wait for GC
        }
        names.sort();
        return names.length ? GLib.build_filenamev([dir, names[0]]) : null;
    } catch (e) {
        return null;
    }
}

// The wallpaper path a (monitor, workspace) resolves to — the same precedence as
// the-wallpaper: per-workspace override → global per-output/default → folder preview.
// This is why each strip card can show ITS OWN workspace's wallpaper.
function resolveWallpaperPath(wp, connector, ws) {
    if (!wp) return null;
    const wss = wp.workspaces && typeof wp.workspaces === 'object' ? wp.workspaces : {};
    const wsPath = imgInScope(wss[String(ws)], connector);
    if (wsPath) return wsPath;
    if (wp.source === 'folder') return folderFirstImage(pickImg(wp.folder));
    return imgInScope(wp, connector);
}

const WindowsProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.theshell.Windows1">
  <signal name="Changed"/>
</interface></node>`);

let winList = []; // [{ workspace, geometry: [x,y,w,h] }] — refreshed on show + Changed
let winProxy = null; // module-level: a block-local proxy would be GC'd with its signal
// Re-read per OPEN (one small sync config read; a wallpaper change lands on the
// next open).
let wpConfigCached = null; // parsed `wallpaper` config for this open

// Strip-card wallpaper thumbnails, kept ACROSS opens: key `${height}|${path}` ->
// { tex, stamp }. The cards are ~96px tall, so each entry is a few hundred KB at
// most. An entry is re-checked against the file's mtime and size once per open
// and re-decoded only when the file changed; a config change resolves to other
// paths, so it simply misses. Least recently used entries go past the cap.
const WALL_CACHE_MAX = 12;
// The-wallpaper's cap (imageSizeSane): PNG and most other loaders decode the
// full image before scaling, so a huge file would cost its full size in memory.
const MAX_WALL_PIXELS = 100_000_000;
const wallCache = new Map();
let wallChecked = new Set(); // keys whose stat (and maybe decode) started this open
let wallSettled = new Set(); // keys whose check finished this open: cards are current
let wallOpen = 0; // counts opens; a stat answering for an earlier open is ignored
// key -> { token, stamp } of the newest decode started. A decode whose token is
// no longer the newest (the file changed again and a fresh decode replaced it)
// drops its result.
const wallLoading = new Map();
let wallDecodeSeq = 0;
let wallWaiters = new Map(); // key -> [callback] from the current strip build

function wallStamp(info) {
    const secs = info.get_attribute_uint64('time::modified');
    const usec = info.get_attribute_uint32('time::modified-usec');
    return `${secs}.${usec}:${info.get_size()}`;
}

function wallCacheStore(key, tex, stamp) {
    wallCache.delete(key);
    wallCache.set(key, { tex, stamp });
    while (wallCache.size > WALL_CACHE_MAX) wallCache.delete(wallCache.keys().next().value);
}

function wallDeliver(key, tex) {
    const cbs = wallWaiters.get(key) || [];
    wallWaiters.delete(key);
    for (const cb of cbs) {
        try {
            cb(tex);
        } catch (e) {
            logError(e, 'the-grid: wallpaper card update failed');
        }
    }
}

// Decode `path` off the main loop: stat, read the header for the pixel cap,
// then stream-decode at the card height. Each step is async, so a slow disk or
// a large image never holds the grid's first frame.
function wallDecode(key, path, targetH, stamp) {
    const token = ++wallDecodeSeq;
    wallLoading.set(key, { token, stamp });
    const finish = (tex) => {
        if (wallLoading.get(key)?.token !== token) return; // replaced by a newer decode
        wallLoading.delete(key);
        // A failed decode keeps no stamp, so the next open tries again instead
        // of trusting a miss that may have been a passing read error.
        wallCacheStore(key, tex, tex ? stamp : null);
        wallSettled.add(key);
        wallDeliver(key, tex);
    };
    GdkPixbuf.Pixbuf.get_file_info_async(path, null, (_src, infoRes) => {
        let w = 0, h = 0;
        try {
            const [fmt, iw, ih] = GdkPixbuf.Pixbuf.get_file_info_finish(infoRes);
            if (fmt) [w, h] = [iw, ih];
        } catch (e) {
            // Unknown header: let the loader decide, as the-wallpaper does.
        }
        if (w * h > MAX_WALL_PIXELS) {
            log(`the-grid: ${path} is ${w}x${h}; refusing to decode more than ${MAX_WALL_PIXELS / 1e6} Mpx`);
            finish(null);
            return;
        }
        Gio.File.new_for_path(path).read_async(GLib.PRIORITY_DEFAULT, null, (file, readRes) => {
            let stream;
            try {
                stream = file.read_finish(readRes);
            } catch (e) {
                finish(null);
                return;
            }
            // Width bound: an extreme panorama scaled to the card height would
            // otherwise come out tens of thousands of pixels wide.
            GdkPixbuf.Pixbuf.new_from_stream_at_scale_async(stream, targetH * 6, targetH, true, null,
                (_s, pixRes) => {
                    let tex = null;
                    try {
                        tex = Gdk.Texture.new_for_pixbuf(GdkPixbuf.Pixbuf.new_from_stream_finish(pixRes));
                    } catch (e) {
                        tex = null; // unreadable/corrupt image -> flat card
                    }
                    try {
                        stream.close(null);
                    } catch (e) {
                        // already closed or never fully opened; nothing to free
                    }
                    finish(tex);
                });
        });
    });
}

// Hand `cb` the card texture for `path` at height `targetH`: at once from the
// cache when there is one, and (again) when a decode finishes. A card built while
// its texture loads shows the flat CSS fill until then.
function requestWallTexture(path, targetH, cb) {
    if (!path) return;
    const key = `${targetH}|${path}`;
    const hit = wallCache.get(key);
    if (hit) {
        wallCacheStore(key, hit.tex, hit.stamp); // most recently used
        if (hit.tex) cb(hit.tex);
    }
    if (wallSettled.has(key)) return;
    // Every card asking before the check settles waits for its outcome: a file
    // changed since the cached decode replaces the stale texture on all of them.
    if (!wallWaiters.has(key)) wallWaiters.set(key, []);
    wallWaiters.get(key).push(cb);
    if (wallChecked.has(key)) return; // stat or decode already in flight
    wallChecked.add(key);
    const open = wallOpen;
    Gio.File.new_for_path(path).query_info_async(
        'time::modified,time::modified-usec,standard::size', Gio.FileQueryInfoFlags.NONE,
        GLib.PRIORITY_DEFAULT, null, (file, res) => {
            if (open !== wallOpen) return; // this open's own stat decides
            let stamp = null;
            try {
                stamp = wallStamp(file.query_info_finish(res));
            } catch (e) {
                stamp = null; // missing file
            }
            const cur = wallCache.get(key);
            if (stamp === null) {
                wallLoading.delete(key); // a decode still in flight is of a file now gone
                wallCacheStore(key, null, null);
                wallSettled.add(key);
                wallDeliver(key, null);
            } else if (cur && cur.stamp === stamp) {
                wallLoading.delete(key); // anything in flight is of another version
                wallSettled.add(key);
                wallWaiters.delete(key); // unchanged: the cards already have it
            } else if (wallLoading.get(key)?.stamp !== stamp) {
                // Nothing in flight, or a decode of an older version of the
                // file (started before a reopen that found it changed): this
                // one replaces it, and the old result is dropped.
                wallDecode(key, path, targetH, stamp);
            }
            // Else a decode of this very version is in flight; it delivers to
            // the waiting cards and settles the key.
        });
}

function refreshWindows(done) {
    Gio.DBus.session.call(
        'org.theshell.Core',
        '/org/theshell/Windows',
        'org.freedesktop.DBus.Properties',
        'Get',
        new GLib.Variant('(ss)', ['org.theshell.Windows1', 'Windows']),
        null,
        Gio.DBusCallFlags.NONE,
        -1,
        null,
        (conn, res) => {
            try {
                const [value] = conn.call_finish(res).deepUnpack();
                winList = value.deepUnpack().map((entry) => {
                    const get = (k) => (entry[k] !== undefined ? entry[k].deepUnpack() : undefined);
                    return { workspace: get('workspace'), geometry: get('geometry') };
                });
            } catch (e) {
                winList = []; // older Core / bus down -> plain wallpaper cards
            }
            if (done) done();
        }
    );
}

const app = new Gtk.Application({ application_id: 'org.theshell.Grid' });

let win = null;
let visible = false;
let layout = loadLayout();
let apps = []; // discovery result
let byId = new Map();
let appsFresh = 0; // monotonic µs of the last discovery (cache window below)
let ws = null; // Workspaces1 proxy
let overview = null; // Overview1 proxy
let activeWs = 0;
let rebuild = () => {};
let resetView = () => {}; // the per-open reset when the grid is already built (see show)
let gridBuilt = false; // pages exist (prewarm or a previous open) — show() resets, not rebuilds
let rebuildStrip = () => {}; // reassigned in activate — show()'s async refresh calls it
let weSetOverview = false;

// `echo` = also drive the Core's Overview1 stage (false when we're FOLLOWING a
// StateChanged that already happened — echoing it back would loop).
// (Re)run discovery. Synchronous (Gio.AppInfo.get_all reads every XDG data dir), so
// callers keep it OFF the show path when a cached list exists — a stale cache
// refreshes in an idle after the grid is already on screen.
function refreshApps() {
    apps = discoverApps();
    byId = new Map(apps.map((a) => [a.id, a]));
    appsFresh = GLib.get_monotonic_time();
}

// A short opacity tween so the grid fades in/out instead of hard-popping — it appears
// over the Core's overview zoom, so a crossfade reads far better than a snap. One tick
// source at a time; `done` runs at the end (guarded against a hide→show race).
let fadeTick = 0;
function fadeTo(target, done) {
    if (!win) return;
    if (fadeTick) {
        GLib.source_remove(fadeTick);
        fadeTick = 0;
    }
    const DUR = 180, STEP = 16;
    const start = win.get_opacity();
    let elapsed = 0;
    fadeTick = GLib.timeout_add(GLib.PRIORITY_DEFAULT, STEP, () => {
        elapsed += STEP;
        const p = Math.min(1, elapsed / DUR);
        win.set_opacity(start + (target - start) * p);
        if (p >= 1) {
            fadeTick = 0;
            if (done) done();
            return GLib.SOURCE_REMOVE;
        }
        return GLib.SOURCE_CONTINUE;
    });
}

function show(echo = true) {
    if (!win) return;
    wpConfigCached = loadWpConfig(); // one sync config read per open, not per rebuild
    wallChecked = new Set(); // re-check the cached thumbnails' files once this open
    wallSettled = new Set();
    wallOpen++;
    refreshWindows(() => {
        if (visible) rebuildStrip(); // strip only — a full rebuild would stomp folder
        // navigation the user may already be inside (this callback is async)
    });
    if (appsFresh === 0) {
        refreshApps(); // first open: nothing to show without it (even a legit empty
        // result counts as done — zero-app sessions must not rescan every open)
    } else if (GLib.get_monotonic_time() - appsFresh > 30e6) {
        // Show the cached list INSTANTLY; refresh + re-render right after first paint
        // (new installs appear a beat later instead of freezing the click).
        GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
            if (visible) {
                refreshApps();
                rebuild();
            }
            return GLib.SOURCE_REMOVE;
        });
    }
    // The pre-warm (and every earlier open) already built the pages: hundreds of
    // icon cells. Rebuilding them on every open threw that work away and held the
    // click for seconds with the overview sitting blank behind (report: "took
    // really long, hung the system a second"). Reset the VIEW — folder closed,
    // first page, fresh workspace strip — and keep the cells. `gridBuilt`, not the
    // page list: that lives inside activate's scope, and reaching for it from here
    // threw at open time and no grid appeared at all (report).
    if (gridBuilt) {
        resetView();
    } else {
        rebuild();
    }
    visible = true;
    win.set_opacity(0); // fade in from transparent (fadeTo below) — no hard pop
    win.set_visible(true);
    win.present();
    fadeTo(1);
    if (echo) {
        // Ask the Core for the APP_GRID stage (backdrop + tile behind us). Fire-and-
        // forget; an older Core rejects state 2 and the grid still works standalone.
        weSetOverview = true;
        overview?.SetStateRemote(2, true, () => {});
    }
}
function hide(echo = true) {
    if (!win) return;
    visible = false;
    // Fade out, then unmap — but only if we're still meant to be hidden (a show()
    // during the fade re-maps and cancels this tick, so don't stomp it).
    fadeTo(0, () => {
        if (!visible) win.set_visible(false);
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

// ---- UI building ----------------------------------------------------------------------

function appIcon(a, size) {
    // Icon-less entries (AppImages carry no icon without unpacking) share one
    // generic-executable placeholder.
    const img = a.icon
        ? Gtk.Image.new_from_gicon(a.icon)
        : Gtk.Image.new_from_icon_name('application-x-executable');
    img.set_pixel_size(size);
    return img;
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

app.connect('activate', () => {
    // Later spawns of the unique app land here on the RESIDENT instance: toggle.
    if (win) {
        toggle();
        return;
    }
    app.hold();

    ws = WorkspacesProxy(Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Workspaces');
    overview = OverviewProxy(Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Overview');
    try {
        activeWs = ws.ActiveWorkspace ?? 0;
        try {
            winProxy = WindowsProxy(Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Windows');
            // Debounce: a window drag emits a burst of Changed signals; coalesce so the
            // strip refreshes once per settle, not once per event.
            let changedDebounce = 0;
            winProxy.connectSignal('Changed', () => {
                if (!visible) return;
                if (changedDebounce) GLib.source_remove(changedDebounce);
                changedDebounce = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 120, () => {
                    changedDebounce = 0;
                    if (visible) refreshWindows(() => visible && rebuildStrip());
                    return GLib.SOURCE_REMOVE;
                });
            });
        } catch (e) {
            // older Core: minis just stay as-of-open
        }
    } catch (e) {
        activeWs = 0;
    }
    ws.connectSignal('ActiveChanged', (_p, _s, [id]) => {
        activeWs = id;
        if (visible) rebuild();
    });
    // Double-Super (TTY sessions) / other clients drive the stage remotely: FOLLOW
    // every transition without echoing it back (the stage is already where it
    // should be — an echo would ping-pong).
    overview.connectSignal('StateChanged', (_p, _s, [state]) => {
        if (state === 2 && !visible) {
            show(false);
            weSetOverview = true; // OUR Esc/hide must still return the stage to HIDDEN
        } else if (state !== 2 && visible) {
            hide(false);
        }
    });

    win = new Gtk.ApplicationWindow({ application: app, title: 'Applications' });
    if (LayerShell && LayerShell.is_supported()) {
        LayerShell.init_for_window(win);
        LayerShell.set_namespace(win, 'theshell-grid');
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
    css.load_from_string(`
        window.theshell-grid { background: rgba(16, 18, 22, 0.86); }
        .grid-cell { border-radius: 16px; padding: 12px; }
        .grid-cell:hover { background: rgba(255, 255, 255, 0.08); }
        .grid-cell.drop-hover { background: rgba(80, 110, 255, 0.25); }
        .ws-mini { background-color: rgba(245, 246, 250, 0.85);
            border: 1px solid rgba(20, 22, 28, 0.55); border-radius: 2px; }
        .ws-card { padding: 0; border: 1px solid rgba(255, 255, 255, 0.25); border-radius: 12px;
                   min-width: 130px; min-height: 76px; color: #dddddd; }
        .ws-card.active { border: 2px solid rgba(80, 110, 255, 0.95); }
        .ws-card.drop-hover { border: 2px solid rgba(64, 217, 115, 0.95); }
        .page-dot { min-width: 10px; min-height: 10px; border-radius: 6px; padding: 0;
                    background: rgba(255, 255, 255, 0.25); }
        .page-dot.current { background: rgba(255, 255, 255, 0.85); }
        .grid-label { color: #e4e4e8; font-size: 12px; }
        entry.grid-search { background: rgba(255, 255, 255, 0.10); border: none;
                            border-radius: 999px; min-height: 34px; color: #e6e8ee;
                            padding: 2px 14px; box-shadow: none; }
        entry.grid-search image { color: #aab0bb; }
        entry.grid-search placeholder { color: #9aa0ab; }
        /* The grid floats over a dark overlay — its chrome must read dark too, not
           stock light theme buttons. Translucent pills, accent for the active sort. */
        .sort-bar button { min-height: 24px; padding: 2px 16px; border-radius: 999px;
                           border: none; box-shadow: none; background: rgba(255, 255, 255, 0.08);
                           color: #e6e8ee; }
        .sort-bar button:hover { background: rgba(255, 255, 255, 0.16); }
        .sort-bar button.suggested-action { background: rgba(80, 110, 255, 0.92); color: #ffffff; }
        window.theshell-grid .folder-head button { border: none; box-shadow: none;
                           border-radius: 999px; background: rgba(255, 255, 255, 0.08); color: #e6e8ee; }
        window.theshell-grid .folder-head button:hover { background: rgba(255, 255, 255, 0.16); }
        window.theshell-grid .folder-head label { color: #e6e8ee; }
    `);
    const display = Gdk.Display.get_default();
    if (display) {
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib });
    }
    win.add_css_class('theshell-grid');

    // The grid surface fills the whole output (exclusive_zone -1) so its dark backdrop
    // covers everything, but a top bar (a Top-layer chrome, ~32px) is composited OVER
    // it — so the workspace strip needs enough top clearance to sit BELOW the bar
    // instead of being clipped under it (GNOME insets the app grid below the top bar).
    const root = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 18,
        margin_top: 56,
        margin_bottom: 24,
        margin_start: 48,
        margin_end: 48,
    });
    win.set_child(root);

    // --- search ------------------------------------------------------------------
    // GNOME keeps the search field on the app grid too — same spot as the
    // overview's pill, but THIS one is real: it captures typing anywhere on
    // the grid, filters live, Enter launches the top hit.
    const search = new Gtk.SearchEntry({
        placeholder_text: 'Type to search',
        halign: Gtk.Align.CENTER,
        width_request: 360,
    });
    search.add_css_class('grid-search');
    root.append(search);

    // --- workspace strip ---------------------------------------------------------
    const strip = new Gtk.Box({ spacing: 14, halign: Gtk.Align.CENTER });
    root.append(strip);

    // --- sort bar ------------------------------------------------------------------
    const sortBar = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER });
    sortBar.add_css_class('sort-bar');
    root.append(sortBar);

    // --- pages ----------------------------------------------------------------------
    const stack = new Gtk.Stack({
        vexpand: true,
        transition_type: Gtk.StackTransitionType.SLIDE_LEFT_RIGHT,
    });
    root.append(stack);
    const dots = new Gtk.Box({ spacing: 8, halign: Gtk.Align.CENTER });
    root.append(dots);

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
    // the strip/sort/dots hide and the page shows the matches, GNOME-style.
    const searchGrid = new Gtk.Grid({
        row_spacing: 22,
        column_spacing: 22,
        halign: Gtk.Align.CENTER,
        valign: Gtk.Align.CENTER,
        vexpand: true,
        hexpand: true,
    });
    stack.add_named(searchGrid, 'search');
    let searchMatches = [];
    const applySearch = () => {
        const q = search.get_text().trim().toLowerCase();
        const searching = q.length > 0;
        strip.set_visible(!searching);
        sortBar.set_visible(!searching);
        dots.set_visible(!searching);
        for (let c = searchGrid.get_first_child(); c; c = searchGrid.get_first_child()) {
            searchGrid.remove(c);
        }
        if (!searching) {
            if (pageNames.length) showPage(pageNames[0]);
            syncDots();
            return;
        }
        searchMatches = apps
            .filter((a) => (a.name || '').toLowerCase().includes(q))
            .slice(0, PER_PAGE);
        searchMatches.forEach((a, i) => {
            const cell = makeCell(a.id, false);
            if (cell) searchGrid.attach(cell, i % COLS, Math.floor(i / COLS), 1, 1);
        });
        stack.set_visible_child_name('search');
    };
    search.connect('search-changed', applySearch);
    search.connect('activate', () => {
        const a = searchMatches[0];
        if (!a) return;
        try {
            a.launch();
            hide();
        } catch (e) {
            logError(e, `the-grid: failed to launch ${a.name}`);
        }
    });
    // Typing anywhere on the grid lands in the field — no click-to-focus.
    search.set_key_capture_widget(win);
    // A fresh open starts unfiltered.
    win.connect('notify::visible', () => {
        if (!win.get_visible()) search.set_text('');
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
        if (isFolder) {
            // Mini 2×2 preview of the folder's first apps.
            const mini = new Gtk.Grid({ row_spacing: 2, column_spacing: 2, halign: Gtk.Align.CENTER });
            const members = (layout.folders[fid].apps || []).map((id) => byId.get(id)).filter(Boolean);
            members.slice(0, 4).forEach((m, i) => {
                mini.attach(appIcon(m, FOLDER_MINI), i % 2, Math.floor(i / 2), 1, 1);
            });
            if (!members.length) mini.attach(Gtk.Image.new_from_icon_name('folder'), 0, 0, 1, 1);
            v.append(mini);
        } else {
            v.append(appIcon(a, ICON));
        }
        const label = new Gtk.Label({
            label: isFolder ? layout.folders[fid].name : a.name,
            ellipsize: 3, // Pango.EllipsizeMode.END
            max_width_chars: 16,
            justify: Gtk.Justification.CENTER,
        });
        label.add_css_class('grid-label');
        v.append(label);
        btn.set_child(v);
        btn.set_tooltip_text(isFolder ? layout.folders[fid].name : a.name);

        btn.connect('clicked', () => {
            if (isFolder) {
                openFolderView(fid);
                return;
            }
            try {
                a.launch();
                hide();
            } catch (e) {
                logError(e, `the-grid: failed to launch ${a.name}`);
            }
        });

        // Drag source: every cell can be dragged (apps AND folders reorder; only apps
        // enter folders / land on workspaces).
        const src = new Gtk.DragSource({ actions: Gdk.DragAction.MOVE });
        src.connect('prepare', () => Gdk.ContentProvider.new_for_value(token));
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
                item('Dissolve folder', () => {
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
                    item('New folder with this', () => {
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
    function closeFolderView() {
        if (folderView) {
            root.remove(folderView);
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
        folderView = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12, vexpand: true });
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
            row_spacing: 22,
            column_spacing: 22,
            halign: Gtk.Align.CENTER,
            valign: Gtk.Align.CENTER,
            vexpand: true,
        });
        (f.apps || []).forEach((id, i) => {
            const cell = makeCell(id, true);
            if (cell) g.attach(cell, i % COLS, Math.floor(i / COLS), 1, 1);
        });
        folderView.append(g);
        root.append(folderView);
    }

    // --- rebuild everything (strip, sort bar, pages) -----------------------------------
    // Workspace strip: wallpaper cards (GNOME's app-grid row) with rudimentary
    // window minis from Windows1 geometry; drop targets (launch there) and
    // click-to-switch. Card keeps the monitor's aspect at a fixed height.
    // Separate from rebuild() so async refreshes (show, Windows1.Changed) can
    // re-render the strip without stomping page/folder navigation.
    rebuildStrip = function rebuildStripImpl() {
        for (let c = strip.get_first_child(); c; c = strip.get_first_child()) strip.remove(c);
        // Callbacks into the cards just removed. A decode still in flight
        // delivers to the cards built below instead.
        wallWaiters = new Map();
        const mon = Gdk.Display.get_default()?.get_monitors()?.get_item(0);
        const mg = mon ? mon.get_geometry() : { width: 1920, height: 1080 };
        const connector = mon ? mon.get_connector() : null; // per-monitor wallpaper key
        const CARD_H = 96;
        const cardW = Math.max(64, Math.round((CARD_H * mg.width) / Math.max(1, mg.height)));
        for (let i = 0; i < WORKSPACES; i++) {
            const card = new Gtk.Button();
            card.set_size_request(cardW, CARD_H);
            card.set_overflow(Gtk.Overflow.HIDDEN); // clip the wallpaper to the rounded card
            card.set_tooltip_text(`Workspace ${i + 1}`);
            const over = new Gtk.Overlay();
            // Each card shows ITS OWN workspace's wallpaper (per-monitor + per-workspace
            // resolution). The thumbnail cache is keyed by path, so cards that share an
            // image decode it once; until it is ready the empty Picture lets the
            // card's CSS fill show.
            const wsPath = resolveWallpaperPath(wpConfigCached, connector, i);
            const pic = new Gtk.Picture({ content_fit: Gtk.ContentFit.COVER });
            pic.set_size_request(cardW, CARD_H);
            over.set_child(pic);
            requestWallTexture(wsPath, CARD_H, (tex) => pic.set_paintable(tex));
            // Window minis: workspace-local rects scaled into the card.
            const minis = new Gtk.Fixed();
            const sx = cardW / Math.max(1, mg.width);
            const sy = CARD_H / Math.max(1, mg.height);
            for (const w of winList) {
                if (w.workspace !== i || !Array.isArray(w.geometry)) continue;
                const [x, y, ww, wh] = w.geometry;
                const box = new Gtk.Box();
                box.add_css_class('ws-mini');
                box.set_size_request(Math.max(4, Math.round(ww * sx)), Math.max(3, Math.round(wh * sy)));
                minis.put(box, Math.round(x * sx), Math.round(y * sy));
            }
            over.add_overlay(minis);
            card.set_child(over);
            card.add_css_class('flat');
            card.add_css_class('ws-card');
            if (i === activeWs) card.add_css_class('active');
            card.connect('clicked', () => ws.ActivateRemote(i, () => {}));
            const drop = Gtk.DropTarget.new(GObject.TYPE_STRING, Gdk.DragAction.MOVE);
            drop.connect('enter', () => (card.add_css_class('drop-hover'), Gdk.DragAction.MOVE));
            drop.connect('leave', () => card.remove_css_class('drop-hover'));
            drop.connect('drop', (_t, value) => {
                card.remove_css_class('drop-hover');
                const a = byId.get(`${value}`);
                if (!a) return false; // folders don't launch onto workspaces
                // GNOME semantics: switch there, then launch — the window maps on
                // the (now-active) target workspace, and the user follows their app.
                ws.ActivateRemote(i, () => {
                    try {
                        a.launch();
                    } catch (e) {
                        logError(e, `the-grid: failed to launch ${a.name} on ws ${i}`);
                    }
                });
                hide();
                return true;
            });
            card.add_controller(drop);
            strip.append(card);
        }
    };

    resetView = () => {
        closeFolderView();
        rebuildStrip();
        if (pageNames.length) stack.set_visible_child_name(pageNames[0]);
        syncDots();
    };
    rebuild = () => {
        closeFolderView();
        rebuildStrip();

        // Sort bar.
        for (let c = sortBar.get_first_child(); c; c = sortBar.get_first_child()) sortBar.remove(c);
        for (const [label, mode] of [
            ['Custom', 'custom'],
            ['A–Z', 'alpha'],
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
                row_spacing: 22,
                column_spacing: 22,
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
        gridBuilt = true;
        stack.set_visible(true);
        dots.set_visible(true);
        syncDots();
    };

    // Clicking the darkened BACKDROP dismisses, GNOME-style. Every interactive
    // element in the grid is a Gtk.Button (app icons, folder cards, dots, strip
    // tiles) or lives in a Popover (context menus) — so a released click whose
    // picked widget chain contains neither is empty space. Capture phase: the
    // gesture must see clicks that no child claims, without stealing the ones
    // they do.
    const bgClick = new Gtk.GestureClick();
    bgClick.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
    bgClick.connect('released', (_g, nPress, x, y) => {
        if (nPress !== 1) return;
        let w = win.pick(x, y, Gtk.PickFlags.DEFAULT);
        for (; w && w !== win; w = w.get_parent()) {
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

    // First activation of the resident instance: show unless pre-warming.
    if (!ARGV.includes('--start-hidden')) {
        show();
    } else {
        // Pre-warm: pay the app discovery + first render NOW, while hidden, so the
        // first real open is instant instead of blocking the click on a cold
        // discoverApps() (~400-700ms). show() then finds the cache warm.
        refreshApps();
        rebuild();
    }
});

app.run([system.programInvocationName]);
