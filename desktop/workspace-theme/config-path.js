// Where config.json lives, and a watch that follows it. Shared source for
// every GJS process that reads the config (workspace-theme, workspace-bar, workspace-wallpaper,
// workspace-settings), so they agree on which file is in use. CONFIG.md "Where it
// lives" describes the order.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

export const SYSTEM_CONFIG = '/etc/xdg/workspace/config.json';

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const IN_TREE_DEFAULT = GLib.build_filenamev([SELF_DIR, '..', 'config', 'config.default.json']);

/** The file Settings and the bar's editor write: $WORKSPACE_CONFIG, else the XDG user config. */
export function userConfigPath() {
    return GLib.getenv('WORKSPACE_CONFIG') ||
        GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'config.json']);
}

/**
 * Every place the config may be, in order: $WORKSPACE_CONFIG, the XDG user
 * config, the system config, the in-tree default. `inTree` overrides the
 * last one (workspace-settings honours $WORKSPACE_ROOT); null leaves it out.
 */
export function configCandidates(inTree = IN_TREE_DEFAULT) {
    return [
        GLib.getenv('WORKSPACE_CONFIG'),
        GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'config.json']),
        SYSTEM_CONFIG,
        inTree,
    ].filter((p, i, all) => p && all.indexOf(p) === i);
}

/** The config in use: the first candidate that exists, or null. */
export function resolveConfigPath(inTree = IN_TREE_DEFAULT) {
    for (const p of configCandidates(inTree)) {
        if (GLib.file_test(p, GLib.FileTest.EXISTS)) return p;
    }
    return null;
}

// A `/` at the end says the same as `/.`: what is in front of it has to be a folder.
const partsOf = (p) => p.replace(/\/+$/, '/.').split('/').filter(Boolean);

// Resolve every component of `path` (stow and chezmoi link config files and
// whole directories, ~/.config included, into place). Returns the real path
// and every symlink met on the way, by the path it was met at. A symlink is
// repointed with an event in its parent directory only, so the caller
// watches those too. Bounded like the kernel, at most 40 links, so a loop
// cannot hang. `ends` is false when the kernel would not get to `real`: a loop,
// more links than that, one that cannot be read, or something on the way that is no folder
// or that this user may not go through. A folder that is missing can still be made, but
// `..` and `.` need one.
function resolvePath(path) {
    const links = [];
    let parts = partsOf(GLib.path_is_absolute(path) ? path : GLib.build_filenamev([GLib.get_current_dir(), path]));
    let cur = '/';
    let ends = true;
    while (parts.length) {
        const name = parts.shift();
        const dots = name === '..' || name === '.';
        if (!(GLib.file_test(cur, GLib.FileTest.IS_DIR) && GLib.file_test(cur, GLib.FileTest.IS_EXECUTABLE))
            && (dots || GLib.file_test(cur, GLib.FileTest.EXISTS))) ends = false;
        if (dots) {
            if (name === '..') cur = GLib.path_get_dirname(cur);
            continue;
        }
        const next = cur === '/' ? `/${name}` : `${cur}/${name}`;
        if (GLib.file_test(next, GLib.FileTest.IS_SYMLINK)) {
            let t = null;
            try {
                if (links.length < 40) t = GLib.file_read_link(next);
            } catch (e) { /* unreadable link: treat it as a plain entry */ }
            if (t !== null) {
                links.push(next);
                parts = partsOf(t).concat(parts);
                if (GLib.path_is_absolute(t)) cur = '/';
                continue;
            }
            ends = false;
        }
        cur = next;
    }
    return { real: cur, links, ends };
}

/**
 * The file that a write to `path` (config.json, theme.css) has to go to: the end of
 * its links, which does not have to exist yet. Null when the links lead nowhere, and
 * then nothing may be written: a rename onto `path` would replace the user's link.
 */
export function settingsTarget(path) {
    const { real, ends } = resolvePath(path);
    return ends ? real : null;
}

/** The permission bits of the file at `path`, or null when there is none. */
export const modeOf = (path) => {
    try {
        return Gio.File.new_for_path(path).query_info('unix::mode', Gio.FileQueryInfoFlags.NONE, null)
            .get_attribute_uint32('unix::mode') & 0o7777;
    } catch (e) {
        return null;
    }
};

// A temporary file next to `file`, then a rename. The umask can take bits off `mode`.
function put(file, text, mode) {
    const { CONSISTENT, ONLY_EXISTING } = GLib.FileSetContentsFlags;
    GLib.file_set_contents_full(file, text, CONSISTENT | ONLY_EXISTING, mode ?? 0o666);
    if (mode !== null && modeOf(file) !== mode) GLib.chmod(file, mode);
}

/** Write a settings file at the end of its links, in one step and with the mode it had. Throws when it cannot. */
export function writeSettings(path, text) {
    const dest = settingsTarget(path);
    if (dest === null) throw new Error(`the links at ${path} lead nowhere`);
    GLib.mkdir_with_parents(GLib.path_get_dirname(dest), 0o755);
    put(dest, text, modeOf(dest));
    return true;
}

/** For a writer that renames by itself: `next` is the new file for `dest`, a settingsTarget(), and gets its mode. */
export const writeNext = (next, dest, text) => put(next, text, modeOf(dest));

/**
 * Which file is at `path`, and in what state: inode, mtime and size, or null when it
 * is absent. A rename over it (every atomic save) changes the inode even within one
 * mtime tick. Ask about a settingsTarget(): Gio describes a link to a missing file as
 * a file of its own.
 */
export function fileIdentity(path) {
    try {
        const info = Gio.File.new_for_path(path).query_info(
            'unix::inode,time::modified,time::modified-usec,standard::size', Gio.FileQueryInfoFlags.NONE, null);
        return [info.get_attribute_uint64('unix::inode'), info.get_attribute_uint64('time::modified'),
            info.get_attribute_uint32('time::modified-usec'), info.get_size()].join(':');
    } catch (e) {
        return null;
    }
}

// ATTRIBUTE_CHANGED: a config that was unreadable becomes readable by chmod.
// A signature of a regular file with more than one hard link, else null
// (missing, one link, or not a regular file). ctime, mode and owner are in
// it so a chmod or chown through another link counts as a change too.
function linkSignature(path) {
    try {
        const info = Gio.File.new_for_path(path).query_info(
            'unix::nlink,unix::inode,unix::mode,unix::uid,unix::gid,time::modified,time::modified-usec,'
            + 'time::changed,time::changed-usec,standard::size,standard::type',
            Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        if (info.get_file_type() !== Gio.FileType.REGULAR) return null;
        if (info.get_attribute_uint32('unix::nlink') < 2) return null;
        return [info.get_attribute_uint64('unix::inode'), info.get_attribute_uint64('time::modified'),
            info.get_attribute_uint32('time::modified-usec'), info.get_attribute_uint64('time::changed'),
            info.get_attribute_uint32('time::changed-usec'), info.get_attribute_uint32('unix::mode'),
            info.get_attribute_uint32('unix::uid'), info.get_attribute_uint32('unix::gid'),
            info.get_size()].join(':');
    } catch (e) {
        return null;
    }
}

const WATCHED_EVENTS = () => {
    const E = Gio.FileMonitorEvent;
    return [E.CHANGES_DONE_HINT, E.CREATED, E.DELETED, E.RENAMED, E.MOVED_IN, E.MOVED_OUT,
        E.ATTRIBUTE_CHANGED];
};

// Events that mean a watched directory itself is gone (deleted, moved,
// unmounted). Its inotify watch is dead even if a new directory appears at
// the same path, so it is dropped and set up again.
const GONE_EVENTS = () => {
    const E = Gio.FileMonitorEvent;
    return [E.DELETED, E.RENAMED, E.MOVED, E.MOVED_OUT, E.UNMOUNTED, E.PRE_UNMOUNT];
};

/**
 * Call `onChange` (debounced by `delayMs`) whenever one of the files
 * `getPaths()` names, or the file a symlink among them points at, is
 * written, created, deleted, renamed or moved in or out. Each named file's
 * directory is watched (a file may not exist yet, and editors replace by
 * rename), the real directory behind every symlink on the path, and the
 * directory holding each of those symlinks, so a repointed link (a file or
 * a whole directory such as ~/.config) is followed. The set is worked out
 * again after every change, so a link pointed elsewhere or a newly created
 * file is followed. Only inotify watches: no polling.
 *
 * Directories in `ensureDirs` are created first. For a directory that does
 * not exist (/etc/xdg/workspace on most systems) the nearest existing ancestor
 * is watched instead, for the one missing child on the way down; when that
 * child appears the watches move down, until the file's own directory is
 * watched. When a watch cannot be set up (the inotify watch limit, for one),
 * a single 30 s timer retries it and reloads, and stops once every watch is
 * up. A wanted file with more than one hard link is also compared by inode,
 * mtime, ctime, mode, owner and size every `pollMs` (2 s), only while such a
 * file exists: an
 * edit through another link raises no event here. Returns an object holding
 * the monitors; the caller must keep it (GC would stop the watch).
 */
export function watchPaths(getPaths, onChange, { delayMs = 200, ensureDirs = [], retrySeconds = 30, pollMs = 2000 } = {}) {
    for (const d of ensureDirs) {
        try {
            GLib.mkdir_with_parents(d, 0o755);
        } catch (e) { /* the watch below skips it */ }
    }
    // `wanted`: files whose events matter. `awaited`: missing directories
    // whose creation (seen from their nearest existing ancestor) matters.
    const handle = {
        monitors: new Map(), wanted: new Set(), awaited: new Set(),
        retrying: () => retry !== 0,
        polling: () => poll !== 0,
    };
    let debounce = 0;
    let retry = 0;
    // Hard links: an edit through another link to the same file raises no
    // event in the directory watched here, so while a wanted file has more
    // than one link its metadata is compared every `pollMs`. One timer,
    // armed only while such a file exists.
    let poll = 0;
    const linkedSigs = new Map(); // real path to its linkSignature()
    const run = () => {
        try {
            onChange();
        } catch (e) {
            logError(e, '[config-path] change handler failed');
        }
    };
    const schedule = () => {
        if (debounce) GLib.source_remove(debounce);
        debounce = GLib.timeout_add(GLib.PRIORITY_DEFAULT, delayMs, () => {
            debounce = 0;
            refresh();
            run();
            return GLib.SOURCE_REMOVE;
        });
    };
    const onEvent = (_m, f, other, event) => {
        // A watched directory went away (its own event, or its parent's
        // event about it): drop its dead watch; refresh re-arms it, or the
        // nearest existing ancestor until it is back.
        const gone = f && handle.monitors.get(f.get_path());
        if (gone && GONE_EVENTS().includes(event)) {
            gone.cancel();
            handle.monitors.delete(f.get_path());
            schedule();
            return;
        }
        const hit = (g) => g && (handle.wanted.has(g.get_path()) || handle.awaited.has(g.get_path()));
        if (![f, other].some(hit)) return;
        if (!WATCHED_EVENTS().includes(event)) return;
        schedule();
    };
    const refresh = () => {
        // Watches sit on real directories: a watch taken through a symlinked
        // directory would keep following the old target after a repoint.
        // Each symlink on the way is wanted too, in its parent directory.
        const wanted = new Set();
        for (const p of getPaths().filter(Boolean)) {
            const { real, links } = resolvePath(p);
            wanted.add(real);
            for (const l of links) wanted.add(l);
        }
        handle.wanted = wanted;
        const awaited = new Set();
        const dirs = new Set();
        for (const p of wanted) {
            let d = GLib.path_get_dirname(p);
            // Climb to the nearest directory that exists. Bounded by the
            // path's depth: dirname of "/" is "/".
            while (!GLib.file_test(d, GLib.FileTest.IS_DIR)) {
                const up = GLib.path_get_dirname(d);
                if (up === d) break;
                awaited.add(d);
                d = up;
            }
            dirs.add(d);
        }
        handle.awaited = awaited;
        for (const [d, m] of handle.monitors) {
            if (dirs.has(d)) continue;
            m.cancel();
            handle.monitors.delete(d);
        }
        let failed = false;
        for (const d of dirs) {
            if (handle.monitors.has(d)) continue;
            try {
                const m = Gio.File.new_for_path(d).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
                m.connect('changed', onEvent);
                handle.monitors.set(d, m);
            } catch (e) {
                failed = true;
                log(`[config-path] cannot watch ${d}: ${e.message}; retrying every ${retrySeconds} s`);
            }
        }
        // Hard-linked wanted files: (re)seed their signatures and arm or stop
        // the poll.
        linkedSigs.clear();
        for (const p of wanted) {
            const s = linkSignature(p);
            if (s) linkedSigs.set(p, s);
        }
        if (linkedSigs.size && !poll) {
            poll = GLib.timeout_add(GLib.PRIORITY_LOW, pollMs, () => {
                for (const [p, sig] of linkedSigs) {
                    if (linkSignature(p) === sig) continue;
                    schedule(); // refresh re-seeds, and stops the poll if no hard link is left
                    break;
                }
                if (!linkedSigs.size) poll = 0;
                return poll ? GLib.SOURCE_CONTINUE : GLib.SOURCE_REMOVE;
            });
        } else if (!linkedSigs.size && poll) {
            GLib.source_remove(poll);
            poll = 0;
        }
        // A missed change cannot be seen without the watch, so each retry
        // also reloads.
        if (failed && !retry) {
            retry = GLib.timeout_add_seconds(GLib.PRIORITY_LOW, retrySeconds, () => {
                if (!refresh()) retry = 0;
                run();
                return retry ? GLib.SOURCE_CONTINUE : GLib.SOURCE_REMOVE;
            });
        }
        return failed;
    };
    handle.cancel = () => {
        for (const id of [debounce, retry, poll]) {
            if (id) GLib.source_remove(id);
        }
        debounce = retry = poll = 0;
        for (const monitor of handle.monitors.values()) monitor.cancel();
        handle.monitors.clear();
        handle.wanted.clear();
        handle.awaited.clear();
    };
    refresh();
    return handle;
}

/** watchPaths over every config candidate, creating the user config's directory. */
export function watchConfig(onChange, { inTree = IN_TREE_DEFAULT, delayMs = 200 } = {}) {
    return watchPaths(() => configCandidates(inTree), onChange, {
        delayMs,
        ensureDirs: [GLib.path_get_dirname(userConfigPath())],
    });
}
