// Whether GTK may load an icon file. GTK decodes a picture whole, at its full
// size and in this process, and any app can name a file in its .desktop file.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { imageHeader } from '../../the-bar/dash-model.js';

const MAX_BYTES = 2 * 1024 * 1024;
// 16 MB decoded. A flat picture packs a thousand to one, so the file size says little.
const MAX_PIXELS = 2048 * 2048;
const HEAD = 64 * 1024;

const pixels = (image) => (image && image.width > 0 && image.height > 0 ? image.width * image.height : Infinity);

// Ways to make GTK read another document than the text searched below: "<" spelled in another
// encoding, NUL (UTF-16 without a mark), attributes from the document type, included files, and
// entities other than the name spaces that Illustrator writes.
const OTHER_TEXT = /^\s*<\?xml[^>]*\bencoding\s*=\s*["'](?!utf-8|us-ascii|iso-8859|windows-125)|\0|<!ATTLIST|<(?:[^\s<>"'=/]+:)?include\b|<!ENTITY(?!\s+[\w.-]+\s+(?:"http[^"'<>&]*"|'http[^"'<>&]*')\s*>)/i;
const letter = (code) => (code <= 0x10ffff ? String.fromCodePoint(code) : ' ');
/** The text without the escapes of XML and styles. An escaped bracket opens no url(). */
const spelled = (text) => text
    .replace(/&#(?:x([0-9a-f]{1,8})|(\d{1,9}));/gi, (_all, hex, dec) => letter(hex ? parseInt(hex, 16) : Number(dec)))
    .replace(/\\(?:([0-9a-f]{1,6})\s?|([^\n]))/gi, (_all, hex, other) => (hex ? letter(parseInt(hex, 16)) : other).replace('(', ' '));

/**
 * The pixels of the pictures inside an SVG. Infinity when that cannot be told.
 * Every link in the file counts, whatever it belongs to: a "use" or a fill can
 * load a whole SVG, and a quote in a comment can blur where a tag ends.
 */
function embedded(svg) {
    if (OTHER_TEXT.test(svg)) return Infinity;
    if (/@import|(?<![\w-])url\((?!\s*(?:(?:["']|&quot;|&apos;)\s*)?#)/i.test(spelled(svg))) return Infinity;
    let sum = 0;
    for (const [, , href] of svg.matchAll(/\bhref\s*=\s*(["'])(.*?)\1/gis)) {
        if (/^(?:#[^"'<>&]*)?$/.test(href)) continue;
        // Inkscape writes line breaks in the data as "&#10;".
        const data = /^\s*data:image\/[a-z+]+;base64,([\sA-Za-z0-9+/=]+)$/i.exec(href.replace(/&#(?:10|13|x[ad]);/gi, ''))?.[1];
        if (!data) return Infinity;
        const start = data.slice(0, HEAD * 2).replace(/\s/g, '');
        sum += pixels(imageHeader(GLib.base64_decode(start.slice(0, start.length & ~3))));
    }
    return sum;
}

// The size in an XPM is the first string of the array. GTK takes it as it is,
// also when the rows are missing.
const XPM = /^\/\* XPM \*\/(?:[^{"/]|\/\*[^*]*\*\/)*\{(?:\s|\/\*[^*]*\*\/)*"\s*(\d+)\s+(\d+)\s/;

/**
 * A regular file of at most 2 MB that is a PNG or JPEG of at most 4 million
 * pixels, an SVG whose pictures keep to the same limit, or an XPM of that size.
 * A directory, a device such as /dev/zero or a FIFO would hand GTK something it
 * cannot load or never finishes reading. Size 0 also rules out procfs files.
 */
export function iconFileUsable(path) {
    let stream = null;
    try {
        const file = Gio.File.new_for_path(path);
        const info = file.query_info('standard::type,standard::size', Gio.FileQueryInfoFlags.NONE, null);
        const size = info.get_size();
        if (info.get_file_type() !== Gio.FileType.REGULAR || size <= 0 || size > MAX_BYTES) return false;
        stream = file.read(null);
        const head = stream.read_bytes(HEAD, null).toArray();
        const image = imageHeader(head);
        if (image) return pixels(image) <= MAX_PIXELS;
        const text = new TextDecoder();
        const start = text.decode(head.subarray(0, 256)).trimStart();
        if (start.startsWith('/* XPM */')) {
            const [, width, height] = XPM.exec(text.decode(head).trimStart()) ?? [];
            return pixels({ width, height }) <= MAX_PIXELS;
        }
        if (!start.startsWith('<')) return false;
        const rest = stream.read_bytes(MAX_BYTES, null).toArray();
        const all = new Uint8Array(head.length + rest.length);
        all.set(head);
        all.set(rest, head.length);
        return embedded(text.decode(all)) <= MAX_PIXELS;
    } catch (_e) {
        return false;
    } finally {
        try { stream?.close(null); } catch (_e) { /* read only */ }
    }
}
