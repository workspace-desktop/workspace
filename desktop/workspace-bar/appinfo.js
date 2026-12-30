// Process-wide cache of .desktop lookups by app_id for the dock-like bar
// extensions. Gio.DesktopAppInfo.new reads and parses the .desktop file on every
// call, and the taskbar, the pinned dock and the window title each asked once per
// window per redraw, on every bar. One bar process serves all screens, and this
// module is imported by URL, so every extension and every bar share one cache.
//
// Gio.AppInfoMonitor reports installs, removals and edits of .desktop files; the
// cache empties then and refills on the next lookup.
//
// Some windows send the name of their program or their StartupWMClass as app_id, and
// no `<app_id>.desktop` exists. Finding their app takes every .desktop file once, so
// that waits for the first such window and then for idle time (windowAppInfo).

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { desktopAppIcon, onAccentChange } from '../workspace-theme/accent-icons.js';
import { execArgv } from '../workspace-launcher/exec-line.js';
import { idKey, makeAppIndex, makeLru } from './winlist.js';

// Enough for every app a session has open, small enough that made-up app ids from
// a misbehaving client cannot grow the bar's memory.
const LIMIT = 256;

const cache = makeLru(LIMIT);
let watching = false;
let monitor = null;

function watch() {
    if (watching) return;
    watching = true;
    try {
        monitor = Gio.AppInfoMonitor.get();
        // Process lifetime, like the cache it clears: never disconnected.
        monitor.connect('changed', () => {
            cache.clear();
            indexOld = true;
        });
    } catch (e) {
        // No monitor: lookups stay cached until the bar restarts. Bounded either way.
        monitor = null;
    }
}

// The Gio.AppInfoMonitor whose 'changed' signal tells extensions to reload the
// icons and names they show, or null when there is none. This module's own
// handler is connected first, so the cache is already empty when an extension's
// handler runs.
function appInfoMonitor() {
    watch();
    return monitor;
}

/**
 * Run `onChange` once per burst of .desktop installs, edits, removals, or accent
 * changes, and when windowAppInfo has another answer than it gave before.
 */
export function onAppsChanged(ctx, onChange, delayMs = 250) {
    let pending = 0;
    const later = (ms) => {
        if (pending) return;
        pending = ctx.timeoutAdd(ms, () => {
            pending = 0;
            onChange();
            return ctx.GLib.SOURCE_REMOVE;
        });
    };
    const schedule = () => later(delayMs);
    const apps = appInfoMonitor();
    if (apps) ctx.connect(apps, 'changed', schedule);
    const stopAccent = onAccentChange(schedule);
    ctx.onCleanup?.(stopAccent);
    const found = () => later(0);
    onFound.add(found);
    ctx.onCleanup?.(() => onFound.delete(found));
}

function lookup(appId) {
    try {
        return Gio.DesktopAppInfo.new(`${appId}.desktop`) || null;
    } catch (e) {
        return null;
    }
}

// The Gio.DesktopAppInfo for `<appId>.desktop`, or null when there is none.
// `fresh` skips a cached miss and looks again: for a launch, where a stale "not
// installed" would refuse to start an app installed since (if the monitor missed
// it), and one disk read per click costs nothing.
export function desktopAppInfo(appId, { fresh = false } = {}) {
    if (!appId || typeof appId !== 'string') return null;
    watch();
    let looked = false;
    const info = cache.get(appId, () => {
        looked = true;
        return lookup(appId);
    });
    if (info || !fresh || looked) return info;
    const again = lookup(appId);
    cache.set(appId, again);
    return again;
}

// --- windows whose app_id is not the name of a .desktop file --------------------

// Files read in one go. One takes about a third of a millisecond.
const FILES_PER_TURN = 12;
// As many as the Core reads for the same purpose (MAX_DESKTOP_ENTRIES).
const MAX_FILES = 4096;
const MAX_DEPTH = 4;

let index = null; // from makeAppIndex, null until a window needs it
let indexOld = false; // a .desktop file changed since
let reading = false;
const onFound = new Set();
// What windowAppInfo answered from an index that was missing or old, up to LIMIT.
const answered = new Map();

// Every .desktop file as [id, path]. The first folder with an id wins, as in GIO.
function* desktopFiles() {
    const seen = new Set();
    let left = MAX_FILES;
    function* walk(dir, prefix, depth) {
        let list;
        try {
            list = Gio.File.new_for_path(dir).enumerate_children(
                'standard::name,standard::type', Gio.FileQueryInfoFlags.NONE, null);
        } catch (e) {
            return; // most of the folders do not exist
        }
        try {
            for (let f = list.next_file(null); f && left > 0; f = list.next_file(null)) {
                left -= 1;
                const name = f.get_name();
                const path = GLib.build_filenamev([dir, name]);
                if (f.get_file_type() === Gio.FileType.DIRECTORY) {
                    if (depth < MAX_DEPTH) yield* walk(path, `${prefix}${name}-`, depth + 1);
                } else if (f.get_file_type() === Gio.FileType.REGULAR && name.endsWith('.desktop')) {
                    const id = `${prefix}${name.slice(0, -'.desktop'.length)}`;
                    if (!seen.has(id)) yield [id, path];
                    seen.add(id);
                }
            }
        } catch (e) {
            // A folder that went away while it was read.
        } finally {
            list.close(null);
        }
    }
    for (const dir of [GLib.get_user_data_dir(), ...GLib.get_system_data_dirs()])
        yield* walk(GLib.build_filenamev([dir, 'applications']), '', 0);
}

function readEntry(id, path) {
    try {
        const info = Gio.DesktopAppInfo.new_from_filename(path);
        if (!info || info.get_is_hidden()) return null;
        let program = '';
        try {
            program = GLib.path_get_basename(execArgv(info.get_commandline() ?? '')[0]);
        } catch (e) { /* no program that could be started */ }
        return {
            id, program,
            wmClass: info.get_startup_wm_class(),
            icon: info.get_string('Icon'),
            visible: !info.get_nodisplay(),
        };
    } catch (e) {
        return null; // broken, or gone since
    }
}

function readIndex() {
    if (reading) return;
    reading = true;
    indexOld = false;
    const files = desktopFiles();
    const entries = [];
    GLib.idle_add(GLib.PRIORITY_LOW, () => {
        for (let i = 0; i < FILES_PER_TURN; i++) {
            const { value, done } = files.next();
            if (!done) {
                const entry = readEntry(...value);
                if (entry) entries.push(entry);
                continue;
            }
            index = makeAppIndex(entries);
            reading = false;
            const same = answered.size < LIMIT && [...answered].every(([appId, id]) => index.findApp(appId) === id);
            // Another change while it read: this index may have missed it, so the next
            // one has the last word on what was answered.
            if (!same || !indexOld) answered.clear();
            if (!same) for (const show of [...onFound]) show();
            if (indexOld) readIndex();
            return GLib.SOURCE_REMOVE;
        }
        return GLib.SOURCE_CONTINUE;
    });
}

// The Gio.DesktopAppInfo to name and draw a window or pin with this app_id:
// `<appId>.desktop`, else the app with this StartupWMClass, else the one app that
// starts a program of this name. The last two are guesses, so whatever starts
// something uses desktopAppInfo. The first time they are needed the answer is null,
// and onAppsChanged reports when there is a better one.
export function windowAppInfo(appId) {
    const exact = desktopAppInfo(appId);
    if (exact || !appId || typeof appId !== 'string') return exact;
    const id = index?.findApp(appId) ?? null;
    if (!index || indexOld || reading) {
        if (answered.size < LIMIT) answered.set(appId, id);
        readIndex();
    }
    return id ? desktopAppInfo(id) : null;
}

// The key (idKey) under which windows and pins of one app come together.
export function windowKey(appId) {
    return idKey(windowAppInfo(appId)?.get_id() ?? appId);
}

// The icon for a window or pin with this app_id: the .desktop entry's icon, else
// a themed icon named after the app_id (many app_ids double as icon names), else
// the generic executable icon.
export function appIcon(appId) {
    const icon = desktopAppIcon(windowAppInfo(appId));
    if (icon) return icon;
    return Gio.ThemedIcon.new_from_names(appId ? [appId, 'application-x-executable'] : ['application-x-executable']);
}
