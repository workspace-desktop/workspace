// Runs inside the sandbox: turns a picture file into plain pixels, so that a
// broken or hostile file never reaches the process that draws the desktop.
//   stdin: one line, { file, width, height, cover }   stdout: one line, { width, height } and then RGBA
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const Unix = await import('gi://GioUnix?version=2.0').then((m) => m.default, () => Gio);
const input = new Gio.DataInputStream({ base_stream: new (Unix.InputStream ?? Unix.UnixInputStream)({ fd: 0 }) });
const output = new (Unix.OutputStream ?? Unix.UnixOutputStream)({ fd: 1 });
const say = (o) => output.write_all(new TextEncoder().encode(`${JSON.stringify(o)}\n`), null);

// What one decode may hold, about 12 million pixels of a photo. lib/budget.js
// gives this sandbox PICTURE_MEMORY, and gjs with GTK takes the rest of it.
const DECODE_BYTES = 87.5e6;
const SVG_BYTES = 4 * 1024 * 1024;
class Refused extends Error {}

/**
 * [width, height, bytes a pixel as stored] of a PNG or JPEG from the start of
 * its file, or null for anything else. A JPEG may have its size after other parts,
 * so this walks them. A JPEG whose size is not in `b` counts as damaged.
 */
function rasterSize(b) {
    const at = (i, n) => { let v = 0; for (let k = 0; k < n; k++) v = v * 256 + (b[i + k] ?? 0); return v; };
    if (b.length >= 26 && at(0, 4) === 0x89504e47 && at(12, 4) === 0x49484452) return [at(16, 4), at(20, 4), b[24] === 16 ? 8 : 4];
    if (at(0, 2) !== 0xffd8) return null;
    for (let i = 2; i + 9 < b.length;) {
        if (b[i] !== 0xff) throw new Error('no size');
        const kind = b[i + 1];
        if (kind === 0xff) { i++; continue; }
        if (kind === 0xd8 || kind === 0x01 || (kind >= 0xd0 && kind <= 0xd7)) { i += 2; continue; }
        // Every start-of-frame kind has the size, except the three that are tables.
        if (kind >= 0xc0 && kind <= 0xcf && kind !== 0xc4 && kind !== 0xc8 && kind !== 0xcc) return [at(i + 7, 2), at(i + 5, 2), Math.max(3, b[i + 9])];
        i += 2 + at(i + 2, 2);
    }
    throw new Error('no size');
}

try {
    const { file, svg, width, height, cover } = JSON.parse(input.read_line_utf8(null)[0]);
    const { default: Pixbuf } = await import('gi://GdkPixbuf?version=2.0');
    // The file is read once and handed on as it is. A copy in JavaScript would
    // count against the memory twice.
    const [bytes] = Gio.File.new_for_path(file).load_bytes(null);
    const start = Gio.MemoryInputStream.new_from_bytes(bytes).read_bytes(262144, null).toArray();
    const head = new TextDecoder().decode(start.slice(0, 1024));
    const fit = (w, h) => {
        if (!(w > 0 && h > 0) || w * h > 50e6) throw new Error('The picture is too large');
        const k = (cover ? Math.max : Math.min)(width / w, height / h);
        return [Math.max(1, Math.round(w * k)), Math.max(1, Math.round(h * k))];
    };
    let pix;
    const raster = rasterSize(start);
    if (raster) {
        // Decoding holds the file, the picture as it is stored and the picture once
        // more as RGBA. Above DECODE_BYTES that does not fit in the memory of this
        // sandbox, so it is refused before decoding starts, with a sentence that
        // says why.
        const [w, h, stored] = raster;
        if (bytes.get_size() + w * h * (stored + 4) > DECODE_BYTES) {
            const most = Math.max(0, Math.floor((DECODE_BYTES - bytes.get_size()) / (stored + 4) / 1e5) / 10);
            throw new Refused(`The picture is too large. A file like this one can have at most ${most} million pixels, and it is ${w} x ${h}`);
        }
    }
    if (!raster && (svg || /<svg[\s>]/i.test(head))) {
        if (bytes.get_size() > SVG_BYTES) throw new Refused('The picture is too large. An SVG file can have at most 4 MB');
        const { default: Rsvg } = await import('gi://Rsvg?version=2.0');
        const { default: cairo } = await import('cairo');
        const handle = Rsvg.Handle.new_from_data(bytes.toArray());
        const [known, w0, h0] = handle.get_intrinsic_size_in_pixels();
        const box = handle.get_intrinsic_dimensions();
        const [w, h] = known ? [w0, h0] : box[4] ? [box[5].width, box[5].height] : [100, 100];
        const [pw, ph] = fit(w, h);
        // A cover picture is drawn into the box itself, so what sticks out is cut off.
        const [sw, sh] = cover ? [Math.min(pw, width), Math.min(ph, height)] : [pw, ph];
        const surface = new cairo.ImageSurface(cairo.Format.ARGB32, sw, sh);
        const cr = new cairo.Context(surface);
        handle.render_document(cr, new Rsvg.Rectangle({ x: (sw - pw) / 2, y: (sh - ph) / 2, width: pw, height: ph }));
        cr.$dispose();
        const { default: Gdk } = await import('gi://Gdk?version=4.0');
        pix = Gdk.pixbuf_get_from_surface(surface, 0, 0, sw, sh);
    } else if (raster) {
        // GTK's own PNG and JPEG readers need no helper program, unlike the newer
        // image loaders, which start a sandbox of their own and cannot do it here.
        const { default: Gdk } = await import('gi://Gdk?version=4.0');
        const texture = Gdk.Texture.new_from_bytes(bytes);
        fit(texture.get_width(), texture.get_height());
        const loader = Gdk.TextureDownloader.new(texture);
        loader.set_format(Gdk.MemoryFormat.R8G8B8A8);
        const [raw, stride] = loader.download_bytes();
        pix = Pixbuf.Pixbuf.new_from_bytes(raw, Pixbuf.Colorspace.RGB, true, 8, texture.get_width(), texture.get_height(), stride);
        const [pw, ph] = fit(pix.get_width(), pix.get_height());
        if (pw < pix.get_width()) pix = pix.scale_simple(pw, ph, Pixbuf.InterpType.BILINEAR);
        // A cover picture keeps only the middle part that fills the box.
        const [sw, sh] = [Math.min(pix.get_width(), width), Math.min(pix.get_height(), height)];
        if (cover && (sw < pix.get_width() || sh < pix.get_height())) {
            const cut = Pixbuf.Pixbuf.new(Pixbuf.Colorspace.RGB, pix.get_has_alpha(), 8, sw, sh);
            pix.copy_area(Math.floor((pix.get_width() - sw) / 2), Math.floor((pix.get_height() - sh) / 2), sw, sh, cut, 0, 0);
            pix = cut;
        }
    } else {
        throw new Error('not a picture this reads');
    }
    if (!pix.get_has_alpha()) pix = pix.add_alpha(false, 0, 0, 0);
    const [w, h, stride] = [pix.get_width(), pix.get_height(), pix.get_rowstride()];
    say({ width: w, height: h, stride });
    output.write_bytes(pix.read_pixel_bytes(), null);
} catch (e) {
    say({ error: e instanceof Refused ? e.message : 'It must be a PNG, JPEG or SVG picture that is not damaged' });
}
