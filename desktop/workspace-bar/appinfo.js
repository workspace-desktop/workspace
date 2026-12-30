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
import { idKey, makeAppIndex, makeLru, startsOthers } from './winlist.js';

// Enough for every app a session has open, small enough that made-up app ids from
// a misbehaving client cannot grow the bar's memory.
const LIMIT = 256;

const cache = makeLru(LIMIT);
const programs = makeLru(LIMIT); // id of a .desktop file -> what programOf says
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
            programs.clear();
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
// Also the Core's (MAX_DESKTOP_BYTES). GIO reads a file in one go.
const MAX_FILE_BYTES = 128 * 1024;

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
                'standard::name,standard::type,standard::size', Gio.FileQueryInfoFlags.NONE, null);
        } catch (e) {
            return; // most of the folders do not exist
        }
        try {
            for (let f = list.next_file(null); f && left > 0; f = list.next_file(null)) {
                left -= 1;
                let name;
                try {
                    name = f.get_name();
                } catch (e) {
                    continue; // not valid UTF-8, so no app_id is its id
                }
                const path = GLib.build_filenamev([dir, name]);
                if (f.get_file_type() === Gio.FileType.DIRECTORY) {
                    if (depth < MAX_DEPTH) yield* walk(path, `${prefix}${name}-`, depth + 1);
                } else if (f.get_file_type() === Gio.FileType.REGULAR && name.endsWith('.desktop')) {
                    const id = `${prefix}${name.slice(0, -'.desktop'.length)}`;
                    if (!seen.has(id) && f.get_size() <= MAX_FILE_BYTES) yield [id, path];
                    seen.add(id);
                }
            }
        } catch (e) {
            // A folder that went away while it was read.
        } finally {
            try { list.close(null); } catch (e) { /* the next folder can still be read */ }
        }
    }
    for (const dir of [GLib.get_user_data_dir(), ...GLib.get_system_data_dirs()])
        yield* walk(GLib.build_filenamev([dir, 'applications']), '', 0);
}

// What makeAppIndex needs of a .desktop file, or null. Gio.DesktopAppInfo would also look
// for the program of each app, and one can be on a network drive that does not answer.
function readEntry(id, path) {
    const file = new GLib.KeyFile();
    const read = (get, key) => {
        try {
            return file[get]('Desktop Entry', key);
        } catch (e) {
            return null; // not there, or not of this kind
        }
    };
    try {
        file.load_from_file(path, GLib.KeyFileFlags.NONE);
    } catch (e) {
        return null; // broken, or gone since
    }
    if (read('get_string', 'Type') !== 'Application' || read('get_boolean', 'Hidden')) return null;
    let program = '';
    try {
        program = GLib.path_get_basename(execArgv(read('get_string', 'Exec') ?? '')[0]);
    } catch (e) { /* no program that could be started */ }
    return {
        id, program,
        wmClass: read('get_string', 'StartupWMClass'),
        icon: read('get_string', 'Icon'),
        visible: !read('get_boolean', 'NoDisplay'),
    };
}

function readIndex() {
    if (reading) return;
    reading = true;
    indexOld = false;
    const files = desktopFiles();
    const entries = [];
    let failed = false;
    GLib.idle_add(GLib.PRIORITY_LOW, () => {
        for (let i = 0; i < FILES_PER_TURN; i++) {
            let next = { done: true };
            try {
                next = files.next();
            } catch (e) {
                failed = true;
                logError(e, 'appinfo: reading the .desktop files ended early');
            }
            if (!next.done) {
                const entry = readEntry(...next.value);
                if (entry) entries.push(entry);
                continue;
            }
            reading = false;
            // After an error the old one knows more. The next change reads them again.
            if (!failed || !index) index = makeAppIndex(entries);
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
    const info = id ? desktopAppInfo(id) : null;
    if (info) programOf(info);
    return info;
}

// Where `path` ends after every link in it, as /proc/<pid>/exe has it. Null for a loop,
// and for a path from a relative folder in PATH.
function realPath(path) {
    if (!path.startsWith('/')) return null;
    const todo = path.split('/').reverse();
    let done = [];
    let links = 0;
    while (todo.length) {
        const part = todo.pop();
        if (part === '..') done.pop();
        if (['', '.', '..'].includes(part)) continue;
        done.push(part);
        let target;
        try {
            target = GLib.file_read_link(`/${done.join('/')}`);
        } catch (e) {
            continue; // no link
        }
        links += 1;
        if (links > 40) return null; // as many as the kernel follows
        if (target.startsWith('/')) done = [];
        else done.pop();
        todo.push(...target.split('/').reverse());
    }
    return `/${done.join('/')}`;
}

// What the app `info` starts: every path of its program, and whether the Exec line has
// nothing else. Looked up once until the apps change, on the main loop. windowAppInfo asks
// right after GIO loaded the entry. GIO looks for the program then, too, so a drive that
// stops answering later holds up nothing.
function programOf(info) {
    return programs.get(info.get_id(), () => {
        try {
            const argv = execArgv(info.get_commandline() ?? '');
            const found = GLib.find_program_in_path(argv[0]);
            return { paths: [argv[0], ...(found ? [found, realPath(found)] : [])], alone: argv.length === 1 };
        } catch (e) {
            return { paths: [], alone: false }; // no Exec line that could be started
        }
    });
}

// Whether `path` is the program that the app `info` starts, or with `alone` all that its
// Exec line has. `path` is a real path already (/proc/<pid>/exe) and is not looked up,
// because it can be on a drive that does not answer.
function isProgramOf(path, info, alone = false) {
    if (!path) return false;
    const program = programOf(info);
    return program.paths.includes(path) && (program.alone || !alone);
}

// The path of the program of a window, or null when it is not known. Every X11 window
// has the pid of xwayland-satellite. NixOS puts a start script in place of many programs,
// this one too, and `NAME` runs `.NAME-wrapped` in its folder.
const windowPrograms = makeLru(LIMIT);
function windowProgram(w) {
    if (!w?.pid) return null;
    return windowPrograms.get(`${w.id} ${w.pid}`, () => {
        try {
            const exe = GLib.file_read_link(`/proc/${w.pid}/exe`).replace(/ \(deleted\)$/, '')
                .replace(/\/\.([^/]+)-wrapped$/, '/$1');
            return exe.endsWith('/xwayland-satellite') ? null : exe;
        } catch (e) {
            return null; // gone, or of another user
        }
    });
}

// Whether a window named like the program of the app `info` is known to be of another
// program. A script has a name of its own, but the program is the one that runs it.
function isOfAnother(w, info) {
    const path = windowProgram(w);
    if (!path) return false;
    const name = GLib.path_get_basename(path).toLowerCase();
    return name !== idKey(w.app_id) && !startsOthers(name) && !isProgramOf(path, info);
}

// The app that a click on an app pin (pins.js) starts, or null when it is not known.
// A pin without a .desktop file of its id starts the program it recorded, and any
// program can take the app_id of another app's window. With an option in its Exec line
// the app is not its program: `chrome --app-id=...` is a web app, and chrome is not.
export function pinAppInfo(pin) {
    const exact = desktopAppInfo(pin.app);
    if (exact) return exact;
    const guess = windowAppInfo(pin.app);
    return guess && isProgramOf(pin.exec, guess, true) ? guess : null;
}

// The key (idKey) of the app of a pin. A pin of no known app has one of its own: idKey
// ignores case, so its app_id could give the key of an app that it is not.
export function pinAppKey(pin) {
    const info = pinAppInfo(pin);
    return info ? idKey(info.get_id()) : `pin:${pin.app}`;
}

// The key of the app of a window, by its app_id, beside these pins. The same as a pin's
// when they belong together: to the pin with this very app_id, else to its app's, else to
// a pin whose app_id differs only in case. A window that only has the name of an app's
// program, and is of another one, is never the app's.
export function windowKeys(pins) {
    const exact = new Map();
    const similar = new Map();
    for (const p of pins) {
        if (p.kind !== 'app') continue;
        const key = pinAppKey(p);
        exact.set(p.app, key);
        similar.set(idKey(p.app), key);
    }
    return (appId, w) => {
        const raw = idKey(appId);
        const info = windowAppInfo(appId);
        const app = info && idKey(info.get_id());
        const own = [exact.get(appId), similar.get(raw)];
        if (info && !desktopAppInfo(appId) && index.byProgram(appId) && isOfAnother(w, info))
            return own.find((key) => key && key !== app) ?? raw;
        return own[0] ?? app ?? own[1] ?? raw;
    };
}

export function pinIcon(pin) {
    const info = pinAppInfo(pin);
    // Not the themed icon of that name either: it is the one of the app that this pin
    // does not start.
    if (!info && windowAppInfo(pin.app)) return Gio.ThemedIcon.new('application-x-executable');
    return appIcon(pin.app, info);
}

// The icon for a window with this app_id: the .desktop entry's icon, else a themed
// icon named after the app_id (many app_ids double as icon names), else the generic
// executable icon.
export function appIcon(appId, info = windowAppInfo(appId)) {
    const icon = desktopAppIcon(info);
    if (icon) return icon;
    return Gio.ThemedIcon.new_from_names(appId ? [appId, 'application-x-executable'] : ['application-x-executable']);
}
