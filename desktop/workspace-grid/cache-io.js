// File and GIO side of the app grid's app list cache (app-cache.js holds the
// format and its checks). The cache lives in $XDG_CACHE_HOME/workspace/grid/,
// readable by the user only.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import {
    MAX_CACHE_BYTES, fingerprintOf, iconEntry, parseCache, serializeCache,
} from './app-cache.js';
import { appImageDirs, launchAppImage, spawnOnCore } from '../workspace-launcher/apps.js';
import { currentAccentName } from '../workspace-theme/accent-icons.js';
import { searchFields } from '../workspace-launcher/app-search.js';

// GLib 2.80 moved DesktopAppInfo to GioUnix; older GLib has it in Gio only.
const DesktopAppInfo = (await import('gi://GioUnix').then((m) => m.default).catch(() => null))
    ?.DesktopAppInfo ?? Gio.DesktopAppInfo;

export function cacheDir() {
    return GLib.build_filenamev([GLib.get_user_cache_dir(), 'workspace', 'grid']);
}

function appCachePath() {
    return GLib.build_filenamev([cacheDir(), 'apps.json']);
}

// Every folder GIO reads desktop entries from, then the AppImage folders.
function watchedDirs() {
    const dirs = [GLib.get_user_data_dir(), ...GLib.get_system_data_dirs()]
        .map((d) => GLib.build_filenamev([d, 'applications']));
    return [...new Set([...dirs, ...appImageDirs()])];
}

// `inode.sec.usec` of a folder, or null when it is missing or unreadable. On NixOS every
// folder has the same time, and a changed one is another folder.
function dirStamp(path) {
    try {
        const info = Gio.File.new_for_path(path).query_info(
            'unix::inode,time::modified,time::modified-usec', Gio.FileQueryInfoFlags.NONE, null);
        return `${info.get_attribute_uint64('unix::inode')}.${info.get_attribute_uint64('time::modified')}.${info.get_attribute_uint32('time::modified-usec')}`;
    } catch (e) {
        return null;
    }
}

/** The fingerprint of the app world right now: a stat per folder, language, and accent. */
export function currentFingerprint(dirs = watchedDirs(), accent = currentAccentName()) {
    return fingerprintOf(dirs.map((d) => [d, dirStamp(d)]), GLib.get_language_names()[0], accent);
}

/**
 * The cached entries for `fingerprint`, or null when there is no usable
 * cache (missing, too large, unreadable, invalid or stale).
 */
export function readCache(fingerprint, path = appCachePath(), dirs = appImageDirs()) {
    try {
        const file = Gio.File.new_for_path(path);
        const info = file.query_info('standard::size,standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_size() > MAX_CACHE_BYTES) return null;
        const [, bytes] = file.load_contents(null);
        return parseCache(new TextDecoder().decode(bytes), fingerprint, { appImageDirs: dirs });
    } catch (e) {
        return null;
    }
}

/** Write `entries` for `fingerprint`. False when it could not, or chose not to. */
export function writeCache(entries, fingerprint, path = appCachePath()) {
    const text = serializeCache(entries, fingerprint);
    if (text === null) return false;
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o700);
        // Written to a temporary file and renamed over the old one.
        GLib.file_set_contents_full(path, new TextEncoder().encode(text),
            GLib.FileSetContentsFlags.CONSISTENT, 0o600);
        return true;
    } catch (e) {
        logError(e, 'workspace-grid: could not write the app cache');
        return false;
    }
}

// The cached form of a GIcon (see app-cache.js iconEntry).
export function iconOf(icon) {
    if (icon instanceof Gio.ThemedIcon) return iconEntry({ names: icon.get_names() });
    if (icon instanceof Gio.FileIcon) {
        const p = icon.get_file().get_path();
        return p ? iconEntry({ file: p }) : null;
    }
    return null;
}

/** A discovered app (apps.js discoverApps) as a cache entry. */
export function entryOf(app) {
    const e = {
        id: app.id,
        name: app.name,
        kind: app.kind,
        mtime: app.mtime || 0,
        icon: iconOf(app.icon),
        // Discovery gives every app its fields; an app without any is found
        // by its name.
        search: app.search ?? searchFields({ name: app.name }),
    };
    if (app.id.startsWith('desktop:')) e.images = app.images || [];
    return e;
}

/**
 * A cache entry as an app the grid can show and launch. A desktop app reads its
 * entry again at launch, through its desktop id; an AppImage launches through
 * launchAppImage and its checks, as a scanned one does.
 */
export function appOf(e) {
    let icon = null;
    if (e.icon?.names) icon = Gio.ThemedIcon.new_from_names(e.icon.names);
    else if (e.icon?.file) icon = Gio.FileIcon.new(Gio.File.new_for_path(e.icon.file));
    const app = { id: e.id, name: e.name, kind: e.kind, icon, mtime: e.mtime, search: e.search, cached: true };
    if (e.desktopId) {
        app.images = e.images;
        app.launch = (extraEnv = [], ctx = null) => {
            const info = DesktopAppInfo.new(e.desktopId);
            if (!info?.should_show()) throw new Error(`${e.desktopId} is no longer installed`);
            return spawnOnCore(info, [], [], extraEnv, ctx);
        };
    } else {
        app.path = e.path;
        app.launch = (extraEnv = []) => launchAppImage(e.path, e.name, extraEnv);
    }
    return app;
}
