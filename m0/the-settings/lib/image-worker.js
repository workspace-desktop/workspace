// GdkPixbuf's async stream loader can finish a large JPEG on the caller's
// main loop. Keep both decoding and scaling out of the Settings process.
import GdkPixbuf from 'gi://GdkPixbuf';
import Gio from 'gi://Gio';
import System from 'system';

const [path, ...args] = ARGV;
const [width, height, maxDecode] = args.map(Number);
if (![width, height].every(n => Number.isInteger(n) && n > 0 && n <= 4096)
    || !Number.isInteger(maxDecode) || maxDecode < 0 || maxDecode > 4096) System.exit(1);

const file = Gio.File.new_for_path(path);
if (file.query_file_type(Gio.FileQueryInfoFlags.NONE, null) !== Gio.FileType.REGULAR)
    System.exit(1);

const Pixbuf = GdkPixbuf.Pixbuf;
let pixels;
if (maxDecode) {
    // Scale straight into the crop. A very wide panorama must never need
    // an intermediate image as wide as the panorama at the target height.
    const src = Pixbuf.new_from_file_at_scale(path,
        Math.min(maxDecode, width * 2), Math.min(maxDecode, height * 2), true);
    const scale = Math.max(width / src.width, height / src.height);
    pixels = Pixbuf.new(GdkPixbuf.Colorspace.RGB, true, 8, width, height);
    pixels.fill(0x1e1e22ff);
    src.composite(pixels, 0, 0, width, height,
        (width - src.width * scale) / 2, (height - src.height * scale) / 2,
        scale, scale, GdkPixbuf.InterpType.BILINEAR, 255);
} else {
    // The avatar caller already computed the fitted size. Keep transparency.
    const src = Pixbuf.new_from_file_at_scale(path, width, height, false);
    pixels = src.has_alpha ? src : src.add_alpha(false, 0, 0, 0);
}
const OutputStream = (await import('gi://GioUnix').catch(() => null))?.default.OutputStream ?? Gio.UnixOutputStream;
OutputStream.new(1, false).write_all(pixels.get_pixels(), null);
