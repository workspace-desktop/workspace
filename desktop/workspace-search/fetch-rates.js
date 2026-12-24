// Downloads the European Central Bank's daily reference rates and writes them
// to the search's rates cache. A short-lived process: the launcher, Settings
// or workspace-core start it when currency conversion is on and the cache is more
// than a day old, and it exits when done. The compositor itself never touches
// the network.
//
//   gjs -m desktop/workspace-search/fetch-rates.js [--force]
//
// Only the fixed ECB URL is requested; nothing the user typed is sent. The
// answer is read up to MAX_XML_BYTES, parsed strictly (rates.js) and written
// atomically. Exit codes: 0 written or not due, 1 failed.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';

import { ECB_URL, MAX_XML_BYTES, formatRatesCache, parseEcbXml } from './rates.js';
import { ratesAttemptPath, ratesCachePath, ratesFetchDue, ratesLockPath } from './rates-file.js';

const TIMEOUT_SECONDS = 15;
/** For all of it. A server that sends a byte now and then would hold the lock. */
const TOTAL_SECONDS = 60;
/** A lock older than this belongs to a download that died. */
const STALE_LOCK_SECONDS = 120;

const gi = { GLib, Gio };

function takeLock() {
    const lock = Gio.File.new_for_path(ratesLockPath(GLib));
    for (let tries = 0; tries < 2; tries++) {
        try {
            lock.create(Gio.FileCreateFlags.PRIVATE, null).close(null);
            return lock;
        } catch (e) {
            if (!e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.EXISTS)) throw e;
            const info = lock.query_info('time::modified', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
            const age = GLib.get_real_time() / 1e6 - info.get_attribute_uint64('time::modified');
            if (age < STALE_LOCK_SECONDS) return null;
            lock.delete(null);
        }
    }
    return null;
}

function touch(path) {
    GLib.file_set_contents(path, '');
}

async function download() {
    const Soup = (await import('gi://Soup?version=3.0')).default;
    const session = new Soup.Session({ timeout: TIMEOUT_SECONDS, user_agent: 'Workspace-shell rates' });
    const msg = Soup.Message.new('GET', ECB_URL);
    msg.add_flags(Soup.MessageFlags.NO_REDIRECT);
    const cancel = new Gio.Cancellable();
    GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, TOTAL_SECONDS, () => { cancel.cancel(); return GLib.SOURCE_REMOVE; });
    const stream = await new Promise((resolve, reject) => {
        session.send_async(msg, GLib.PRIORITY_DEFAULT, cancel, (s, res) => {
            try { resolve(s.send_finish(res)); } catch (e) { reject(e); }
        });
    });
    if (msg.get_status() !== Soup.Status.OK) throw new Error(`HTTP ${msg.get_status()}`);
    const chunks = [];
    let total = 0;
    for (;;) {
        const bytes = await new Promise((resolve, reject) => {
            stream.read_bytes_async(16384, GLib.PRIORITY_DEFAULT, cancel, (s, res) => {
                try { resolve(s.read_bytes_finish(res)); } catch (e) { reject(e); }
            });
        });
        const n = bytes.get_size();
        if (n === 0) break;
        total += n;
        if (total > MAX_XML_BYTES) throw new Error('answer too large');
        chunks.push(bytes.toArray());
    }
    stream.close(null);
    const all = new Uint8Array(total);
    let at = 0;
    for (const c of chunks) {
        all.set(c, at);
        at += c.length;
    }
    return new TextDecoder('utf-8', { fatal: true }).decode(all);
}

const due = () => ARGV.includes('--force') || ratesFetchDue(gi);

async function main() {
    GLib.mkdir_with_parents(GLib.path_get_dirname(ratesCachePath(GLib)), 0o700);
    if (!due()) return 0;
    const lock = takeLock();
    if (!lock) return 0; // another download is running
    try {
        // Another program may have finished its download just before this one got the lock.
        if (!due()) return 0;
        touch(ratesAttemptPath(GLib));
        const parsed = parseEcbXml(await download());
        if (!parsed) throw new Error('the answer is not the ECB rates document');
        const tmp = `${ratesCachePath(GLib)}.new`;
        GLib.file_set_contents(tmp, formatRatesCache(parsed));
        Gio.File.new_for_path(tmp).move(Gio.File.new_for_path(ratesCachePath(GLib)),
            Gio.FileCopyFlags.OVERWRITE, null, null);
        print(`fetch-rates: rates from ${parsed.date}, ${parsed.rates.size} currencies`);
        return 0;
    } catch (e) {
        printerr(`fetch-rates: ${e.message}`);
        return 1;
    } finally {
        try { lock.delete(null); } catch (e) { /* gone already */ }
    }
}

const loop = GLib.MainLoop.new(null, false);
let code = 1;
main().then((c) => { code = c; }, (e) => { printerr(`fetch-rates: ${e.message}`); }).finally(() => loop.quit());
loop.run();
System.exit(code);
