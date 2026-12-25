// GdkPixbuf's async stream loader can finish a large JPEG on the caller's
// main loop. Keep both decoding and scaling out of the Settings process.
import GdkPixbuf from 'gi://GdkPixbuf';
import Gio from 'gi://Gio';
import System from 'system';

const [path, ...args] = ARGV;
// A program that started before an update passes only the first three.
const [width, height, maxDecode, under = 0x1e1e22ff, turn = 0] = args.map(Number);
if (![width, height].every(n => Number.isInteger(n) && n > 0 && n <= 4096)
    || !Number.isInteger(maxDecode) || maxDecode < 0 || maxDecode > 4096
    || !Number.isInteger(under) || under < 0 || under > 0xffffffff) System.exit(1);

const file = Gio.File.new_for_path(path);
if (file.query_file_type(Gio.FileQueryInfoFlags.NONE, null) !== Gio.FileType.REGULAR)
    System.exit(1);

const Pixbuf = GdkPixbuf.Pixbuf;
let pixels, turned = false;
if (maxDecode) {
    // Scale straight into the crop. A very wide panorama must never need
    // an intermediate image as wide as the panorama at the target height.
    const stored = Pixbuf.new_from_file_at_scale(path,
        Math.min(maxDecode, width * 2), Math.min(maxDecode, height * 2), true);
    const src = turn ? stored.apply_embedded_orientation() : stored;
    const scale = Math.max(width / src.width, height / src.height);
    pixels = Pixbuf.new(GdkPixbuf.Colorspace.RGB, true, 8, width, height);
    pixels.fill(under);
    src.composite(pixels, 0, 0, width, height,
        (width - src.width * scale) / 2, (height - src.height * scale) / 2,
        scale, scale, GdkPixbuf.InterpType.BILINEAR, 255);
} else {
    // The avatar caller already computed the fitted size of the stored picture. A camera can
    // store it lying down. Turn it, and say so in one more byte. Keep transparency.
    const src = Pixbuf.new_from_file(path).apply_embedded_orientation();
    turned = src.width !== src.height && width !== height && src.width > src.height !== width > height;
    const fit = turned ? src.scale_simple(height, width, GdkPixbuf.InterpType.BILINEAR)
        : src.scale_simple(width, height, GdkPixbuf.InterpType.BILINEAR);
    pixels = fit.has_alpha ? fit : fit.add_alpha(false, 0, 0, 0);
}
const OutputStream = (await import('gi://GioUnix').catch(() => null))?.default.OutputStream ?? Gio.UnixOutputStream;
const out = OutputStream.new(1, false);
out.write_all(pixels.get_pixels(), null);
if (!maxDecode) out.write_all([turned ? 1 : 0], null);
