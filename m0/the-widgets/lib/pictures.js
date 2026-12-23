// Pictures in a widget. A picture from the web goes through the same checks as
// ctx.fetch, waits in the cache folder, and the sandbox turns it into pixels.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { checkRequest } from './rules.js';
import { webProcess } from './run.js';
import { startInSandbox } from './sandbox.js';
import { CACHE_DIR } from './store.js';
import { fitsBox, PICTURE_MEMORY } from './budget.js';
import { inPlace } from './turns.js';

const PIXELS = 4e6;
export const KEEP_HOURS = 24;
const KEEP_FILES = 40;
const SECONDS = 20;

const age = (path) => {
    try {
        return (Date.now() / 1000 - Gio.File.new_for_path(path).query_info('time::modified', Gio.FileQueryInfoFlags.NONE, null).get_attribute_uint64('time::modified')) / 3600;
    } catch (e) {
        return Infinity;
    }
};

function tidy(dir) {
    const files = [];
    const list = Gio.File.new_for_path(dir).enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
    for (let i = list.next_file(null); i; i = list.next_file(null)) files.push(GLib.build_filenamev([dir, i.get_name()]));
    files.map((f) => [f, age(f)]).sort((a, b) => a[1] - b[1]).slice(KEEP_FILES).forEach(([f]) => GLib.unlink(f));
}

async function fromWeb(widget, settings, url, test) {
    const web = webProcess(widget, settings, test);
    const { entry, url: at, error } = checkRequest(url, 'GET', web.web, false);
    if (error) throw new Error(error);
    // The same rule as for ctx.fetch in lib/run.js: the user has not said yes yet.
    if (test && (entry.local || Object.keys(widget.manifest.permissions.keys).length > 0)) throw new Error(`A test run loads no picture from ${at.host}`);
    const dir = GLib.build_filenamev([CACHE_DIR, widget.id]);
    const path = GLib.build_filenamev([dir, GLib.compute_checksum_for_string(GLib.ChecksumType.SHA256, url, -1)]);
    if (age(path) < KEEP_HOURS) return path;
    GLib.mkdir_with_parents(dir, 0o700);
    try {
        await web.request({ url, method: 'GET', file: path });
        tidy(dir);
    } catch (e) {
        if (age(path) === Infinity) throw e; // an old picture is better than none
    } finally {
        // The picture's sandbox starts only once web.js is gone, so the two never
        // hold memory at the same time (lib/budget.js).
        web.close();
        let late = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, SECONDS, () => {
            late = 0;
            web.stop();
            return GLib.SOURCE_REMOVE;
        });
        await web.gone();
        if (late) GLib.source_remove(late);
    }
    return path;
}

// Reads exactly `n` bytes from `stream` into a new Uint8Array. Each part lands in
// place, so the host never holds the pixels twice while they come.
const readExactly = (stream, n) => new Promise((resolve, reject) => {
    const into = new Uint8Array(n);
    const next = (at) => {
        if (at === into.length) { resolve(into); return; }
        stream.read_bytes_async(Math.min(into.length - at, 1048576), GLib.PRIORITY_DEFAULT, null, (s, res) => {
            try {
                const b = s.read_bytes_finish(res);
                // The sandbox ended without the whole picture, mostly from too little memory.
                if (b.get_size() === 0) throw new Error('The picture could not be decoded. It is damaged or too large');
                into.set(b.toArray(), at);
                next(at + b.get_size());
            } catch (e) {
                reject(e);
            }
        });
    };
    next(0);
});

/**
 * The picture `src` of a widget, at most `width` by `height` pixels, or filling
 * them with `cover`: { width, height, stride, bytes } in RGBA. Throws a plain text.
 * `test` is for check and preview, which ask nothing of the local network. The
 * caller sets `job.gone` when nobody shows the picture any more. One that still
 * waits then never starts, so slow pictures cannot pile up behind each other.
 * Every picture is a sandbox with PICTURE_MEMORY, and lib/turns.js lets one
 * decode at a time.
 */
export const loadPicture = (...args) => inPlace('picture', () => load(...args));

// A picture of the folder is a plain file there. A link could show any picture of
// the user's on the card, so neither the file nor a folder on its way may be one.
function ownFile(dir, src) {
    const parts = src.split('/');
    parts.forEach((_p, i) => {
        let type;
        try {
            type = Gio.File.new_for_path(GLib.build_filenamev([dir, ...parts.slice(0, i + 1)]))
                .query_info('standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null).get_file_type();
        } catch (e) {
            throw new Error(`There is no picture "${src}" in the widget folder`);
        }
        const wanted = i === parts.length - 1 ? Gio.FileType.REGULAR : Gio.FileType.DIRECTORY;
        if (type === Gio.FileType.SYMBOLIC_LINK) throw new Error(`"${src}" is a link. A picture must be a file in the widget folder`);
        if (type !== wanted) throw new Error(`There is no picture "${src}" in the widget folder`);
    });
}

async function load(widget, settings, src, width, height, cover, test = false, job = null) {
    if (job?.gone) throw new Error('Nobody shows this picture any more');
    const k = Math.min(1, Math.sqrt(PIXELS / (width * height)));
    const [boxW, boxH] = [Math.max(1, Math.round(width * k)), Math.max(1, Math.round(height * k))];
    const own = !/^https?:/i.test(src);
    const path = own ? GLib.build_filenamev([widget.dir, src]) : await fromWeb(widget, settings, src, test);
    if (own) ownFile(widget.dir, src);
    const proc = startInSandbox('picture.js', { binds: [[path, '/picture']], memory: PICTURE_MEMORY });
    const timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, SECONDS, () => { proc.force_exit(); return GLib.SOURCE_CONTINUE; });
    try {
        const input = proc.get_stdin_pipe();
        input.write_all(new TextEncoder().encode(`${JSON.stringify({ file: '/picture', svg: /\.svg$/i.test(src), width: boxW, height: boxH, cover })}\n`), null);
        const out = proc.get_stdout_pipe();
        const head = [];
        for (;;) {
            const [byte] = await readExactly(out, 1);
            if (byte === 10) break;
            if (head.push(byte) > 500) throw new Error('The picture is broken');
        }
        const { error, width: w, height: h, stride } = JSON.parse(new TextDecoder().decode(new Uint8Array(head)));
        if (error) throw new Error(error);
        if (!fitsBox({ width: w, height: h, stride }, boxW, boxH)) throw new Error('The picture is broken');
        const size = stride * (h - 1) + w * 4;
        return { width: w, height: h, stride, bytes: await readExactly(out, size) };
    } catch (e) {
        throw new Error(e instanceof SyntaxError || e instanceof GLib.Error ? 'The picture is broken' : e.message);
    } finally {
        GLib.source_remove(timer);
        proc.force_exit();
    }
}
