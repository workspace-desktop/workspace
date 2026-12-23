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

/** The pixels of the pictures inside an SVG. Infinity when that cannot be told. */
function embedded(svg) {
    // Both can hide a tag from the search below: an encoding that spells "<" in another
    // way, such as UTF-7, and entities with a number for it.
    if (/^\s*<\?xml[^>]*\bencoding\s*=\s*["'](?!utf-8|us-ascii|iso-8859|windows-125)/i.test(svg)) return Infinity;
    if (/<!ENTITY/i.test(svg) && /&#|<!ENTITY\s+%/i.test(svg)) return Infinity;
    let sum = 0;
    for (const [tag] of svg.matchAll(/<(?:[\w.-]+:)?(?:image|feImage)\b(?:[^>"']|"[^"]*"|'[^']*')*/gi)) {
        for (const [, , href] of tag.matchAll(/\bhref\s*=\s*(["'])(.*?)\1/gis)) {
            // Inkscape writes line breaks in the data as "&#10;".
            const data = /^\s*data:image\/[a-z+]+;base64,([\sA-Za-z0-9+/=]+)$/i.exec(href.replace(/&#(?:10|13|x[ad]);/gi, ''))?.[1];
            if (!data) return Infinity;
            const start = data.slice(0, HEAD * 2).replace(/\s/g, '');
            sum += pixels(imageHeader(GLib.base64_decode(start.slice(0, start.length & ~3))));
        }
    }
    return sum;
}

/**
 * A regular file of at most 2 MB that is a PNG or JPEG of at most 4 million
 * pixels, an SVG whose pictures keep to the same limit, or an XPM. A directory,
 * a device such as /dev/zero or a FIFO would hand GTK something it cannot load
 * or never finishes reading. Size 0 also rules out procfs files.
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
        if (start.startsWith('/* XPM */')) return true; // text with a letter or more for each pixel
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
