// Where the exchange rates live on disk, and when to download them again.
// GJS helpers shared by the launcher, Settings and fetch-rates.js. workspace-core
// applies the same timing rules before it starts fetch-rates.js
// (desktop/workspace-core/src/search/rates.rs).
//
// Files in $XDG_CACHE_HOME/workspace/:
//   ecb-rates.txt      the rates (format in rates.js)
//   ecb-rates.attempt  touched before every download, so a failing one is
//                      not retried on every search
//   ecb-rates.lock     held while a download runs

import { MAX_CACHE_BYTES, parseRatesCache } from './rates.js';

/** A successful download is not repeated for this long. */
export const FRESH_SECONDS = 24 * 3600;
/** A failed download is not retried for this long. */
export const RETRY_SECONDS = 3 * 3600;

const dir = (GLib) => GLib.build_filenamev([GLib.get_user_cache_dir(), 'workspace']);
export const ratesCachePath = (GLib) => GLib.build_filenamev([dir(GLib), 'ecb-rates.txt']);
export const ratesAttemptPath = (GLib) => GLib.build_filenamev([dir(GLib), 'ecb-rates.attempt']);
export const ratesLockPath = (GLib) => GLib.build_filenamev([dir(GLib), 'ecb-rates.lock']);

// Seconds since `path` was last modified, or null when it does not exist.
function ageSeconds({ GLib, Gio }, path) {
    try {
        const info = Gio.File.new_for_path(path).query_info('time::modified', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        return GLib.get_real_time() / 1e6 - info.get_attribute_uint64('time::modified');
    } catch (e) {
        return null;
    }
}

/** The cached rates, or null. The file is untrusted: size capped, strict format. */
export function readRatesCache({ GLib, Gio }) {
    try {
        const file = Gio.File.new_for_path(ratesCachePath(GLib));
        const info = file.query_info('standard::size,standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_size() > MAX_CACHE_BYTES) return null;
        const [, bytes] = file.load_contents(null);
        if (bytes.length > MAX_CACHE_BYTES) return null;
        return parseRatesCache(new TextDecoder().decode(bytes));
    } catch (e) {
        return null;
    }
}

/** Whether a download is due: no readable rates from the last day and no attempt in the last few hours. */
export function ratesFetchDue(gi) {
    const { GLib } = gi;
    const cacheAge = ageSeconds(gi, ratesCachePath(GLib));
    if (cacheAge !== null && cacheAge >= 0 && cacheAge < FRESH_SECONDS && readRatesCache(gi)) return false;
    const attemptAge = ageSeconds(gi, ratesAttemptPath(GLib));
    return !(attemptAge !== null && attemptAge >= 0 && attemptAge < RETRY_SECONDS);
}

/**
 * Start fetch-rates.js in its own short-lived process when a download is due.
 * `onDone()` runs when it exits.
 */
export function startRatesFetch({ GLib, Gio }, root, onDone = null) {
    if (!ratesFetchDue({ GLib, Gio })) return false;
    const gjs = GLib.find_program_in_path('gjs');
    if (!gjs) return false;
    try {
        const script = GLib.build_filenamev([root, 'workspace-search', 'fetch-rates.js']);
        const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDOUT_SILENCE });
        launcher.unsetenv('LD_PRELOAD'); // the layer shell library, which loads GTK
        const proc = launcher.spawnv([gjs, '-m', script]);
        proc.wait_async(null, () => {
            try { onDone?.(); } catch (e) { logError(e, 'workspace-search: rates callback'); }
        });
        return true;
    } catch (e) {
        logError(e, 'workspace-search: could not start fetch-rates.js');
        return false;
    }
}
