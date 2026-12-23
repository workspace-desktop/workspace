// Previews for the Dash's file results: thumbnails, photos and album covers.
//
// The freedesktop thumbnail cache comes first ($XDG_CACHE_HOME/thumbnails,
// keyed by the MD5 of the file URI). GIO finds the file and checks its
// Thumb::MTime against the source, so a stale thumbnail is never shown. The
// cached PNG is at most 256 px and decodes in this process with GTK's own PNG
// loader, after its header is checked for a size of at most 512 px.
//
// A local PNG or JPEG without a cached thumbnail is decoded here at 128 px, one
// at a time and at most `budget` per Dash open. The format comes from the
// file's first bytes, and a picture whose header declares more than 4096 px on
// a side is not decoded, since a PNG is decoded at full size before it is
// scaled. With gdk-pixbuf 2.42 (Ubuntu 24.04, Debian 13) the decoder runs in
// this process; where gdk-pixbuf uses glycin, glycin runs it in a sandboxed
// process. Nothing else is spawned: no thumbnailer, and nothing is written to
// the cache. An audio file without a
// cached thumbnail shows its folder's cover image (cover.jpg and the like) if
// the folder has one. Videos and other files only use the cache.
//
// Previews stay in memory, the least recently shown dropped first, within
// `maxBytes` of pixels. Each one remembers the source's mtime and size, and
// every lookup checks them with the one query_info it makes anyway, so a file
// edited or replaced at the same URI gets a new preview. Every request belongs
// to one Dash open: end() cancels what is still running, and a late answer is
// dropped.

import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import { Lru, imageHeader, pickCover, pngSize } from './dash-model.js';

const THUMB_ATTRS = [
    'thumbnail::path-normal', 'thumbnail::is-valid-normal',
    'thumbnail::path-large', 'thumbnail::is-valid-large',
    'standard::size', 'standard::type', 'time::modified', 'time::modified-usec',
].join(',');
// A cached 256 px PNG is well under this; a bigger file is not a thumbnail.
const MAX_CACHED_BYTES = 1024 * 1024;
// A cached thumbnail is at most 256 px (512 for x-large); a PNG that declares
// more is turned down before decoding, since a small file can declare a huge
// picture.
const MAX_CACHED_PX = 512;
// Photos above this are skipped rather than decoded.
const MAX_SOURCE_BYTES = 40 * 1024 * 1024;
// A photo wider or taller than this keeps its type icon: at most 64 MB of
// pixels for one decode.
const MAX_DECODE_PX = 4096;
// How far into the file the PNG or JPEG header is looked for.
const HEADER_BYTES = 256 * 1024;
const CHUNK = 64 * 1024;
const DECODE_TIMEOUT_MS = 5000;
const SIZE = 128;

const concat = (chunks) => {
    const arrays = chunks.map((b) => b.toArray());
    const out = new Uint8Array(arrays.reduce((n, a) => n + a.length, 0));
    let o = 0;
    for (const a of arrays) {
        out.set(a, o);
        o += a.length;
    }
    return out;
};

const textureBytes = (t) => (t ? t.get_width() * t.get_height() * 4 : 0);
// What a preview was made from: the source's mtime, to the microsecond, and
// size. A file rewritten within one second at the same length still differs.
const stampOf = (info) => `${info.get_attribute_uint64('time::modified')}:`
    + `${info.get_attribute_uint32('time::modified-usec')}:${info.get_size()}`;
// The whole seconds, which is all a cached thumbnail's Thumb::MTime records.
const mtimeOfStamp = (stamp) => stamp.slice(0, stamp.indexOf(':'));

export class Thumbnails {
    /**
     * @param opts.budget   new decodes per Dash open
     * @param opts.maxBytes pixel memory kept across opens
     * @param opts.log      (error, message) => void
     */
    constructor({ budget = 6, maxBytes = 8 * 1024 * 1024, log = null } = {}) {
        this._budgetPerOpen = budget;
        this._budget = budget;
        // uri -> { texture, stamp }
        this._mem = new Lru(256, { maxCost: maxBytes, cost: (e) => textureBytes(e.texture) });
        this._failed = new Lru(256); // "uri|stamp" whose decode failed: not retried
        this._covers = new Lru(64); // folder uri -> cover uri, or null for none; one open only
        // "uri|stamp" whose cached thumbnail is not trusted: the file changed
        // size within the same mtime second, and GIO accepts a thumbnail
        // without Thumb::Size when the mtime matches.
        this._untrusted = new Lru(256);
        this._pending = new Map(); // uri -> [callback]
        this._queue = []; // decode jobs waiting for the one decode slot
        this._inflight = 0;
        this._decoding = null; // the running decode's cancellable
        this._cancel = new Gio.Cancellable();
        this._log = log || (() => {});
    }

    /** A Dash open starts: fresh decode budget, nothing pending. */
    begin() {
        this.end();
        this._budget = this._budgetPerOpen;
        // Look for covers again: one may have been added since the last open.
        this._covers.clear();
    }

    /** The Dash closed: cancel everything still running or queued. */
    end() {
        this._cancel.cancel();
        this._decoding?.cancel();
        this._cancel = new Gio.Cancellable();
        this._queue = [];
        this._pending.clear();
    }

    /** Drop every kept preview (the extension is going away). */
    clear() {
        this.end();
        this._mem.clear();
        this._covers.clear();
        this._failed.clear();
        this._untrusted.clear();
    }

    /** Bytes of pixels kept right now. */
    get keptBytes() {
        return this._mem.total;
    }

    /**
     * Ask for the preview of `uri`. `onReady(texture)` is called later, during
     * this open, if there is one; a kept preview comes back the same way once
     * the source is checked unchanged. Only local files get previews.
     */
    lookup(uri, mime, onReady) {
        if (typeof uri !== 'string' || !uri.startsWith('file://')) return;
        this._request(uri, mime, (t) => t && onReady?.(t));
    }

    // Like lookup, but `done` is called with null too when there is no
    // preview, so a song waiting on its cover is finished either way.
    _request(uri, mime, done) {
        const waiting = this._pending.get(uri);
        if (waiting) {
            waiting.push(done);
            return;
        }
        this._pending.set(uri, [done]);
        this._find(uri, mime || '', this._cancel);
    }

    // `stamp` set: keep the texture in memory under it. A song's cover is not
    // kept under the song: the cover keeps its own entry and stamp.
    _resolve(uri, texture, cancel, stamp = null) {
        if (cancel.is_cancelled()) return;
        if (texture && stamp) this._mem.set(uri, { texture, stamp });
        const cbs = this._pending.get(uri) || [];
        this._pending.delete(uri);
        for (const cb of cbs) {
            try {
                cb?.(texture);
            } catch (e) {
                this._log(e, 'dash: preview callback failed');
            }
        }
    }

    _find(uri, mime, cancel) {
        const file = Gio.File.new_for_uri(uri);
        file.query_info_async(THUMB_ATTRS, Gio.FileQueryInfoFlags.NONE, GLib.PRIORITY_LOW, cancel, (_f, res) => {
            let info = null;
            try {
                info = file.query_info_finish(res);
            } catch (e) {
                if (!cancel.is_cancelled()) this._resolve(uri, null, cancel);
                return;
            }
            if (cancel.is_cancelled()) return;
            const stamp = stampOf(info);
            const kept = this._mem.get(uri);
            if (kept?.stamp === stamp) {
                this._resolve(uri, kept.texture, cancel, stamp);
                return;
            }
            if (kept) {
                // The file changed since. Same mtime second but a new size:
                // the cached thumbnail may still show the old picture.
                this._mem.delete(uri);
                if (mtimeOfStamp(kept.stamp) === mtimeOfStamp(stamp)) this._untrusted.set(`${uri}|${stamp}`, true);
            }
            // An untrusted thumbnail is skipped: the file is decoded, or keeps its type icon.
            const trusted = !this._untrusted.has(`${uri}|${stamp}`);
            let path = null;
            if (trusted && info.get_attribute_boolean('thumbnail::is-valid-normal')) {
                path = info.get_attribute_byte_string('thumbnail::path-normal');
            } else if (trusted && info.get_attribute_boolean('thumbnail::is-valid-large')) {
                path = info.get_attribute_byte_string('thumbnail::path-large');
            }
            if (path) {
                this._loadCached(uri, Gio.File.new_for_path(path), cancel, stamp);
            } else if (mime.startsWith('image/')
                && info.get_file_type() === Gio.FileType.REGULAR
                && info.get_size() <= MAX_SOURCE_BYTES
                && !this._failed.has(`${uri}|${stamp}`)) {
                this._queue.push({ uri, file, cancel, stamp });
                this._pump();
            } else if (mime.startsWith('audio/')) {
                this._cover(uri, file, cancel);
            } else {
                this._resolve(uri, null, cancel);
            }
        });
    }

    // A cached thumbnail: checked for size first, then read whole and decoded
    // with GTK's loader. The read stops at the limit, so a file that grew or was
    // replaced after the check costs no more than one that was turned down.
    _loadCached(uri, thumb, cancel, stamp) {
        thumb.query_info_async('standard::size,standard::type', Gio.FileQueryInfoFlags.NONE,
            GLib.PRIORITY_LOW, cancel, (_t, res) => {
                let info;
                try {
                    info = thumb.query_info_finish(res);
                } catch (e) {
                    this._resolve(uri, null, cancel);
                    return;
                }
                const size = info.get_size();
                if (info.get_file_type() !== Gio.FileType.REGULAR || size <= 0 || size > MAX_CACHED_BYTES) {
                    this._resolve(uri, null, cancel);
                    return;
                }
                let stream = null;
                let total = 0;
                const chunks = [];
                const end = (texture, e = null) => {
                    stream?.close_async(GLib.PRIORITY_LOW, null, null);
                    if (e && !cancel.is_cancelled()) this._log(e, `dash: bad cached thumbnail ${thumb.get_path()}`);
                    this._resolve(uri, texture, cancel, stamp);
                };
                const read = () => stream.read_bytes_async(CHUNK, GLib.PRIORITY_LOW, cancel, (_s, res3) => {
                    let texture = null;
                    try {
                        const bytes = stream.read_bytes_finish(res3);
                        total += bytes.get_size();
                        if (total > MAX_CACHED_BYTES) {
                            end(null);
                            return;
                        }
                        if (bytes.get_size() > 0) {
                            chunks.push(bytes);
                            read();
                            return;
                        }
                        const png = concat(chunks);
                        const dims = pngSize(png.subarray(0, 24));
                        if (dims && dims.width > 0 && dims.height > 0
                            && dims.width <= MAX_CACHED_PX && dims.height <= MAX_CACHED_PX) {
                            texture = Gdk.Texture.new_from_bytes(new GLib.Bytes(png));
                        }
                    } catch (e) {
                        end(null, e);
                        return;
                    }
                    end(texture);
                });
                thumb.read_async(GLib.PRIORITY_LOW, cancel, (_t2, res2) => {
                    try {
                        stream = thumb.read_finish(res2);
                    } catch (e) {
                        end(null, e);
                        return;
                    }
                    read();
                });
            });
    }

    // An audio file: the cover image in its folder, previewed like any image.
    _cover(uri, file, cancel) {
        const dir = file.get_parent();
        if (!dir) {
            this._resolve(uri, null, cancel);
            return;
        }
        const dirUri = dir.get_uri();
        const viaCover = (coverUri) => {
            if (!coverUri) {
                this._resolve(uri, null, cancel);
                return;
            }
            this._request(coverUri, 'image/jpeg', (t) => this._resolve(uri, t, cancel));
        };
        if (this._covers.has(dirUri)) {
            viaCover(this._covers.get(dirUri));
            return;
        }
        dir.enumerate_children_async('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS,
            GLib.PRIORITY_LOW, cancel, (_d, res) => {
                let en;
                try {
                    en = dir.enumerate_children_finish(res);
                } catch (e) {
                    if (!cancel.is_cancelled()) this._covers.set(dirUri, null);
                    this._resolve(uri, null, cancel);
                    return;
                }
                // One batch is enough: a cover sits next to the tracks, and a
                // folder with hundreds of entries is not worth listing whole.
                en.next_files_async(200, GLib.PRIORITY_LOW, cancel, (_e, res2) => {
                    let names = [];
                    try {
                        names = en.next_files_finish(res2).map((i) => i.get_name());
                    } catch (e) { /* cancelled or unreadable */ }
                    en.close_async(GLib.PRIORITY_LOW, null, null);
                    if (cancel.is_cancelled()) return;
                    const name = pickCover(names);
                    const coverUri = name ? dir.get_child(name).get_uri() : null;
                    this._covers.set(dirUri, coverUri);
                    viaCover(coverUri);
                });
            });
    }

    // One decode at a time, within the budget.
    _pump() {
        if (this._inflight > 0) return;
        while (this._queue.length) {
            const job = this._queue.shift();
            if (job.cancel.is_cancelled()) continue;
            if (this._budget <= 0) {
                this._resolve(job.uri, null, job.cancel);
                continue;
            }
            this._budget--;
            this._inflight++;
            this._decode(job, () => {
                this._inflight--;
                this._pump();
            });
            return;
        }
    }

    _decode({ uri, file, cancel, stamp }, done) {
        // The decode's own cancellable: the deadline cancels it, and so does
        // end(), through this._decoding.
        const own = new Gio.Cancellable();
        this._decoding = own;
        let answered = false;
        const answer = (texture) => {
            if (answered) return;
            answered = true;
            if (!texture && !cancel.is_cancelled()) this._failed.set(`${uri}|${stamp}`, true);
            this._resolve(uri, texture, cancel, stamp);
        };
        // A slow read gets no preview after the deadline, and is cancelled.
        // It keeps the decode slot until it has really stopped, so two
        // decodes never run at once. A read that cannot be cancelled (the
        // file swapped for a FIFO after the lookup, which blocks the open)
        // keeps the slot for good: the Dash then shows type icons for photos
        // without a cached thumbnail.
        let timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, DECODE_TIMEOUT_MS, () => {
            timer = 0;
            own.cancel();
            answer(null);
            return GLib.SOURCE_REMOVE;
        });
        this._readPhoto(file, own, (texture, error) => {
            if (timer) GLib.source_remove(timer);
            timer = 0;
            if (error && !own.is_cancelled()) this._log(error, `dash: no preview for ${uri}`);
            answer(texture);
            if (this._decoding === own) this._decoding = null;
            // The decoder's full-size frame is freed only when the JS heap is
            // collected, and nothing else collects between decodes. Without
            // this, each decode would add up to 64 MB until a collection. The
            // collection waits for an idle moment, when this decode's
            // callbacks have returned and its loader is unreachable, and the
            // next decode starts after it.
            GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
                System.gc();
                done();
                return GLib.SOURCE_REMOVE;
            });
        });
    }

    // The checks run on the stream the decoder reads from, so a file swapped
    // after the lookup is caught. The decoder is chosen from the file's first
    // bytes, PNG or JPEG only, and the size its header declares is checked
    // before any decoder sees a byte. Callbacks, not promises: a promise does
    // not resume while a caller up the stack is iterating the main context.
    // `done(texture, error)` is called once, texture null for no preview.
    _readPhoto(file, cancel, done) {
        let stream = null;
        let loader = null;
        let closed = false;
        let rejected = false;
        let total = 0;
        const chunks = [];
        const close = () => {
            if (!loader || closed) return;
            closed = true;
            loader.close();
        };
        const end = (texture, error = null) => {
            if (!texture) {
                try {
                    close();
                } catch (e) { /* the decode has failed already */ }
            }
            stream?.close_async(GLib.PRIORITY_LOW, null, null);
            done(texture, error);
        };
        // Any throw in a step ends the decode without a preview.
        const step = (fn) => (...args) => {
            try {
                fn(...args);
            } catch (e) {
                end(null, e);
            }
        };
        const read = (next) => stream.read_bytes_async(CHUNK, GLib.PRIORITY_LOW, cancel,
            step((_s, res) => next(stream.read_bytes_finish(res))));
        const feed = (bytes) => {
            if (bytes.get_size() > 0) {
                total += bytes.get_size();
                // The file can grow after the size check.
                if (total > MAX_SOURCE_BYTES) {
                    end(null);
                    return;
                }
                loader.write_bytes(bytes);
                if (rejected) end(null);
                else read(feed);
                return;
            }
            close();
            let pb = rejected ? null : loader.get_pixbuf();
            if (!pb) {
                end(null);
                return;
            }
            pb = pb.apply_embedded_orientation() || pb;
            end(Gdk.MemoryTexture.new(
                pb.get_width(), pb.get_height(),
                pb.get_has_alpha() ? Gdk.MemoryFormat.R8G8B8A8 : Gdk.MemoryFormat.R8G8B8,
                pb.read_pixel_bytes(), pb.get_rowstride()));
        };
        // A JPEG's size can sit behind a large EXIF block, so the header is
        // looked for in the first HEADER_BYTES, not just one chunk.
        const sniff = (bytes) => {
            if (bytes.get_size() > 0) {
                chunks.push(bytes);
                total += bytes.get_size();
            }
            const head = imageHeader(concat(chunks));
            if (!head) {
                if (bytes.get_size() > 0 && total < HEADER_BYTES) read(sniff);
                else end(null);
                return;
            }
            if (head.width <= 0 || head.height <= 0 || head.width > MAX_DECODE_PX || head.height > MAX_DECODE_PX) {
                end(null);
                return;
            }
            loader = GdkPixbuf.PixbufLoader.new_with_type(head.format);
            loader.connect('size-prepared', (l, w, h) => {
                // The decoder's own reading of the size, as a second check.
                if (w > MAX_DECODE_PX || h > MAX_DECODE_PX) {
                    rejected = true;
                    l.set_size(1, 1);
                    return;
                }
                const scale = Math.min(1, SIZE / Math.max(w, h));
                l.set_size(Math.max(1, Math.round(w * scale)), Math.max(1, Math.round(h * scale)));
            });
            for (const c of chunks) {
                loader.write_bytes(c);
                if (rejected) {
                    end(null);
                    return;
                }
            }
            read(feed);
        };
        file.read_async(GLib.PRIORITY_LOW, cancel, step((_f, res) => {
            stream = file.read_finish(res);
            stream.query_info_async('standard::type,standard::size', GLib.PRIORITY_LOW, cancel, step((_s, res2) => {
                const info = stream.query_info_finish(res2);
                if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_size() > MAX_SOURCE_BYTES) end(null);
                else read(sniff);
            }));
        }));
    }
}
