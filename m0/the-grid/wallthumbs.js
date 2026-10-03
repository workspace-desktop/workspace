// Wallpaper thumbnails for the grid's workspace strip cards, kept ACROSS opens.
//
// Key `${height}|${path}` -> { tex, stamp }. The cards are ~96px tall, so each
// entry is a few hundred KB at most. An entry is re-checked against the file's
// inode, mtime, ctime and size once per open and re-decoded only when the file changed;
// a config change resolves to other paths, so it simply misses. Least recently
// used entries go past the cap.
//
// Stat and decode are async and injectable (the tests drive them by hand). A
// decode carries a token and the file version it decodes: a newer version, a
// missing file, or a later open's check makes an older decode's result void.

import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

// The-wallpaper's cap (imageSizeSane): PNG and most other loaders decode the
// full image before scaling, so a huge file would cost its full size in memory.
export const MAX_WALL_PIXELS = 100_000_000;

// How often a decode is repeated for a file that changed while it ran.
const MAX_REDECODES = 2;

const STAMP_ATTRS = 'time::modified,time::modified-usec,time::changed,time::changed-usec,standard::size,unix::inode';

// The current version of `path` (inode, mtime, ctime, size), or null when it is
// missing, to `done`. The inode makes a rename over the file a new version even
// with the same size and mtime. The ctime catches a copy in place that keeps
// the size and puts the old mtime back.
export function gioStat(path, done) {
    Gio.File.new_for_path(path).query_info_async(STAMP_ATTRS, Gio.FileQueryInfoFlags.NONE,
        GLib.PRIORITY_DEFAULT, null, (file, res) => {
            let stamp = null;
            try {
                const info = file.query_info_finish(res);
                const secs = info.get_attribute_uint64('time::modified');
                const usec = info.get_attribute_uint32('time::modified-usec');
                const csecs = info.get_attribute_uint64('time::changed');
                const cusec = info.get_attribute_uint32('time::changed-usec');
                const ino = info.get_attribute_uint64('unix::inode');
                stamp = `${ino}:${secs}.${usec}:${csecs}.${cusec}:${info.get_size()}`;
            } catch (e) {
                stamp = null; // missing file
            }
            done(stamp);
        });
}

// Wrap `run(...args, done)` so one call runs at a time: a later call waits
// until the one before it called `done`. A `run` that throws, or one still
// running after `limitMs` (a read hung on a dead network mount), counts as
// done with null, and its late result is dropped.
export function oneAtATime(run, limitMs = 0) {
    const queue = []; // [args, done] waiting to run
    let busy = false;
    const pump = () => {
        if (busy || queue.length === 0) return;
        busy = true;
        const [args, done] = queue.shift();
        let ended = false;
        let timer = 0;
        const end = (result) => {
            if (ended) return;
            ended = true;
            busy = false;
            if (timer) GLib.source_remove(timer);
            timer = 0;
            try {
                done(result);
            } finally {
                pump();
            }
        };
        if (limitMs > 0) {
            timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, limitMs, () => {
                timer = 0;
                log(`the-grid: wallpaper decode of ${args[0]} took over ${limitMs} ms; skipping it`);
                end(null);
                return GLib.SOURCE_REMOVE;
            });
        }
        try {
            run(...args, end);
        } catch (e) {
            logError(e, 'the-grid: wallpaper decode failed');
            end(null);
        }
    };
    return (...args) => {
        const done = args.pop();
        queue.push([args, done]);
        pump();
    };
}

// Decode `path` at height `targetH` off the main loop, to `done(texture|null)`:
// read the header for the pixel cap, then stream-decode at the card height.
// One decode runs at a time: the loader holds the full image until it scales,
// up to MAX_WALL_PIXELS * 4 bytes, and cards with different wallpapers would
// otherwise each hold one at once. A decode still running after 20 s gives
// up its turn so the other cards still get theirs.
export const pixbufDecode = oneAtATime(decodeOnce, 20_000);

function decodeOnce(path, targetH, done) {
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
            done(null);
            return;
        }
        Gio.File.new_for_path(path).read_async(GLib.PRIORITY_DEFAULT, null, (file, readRes) => {
            let stream;
            try {
                stream = file.read_finish(readRes);
            } catch (e) {
                done(null);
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
                    done(tex);
                });
        });
    });
}

export function createWallThumbs({ stat = gioStat, decode = pixbufDecode, maxEntries = 12 } = {}) {
    const cache = new Map(); // key -> { tex, stamp }
    let checked = new Set(); // keys whose check started this open
    let settled = new Set(); // keys whose check finished this open: cards are current
    let open = 0; // counts opens; a check answering for an earlier open is ignored
    // key -> { token, stamp } of the newest decode started. A decode whose token
    // is no longer the newest drops its result.
    const loading = new Map();
    let seq = 0;
    let waiters = new Map(); // key -> [callback] from the current strip build

    function store(key, tex, stamp) {
        cache.delete(key);
        cache.set(key, { tex, stamp });
        while (cache.size > maxEntries) cache.delete(cache.keys().next().value);
    }

    function deliver(key, tex) {
        const cbs = waiters.get(key) || [];
        waiters.delete(key);
        for (const cb of cbs) {
            try {
                cb(tex);
            } catch (e) {
                logError(e, 'the-grid: wallpaper card update failed');
            }
        }
    }

    function startDecode(key, path, targetH, stamp, attempt = 0) {
        const token = ++seq;
        loading.set(key, { token, stamp });
        const current = () => loading.get(key)?.token === token;
        // `upToDate` false: the texture is the newest one there is, but the
        // file has moved on again. Cards show it, the key stays unsettled and
        // the entry keeps the older version's stamp, so the next open decodes
        // again instead of trusting it.
        const finish = (tex, keepStamp, upToDate = true) => {
            loading.delete(key);
            // A failed decode keeps no stamp, so the next open tries again
            // instead of trusting a miss that may have been a passing read error.
            store(key, tex, tex ? keepStamp : null);
            if (upToDate) settled.add(key);
            deliver(key, tex);
        };
        decode(path, targetH, (tex) => {
            if (!current()) return; // replaced by a newer decode
            if (!tex) {
                finish(null, null);
                return;
            }
            // Check the file again: it may have changed or gone while the
            // decode ran. A new version decodes again (a few times at most, for
            // a file rewritten constantly); a missing file gives the flat card.
            stat(path, (now) => {
                if (!current()) return;
                if (now === null) finish(null, null);
                else if (now === stamp) finish(tex, stamp);
                // Still changing after the last attempt: show it, stale.
                else if (attempt >= MAX_REDECODES) finish(tex, stamp, false);
                else startDecode(key, path, targetH, now, attempt + 1);
            });
        });
    }

    return {
        // A new grid open: every cached thumbnail is checked against its file once.
        beginOpen() {
            checked = new Set();
            settled = new Set();
            open++;
        },
        // The strip is being rebuilt: callbacks into the removed cards go. A
        // decode still in flight delivers to the cards built next instead.
        beginStrip() {
            waiters = new Map();
        },
        // Hand `cb` the card texture for `path` at height `targetH`: at once from
        // the cache when there is one, and (again) when a check or decode of a
        // changed file finishes. A card shows the flat CSS fill until then.
        request(path, targetH, cb) {
            if (!path) return;
            const key = `${targetH}|${path}`;
            const hit = cache.get(key);
            if (hit) {
                store(key, hit.tex, hit.stamp); // most recently used
                if (hit.tex) cb(hit.tex);
            }
            if (settled.has(key)) return;
            // Every card asking before the check settles waits for its outcome: a
            // file changed since the cached decode replaces the stale texture on
            // all of them.
            if (!waiters.has(key)) waiters.set(key, []);
            waiters.get(key).push(cb);
            if (checked.has(key)) return; // check or decode already in flight
            checked.add(key);
            const thisOpen = open;
            stat(path, (stamp) => {
                if (thisOpen !== open) return; // this open's own check decides
                const cur = cache.get(key);
                if (stamp === null) {
                    loading.delete(key); // a decode still in flight is of a file now gone
                    store(key, null, null);
                    settled.add(key);
                    deliver(key, null);
                } else if (cur && cur.stamp === stamp) {
                    loading.delete(key); // anything in flight is of another version
                    settled.add(key);
                    waiters.delete(key); // unchanged: the cards already have it
                } else if (loading.get(key)?.stamp !== stamp) {
                    // Nothing in flight, or a decode of an older version (started
                    // before a reopen that found the file changed): this one
                    // replaces it, and the old result is dropped.
                    startDecode(key, path, targetH, stamp);
                }
                // Else a decode of this very version is in flight; it delivers to
                // the waiting cards and settles the key.
            });
        },
        size: () => cache.size,
        // The version the cached entry for `path` at `targetH` counts as (tests).
        stampOf: (path, targetH) => cache.get(`${targetH}|${path}`)?.stamp,
    };
}
