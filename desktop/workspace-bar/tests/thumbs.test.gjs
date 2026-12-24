// thumbs.js against a scratch thumbnail cache: a valid cached thumbnail is
// used, a stale or oversized one is not, a kept preview is dropped once its
// file changes, a song shows its folder's cover (also one added later), a
// cancelled open calls nothing back, and only local files are looked up.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/thumbs.test.gjs
//
// GLib reads XDG_CACHE_HOME once per process, so the test runs itself again
// with XDG_CACHE_HOME pointing at a temporary folder, and never touches the
// real thumbnail cache.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import System from 'system';

const CHILD = 'WS_THUMBS_TEST_CACHE';
if (!GLib.getenv(CHILD)) {
    const tmp = GLib.dir_make_tmp('ws-thumbs-XXXXXX');
    const self = Gio.File.new_for_uri(import.meta.url).get_path();
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.NONE });
    launcher.setenv(CHILD, tmp, true);
    launcher.setenv('XDG_CACHE_HOME', `${tmp}/cache`, true);
    let ok = false;
    try {
        ok = launcher.spawnv(['gjs', '-m', self]).wait_check(null);
    } catch (e) {
        printerr(e.message);
    }
    const rmTree = (f) => {
        const en = f.enumerate_children('standard::name,standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        for (let i = en.next_file(null); i; i = en.next_file(null)) {
            const c = f.get_child(i.get_name());
            if (i.get_file_type() === Gio.FileType.DIRECTORY) rmTree(c);
            else c.delete(null);
        }
        f.delete(null);
    };
    try {
        rmTree(Gio.File.new_for_path(tmp));
    } catch (e) {
        printerr(`could not remove ${tmp}: ${e.message}`);
    }
    System.exit(ok ? 0 : 1);
}

const { Thumbnails: Base } = await import('../thumbs.js');
// Errors thumbs.js catches go to its log; print them, so a failure says why.
class Thumbnails extends Base {
    constructor(opts = {}) {
        super({ log: (e, m) => printerr(`${m}: ${e}`), ...opts });
    }
}

const check = (c, m) => {
    if (!c) {
        printerr(`FAIL ${m}`);
        System.exit(1);
    }
    print(`ok ${m}`);
};
const waitFor = (pred, ms = 5000) => {
    const end = Date.now() + ms;
    while (!pred() && Date.now() < end) GLib.MainContext.default().iteration(false);
    return pred();
};

const root = GLib.getenv(CHILD);
const cacheDir = `${root}/cache/thumbnails/normal`;
GLib.mkdir_with_parents(cacheDir, 0o700);
GLib.mkdir_with_parents(`${root}/files/Album`, 0o700);

// A small RGBA texture as PNG bytes, from GTK's own encoder.
const pngOf = (w, h) => {
    const data = new Uint8Array(w * h * 4).fill(200);
    const tex = Gdk.MemoryTexture.new(w, h, Gdk.MemoryFormat.R8G8B8A8, new GLib.Bytes(data), w * 4);
    return tex.save_to_png_bytes().toArray();
};

// PNG tEXt chunks, inserted before IEND: what a thumbnailer writes.
const crcTable = (() => {
    const t = new Uint32Array(256);
    for (let n = 0; n < 256; n++) {
        let c = n;
        for (let k = 0; k < 8; k++) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
        t[n] = c >>> 0;
    }
    return t;
})();
const crc32 = (bytes) => {
    let c = 0xffffffff;
    for (const b of bytes) c = crcTable[(c ^ b) & 0xff] ^ (c >>> 8);
    return (c ^ 0xffffffff) >>> 0;
};
const u32 = (n) => [(n >>> 24) & 0xff, (n >>> 16) & 0xff, (n >>> 8) & 0xff, n & 0xff];
const withText = (png, pairs) => {
    const iend = png.length - 12;
    const chunks = [];
    for (const [k, v] of Object.entries(pairs)) {
        const body = new TextEncoder().encode(`tEXt${k}\0${v}`);
        chunks.push(...u32(body.length - 4), ...body, ...u32(crc32(body)));
    }
    return new Uint8Array([...png.slice(0, iend), ...chunks, ...png.slice(iend)]);
};

const write = (path, bytes) => GLib.file_set_contents(path, bytes);
const mtimeOf = (path) => Gio.File.new_for_path(path)
    .query_info('time::modified', Gio.FileQueryInfoFlags.NONE, null)
    .get_attribute_uint64('time::modified');
const cacheThumb = (path, w, h, mtime = mtimeOf(path), dir = cacheDir) => {
    const uri = Gio.File.new_for_path(path).get_uri();
    const md5 = GLib.compute_checksum_for_string(GLib.ChecksumType.MD5, uri, -1);
    write(`${dir}/${md5}.png`, withText(pngOf(w, h), { 'Thumb::URI': uri, 'Thumb::MTime': String(mtime) }));
    return uri;
};

const photo = `${root}/files/photo.png`;
write(photo, pngOf(400, 300));
const stale = `${root}/files/stale.png`;
write(stale, pngOf(300, 300));
const doc = `${root}/files/report.pdf`;
write(doc, new TextEncoder().encode('%PDF-1.4\n'));
const song = `${root}/files/Album/01 Song.mp3`;
write(song, new Uint8Array(64));
const cover = `${root}/files/Album/Cover.JPG`;
write(cover, pngOf(500, 500)); // the name decides, not the content

const photoUri = cacheThumb(photo, 128, 96);
const staleUri = cacheThumb(stale, 64, 64, 12345); // MTime that does not match
cacheThumb(cover, 120, 120);
// Only the 512 px size, as file managers make on a scaled screen.
const film = `${root}/files/film.mp4`;
write(film, new Uint8Array(64));
const xlarge = `${root}/cache/thumbnails/x-large`;
GLib.mkdir_with_parents(xlarge, 0o700);
const filmUri = cacheThumb(film, 512, 288, mtimeOf(film), xlarge);
const docUri = Gio.File.new_for_path(doc).get_uri();
const songUri = Gio.File.new_for_path(song).get_uri();

{
    // A valid cached thumbnail comes back through the callback, then from memory.
    const t = new Thumbnails({ budget: 0 });
    t.begin();
    let got = null;
    t.lookup(photoUri, 'image/png', (tex) => (got = tex));
    check(got === null, 'lookup is asynchronous');
    check(waitFor(() => got !== null), 'cached thumbnail arrives');
    check(got.get_width() === 128 && got.get_height() === 96, 'it is the cached picture, not the photo');
    let again = null;
    t.lookup(photoUri, 'image/png', (tex) => (again = tex));
    check(waitFor(() => again !== null) && again === got, 'second lookup gets the kept texture');
    check(t.keptBytes === 128 * 96 * 4, 'kept bytes count the pixels');

    let filmGot = null;
    t.lookup(filmUri, 'video/mp4', (tex) => (filmGot = tex));
    check(waitFor(() => filmGot !== null) && filmGot.get_width() === 512, 'a 512 px thumbnail counts too');

    // A stale thumbnail is ignored. With no decode budget nothing else is tried.
    let staleGot = null;
    t.lookup(staleUri, 'image/png', (tex) => (staleGot = tex));
    waitFor(() => false, 400);
    check(staleGot === null, 'stale thumbnail is not used, and no budget means no decode');

    // Two tiles asking for the same file both get the answer.
    const t2 = new Thumbnails({ budget: 0 });
    t2.begin();
    let a = null;
    let b = null;
    t2.lookup(photoUri, 'image/png', (tex) => (a = tex));
    t2.lookup(photoUri, 'image/png', (tex) => (b = tex));
    check(waitFor(() => a && b) && a === b, 'every waiting callback gets the texture');

    // A song without its own thumbnail shows the folder cover's thumbnail.
    let songGot = null;
    t.lookup(songUri, 'audio/mpeg', (tex) => (songGot = tex));
    check(waitFor(() => songGot !== null), 'song shows the folder cover');
    check(songGot.get_width() === 120, 'the cover comes from its cached thumbnail');

    // A song whose cover has no thumbnail, with no decode budget left, gets
    // no preview, and its request is finished: nothing stays waiting.
    const lone = `${root}/files/Other/02 Song.mp3`;
    GLib.mkdir_with_parents(`${root}/files/Other`, 0o700);
    write(lone, new Uint8Array(64));
    write(`${root}/files/Other/folder.jpg`, pngOf(300, 300)); // no cached thumbnail
    const loneUri = Gio.File.new_for_path(lone).get_uri();
    let loneGot = null;
    t.lookup(loneUri, 'audio/mpeg', (tex) => (loneGot = tex));
    check(waitFor(() => !t._pending.has(loneUri)), 'a song whose cover has no preview is finished');
    check(loneGot === null && t._pending.size === 0, 'it calls nothing back and nothing stays waiting');

    // A file with no thumbnail and no way to make one calls nothing back.
    let docGot = null;
    t.lookup(docUri, 'application/pdf', (tex) => (docGot = tex));
    waitFor(() => false, 300);
    check(docGot === null, 'a document without a cached thumbnail stays an icon');

    // Only local files.
    let remote = null;
    t.lookup('sftp://host/x.png', 'image/png', (tex) => (remote = tex));
    waitFor(() => false, 100);
    check(remote === null, 'remote files are not looked up');
}
{
    // A file replaced at the same URI: the kept preview is dropped. The new
    // mtime makes the cached thumbnail stale too, and with no decode budget
    // nothing comes back.
    const edited = `${root}/files/edited.png`;
    write(edited, pngOf(200, 200));
    const editedUri = cacheThumb(edited, 100, 100);
    const t = new Thumbnails({ budget: 0 });
    t.begin();
    let first = null;
    t.lookup(editedUri, 'image/png', (tex) => (first = tex));
    check(waitFor(() => first !== null), 'preview of the original file kept');
    write(edited, pngOf(220, 180));
    const info = new Gio.FileInfo();
    info.set_attribute_uint64('time::modified', mtimeOf(edited) + 60);
    Gio.File.new_for_path(edited).set_attributes_from_info(info, Gio.FileQueryInfoFlags.NONE, null);
    let second = null;
    t.lookup(editedUri, 'image/png', (tex) => (second = tex));
    waitFor(() => false, 400);
    check(second === null, 'a changed file does not get the old preview');
    check(t.keptBytes === 0, 'the stale preview is dropped from memory');
}
{
    // Closing the Dash cancels: a late answer is dropped.
    const t = new Thumbnails({ budget: 0 });
    t.begin();
    let got = null;
    t.lookup(photoUri, 'image/png', (tex) => (got = tex));
    t.end();
    waitFor(() => false, 400);
    check(got === null, 'no callback after end()');
    // The next open works again.
    t.begin();
    t.lookup(photoUri, 'image/png', (tex) => (got = tex));
    check(waitFor(() => got !== null), 'a new open looks it up again');
}
{
    // The pixel budget: the oldest preview goes first.
    const t = new Thumbnails({ budget: 0, maxBytes: 120 * 120 * 4 + 10 });
    t.begin();
    let p = null;
    let c = null;
    t.lookup(photoUri, 'image/png', (tex) => (p = tex));
    check(waitFor(() => p !== null), 'photo kept');
    const coverUri = Gio.File.new_for_path(cover).get_uri();
    t.lookup(coverUri, 'image/jpeg', (tex) => (c = tex));
    check(waitFor(() => c !== null), 'cover kept');
    check(t.keptBytes === 120 * 120 * 4, 'the photo made room for the cover');
}
{
    // With a budget, a photo without a thumbnail is decoded small. The decoder
    // may be unavailable (glycin needs user namespaces for its sandbox), so a
    // missing preview is allowed, but a preview must be at most 128 px.
    const t = new Thumbnails({ budget: 2 });
    t.begin();
    let got = null;
    t.lookup(staleUri, 'image/png', (tex) => (got = tex));
    waitFor(() => got !== null, 8000);
    if (got) check(got.get_width() <= 128 && got.get_height() <= 128, 'decoded preview is at most 128 px');
    else print('skip decode: no decoder available here');
}
{
    // Only PNG and JPEG are decoded, chosen by their first bytes, and only up
    // to 4096 px a side, read from the header before decoding. A small PNG can
    // declare a huge picture, and a PNG is decoded at full size first.
    const huge = `${root}/files/huge.png`;
    const bytes = pngOf(8, 8);
    const dv = new DataView(bytes.buffer, bytes.byteOffset);
    dv.setUint32(16, 10000);
    dv.setUint32(20, 10000);
    dv.setUint32(29, crc32(bytes.slice(12, 29))); // a valid IHDR, so only the size can refuse it
    write(huge, bytes);
    const notImage = `${root}/files/not-an-image.png`;
    write(notImage, new TextEncoder().encode('GIF89a, or anything else that is not a PNG or JPEG'));
    const named = `${root}/files/really-a-png.jpg`;
    write(named, pngOf(300, 200));
    const photoJpg = `${root}/files/photo.jpg`;
    const pb = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, 400, 300);
    pb.fill(0x336699ff);
    write(photoJpg, pb.save_to_bufferv('jpeg', [], [])[1]);
    const t = new Thumbnails({ budget: 4, log: () => {} });
    t.begin();
    const results = new Map();
    for (const path of [huge, notImage, named, photoJpg]) {
        const uri = Gio.File.new_for_path(path).get_uri();
        t.lookup(uri, 'image/png', (tex) => results.set(path, tex));
    }
    check(waitFor(() => t._pending.size === 0 && t._inflight === 0, 8000), 'the decodes are finished');
    check(!results.has(huge), 'a PNG declaring 10000x10000 is not decoded');
    check(!results.has(notImage), 'a file that is not a PNG or JPEG is not decoded');
    const ok = results.get(named);
    if (ok) check(ok.get_width() === 128 && ok.get_height() === 85, 'a PNG named .jpg is decoded as a PNG, at 128 px');
    else print('skip decode: no decoder available here');
    const jpg = results.get(photoJpg);
    if (jpg) check(jpg.get_width() === 128 && jpg.get_height() === 96, 'a JPEG is decoded at 128 px');
    else print('skip JPEG decode: no decoder available here');
}
{
    // A preview bigger than the whole pixel budget is shown but not kept.
    const t = new Thumbnails({ budget: 0, maxBytes: 1000 });
    t.begin();
    let got = null;
    t.lookup(photoUri, 'image/png', (tex) => (got = tex));
    check(waitFor(() => got !== null), 'a preview over the budget still arrives');
    check(t.keptBytes === 0, 'but it is not kept');
}
{
    // A cached PNG that declares more than 512 px is turned down before
    // decoding; a 256 px one is fine.
    const big = `${root}/files/big.png`;
    write(big, pngOf(40, 40));
    const bigUri = cacheThumb(big, 600, 600);
    const mid = `${root}/files/mid.png`;
    write(mid, pngOf(50, 50));
    const midUri = cacheThumb(mid, 256, 256);
    const t = new Thumbnails({ budget: 0 });
    t.begin();
    let bigGot = null;
    let midGot = null;
    t.lookup(bigUri, 'image/png', (tex) => (bigGot = tex));
    t.lookup(midUri, 'image/png', (tex) => (midGot = tex));
    check(waitFor(() => midGot !== null) && midGot.get_width() === 256, 'a 256 px cached thumbnail is used');
    check(waitFor(() => !t._pending.has(bigUri)), 'the oversized lookup is finished');
    check(bigGot === null, 'a cached thumbnail over 512 px is not decoded');
}
{
    // A cached thumbnail that grows between the size check and the read.
    const grown = Gio.File.new_for_path(`${root}/grown.png`);
    write(grown.get_path(), pngOf(100, 100));
    const small = grown.query_info('standard::size,standard::type', Gio.FileQueryInfoFlags.NONE, null);
    const png = pngOf(100, 100);
    const long = new Uint8Array(16 * 1024 * 1024);
    long.set(png);
    write(grown.get_path(), long);
    let taken = 0;
    const slow = {
        get_path: () => grown.get_path(),
        query_info_async: (_a, _f, _p, _c, cb) => cb(null, null),
        query_info_finish: () => small,
        read_async: (...args) => grown.read_async(...args),
        read_finish: (res) => {
            const stream = grown.read_finish(res);
            return {
                read_bytes_async: (...args) => stream.read_bytes_async(...args),
                read_bytes_finish: (r) => {
                    const bytes = stream.read_bytes_finish(r);
                    taken += bytes.get_size();
                    return bytes;
                },
                close_async: (...args) => stream.close_async(...args),
            };
        },
        load_bytes_async: (...args) => grown.load_bytes_async(...args),
        load_bytes_finish: (res) => {
            const out = grown.load_bytes_finish(res);
            taken += out[0].get_size();
            return out;
        },
    };
    const t = new Thumbnails({ budget: 0 });
    t.begin();
    let got;
    t._pending.set('file:///grown', [(tex) => (got = tex)]);
    t._loadCached('file:///grown', slow, t._cancel, '1:0:1');
    check(waitFor(() => got !== undefined) && got === null, 'a thumbnail that grew is not used');
    check(taken > 0 && taken <= 1024 * 1024 + 65536, 'and is not read to its end');
}
{
    // A file that changes size within the same mtime second: GIO still calls
    // the old thumbnail valid, so it is not used again.
    const same = `${root}/files/same.png`;
    write(same, pngOf(200, 200));
    const mtime = mtimeOf(same);
    const sameUri = cacheThumb(same, 90, 90, mtime);
    const t = new Thumbnails({ budget: 0 });
    t.begin();
    let first = null;
    t.lookup(sameUri, 'image/png', (tex) => (first = tex));
    check(waitFor(() => first !== null) && first.get_width() === 90, 'the cached thumbnail is used first');
    write(same, pngOf(240, 160));
    const info = new Gio.FileInfo();
    info.set_attribute_uint64('time::modified', mtime);
    Gio.File.new_for_path(same).set_attributes_from_info(info, Gio.FileQueryInfoFlags.NONE, null);
    check(mtimeOf(same) === mtime, 'the mtime second is unchanged');
    for (const round of [1, 2]) {
        t.begin();
        let again = null;
        t.lookup(sameUri, 'image/png', (tex) => (again = tex));
        check(waitFor(() => !t._pending.has(sameUri)), `the lookup is finished (open ${round})`);
        check(again === null, `the old thumbnail stays unused after a size change (open ${round})`);
    }
}
{
    // A file rewritten within the same second at the same length: only the
    // microseconds of its mtime change. The kept preview is not reused, and
    // the cached thumbnail, which records whole seconds, is not trusted.
    const twin = `${root}/files/twin.png`;
    write(twin, pngOf(200, 200));
    const twinUri = cacheThumb(twin, 80, 80);
    const t = new Thumbnails({ budget: 0 });
    t.begin();
    let first = null;
    t.lookup(twinUri, 'image/png', (tex) => (first = tex));
    check(waitFor(() => first !== null) && first.get_width() === 80, 'the cached thumbnail is used first');
    const before = Gio.File.new_for_path(twin).query_info('time::modified,time::modified-usec,standard::size',
        Gio.FileQueryInfoFlags.NONE, null);
    const info = new Gio.FileInfo();
    info.set_attribute_uint64('time::modified', before.get_attribute_uint64('time::modified'));
    info.set_attribute_uint32('time::modified-usec', before.get_attribute_uint32('time::modified-usec') === 500000 ? 600000 : 500000);
    Gio.File.new_for_path(twin).set_attributes_from_info(info, Gio.FileQueryInfoFlags.NONE, null);
    const after = Gio.File.new_for_path(twin).query_info('time::modified,time::modified-usec,standard::size',
        Gio.FileQueryInfoFlags.NONE, null);
    check(after.get_attribute_uint64('time::modified') === before.get_attribute_uint64('time::modified')
        && after.get_attribute_uint32('time::modified-usec') !== before.get_attribute_uint32('time::modified-usec')
        && after.get_size() === before.get_size(), 'same second and size, new microseconds');
    t.begin();
    let again = null;
    t.lookup(twinUri, 'image/png', (tex) => (again = tex));
    check(waitFor(() => !t._pending.has(twinUri)), 'the lookup is finished');
    check(again === null, 'the old preview is not reused after a same-second rewrite');
}
{
    // A cover added to the folder later is found on the next open.
    const dir = `${root}/files/Later`;
    GLib.mkdir_with_parents(dir, 0o700);
    const track = `${dir}/03 Song.mp3`;
    write(track, new Uint8Array(64));
    const trackUri = Gio.File.new_for_path(track).get_uri();
    const t = new Thumbnails({ budget: 0 });
    t.begin();
    let got = null;
    t.lookup(trackUri, 'audio/mpeg', (tex) => (got = tex));
    check(waitFor(() => t._pending.size === 0), 'a folder without a cover is looked at');
    check(got === null, 'and gives no preview');
    const late = `${dir}/cover.png`;
    write(late, pngOf(300, 300));
    cacheThumb(late, 110, 110);
    t.begin();
    t.lookup(trackUri, 'audio/mpeg', (tex) => (got = tex));
    check(waitFor(() => got !== null) && got.get_width() === 110, 'the next open finds the new cover');
}
print('all thumbs tests passed');
