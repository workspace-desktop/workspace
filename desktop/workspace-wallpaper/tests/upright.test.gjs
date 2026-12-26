// A wallpaper stands the way up the camera held it, at the size the screen needs.
// Run: gjs -m desktop/workspace-wallpaper/tests/upright.test.gjs
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GdkPixbuf from 'gi://GdkPixbuf';
import System from 'system';

import { upright } from '../texture-cache.js';

const { Pixbuf } = GdkPixbuf;
const [file] = Gio.File.new_tmp('wallpaper-XXXXXX.jpg');
let failed = 0;
const check = (what, seen, wanted) => {
    const ok = JSON.stringify(seen) === JSON.stringify(wanted);
    print(`${ok ? 'ok  ' : 'FAIL'} ${what}${ok ? '' : `: ${JSON.stringify(seen)}, not ${JSON.stringify(wanted)}`}`);
    failed += !ok;
};

// What the camera saw is red at the top left, green beside it, blue under it.
const TURN = { 1: 'NONE', 3: 'UPSIDEDOWN', 6: 'COUNTERCLOCKWISE', 8: 'CLOCKWISE' };
const shoot = (width, height, note) => {
    const seen = Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, width, height);
    seen.fill(0x000000ff);
    seen.new_subpixbuf(0, 0, width / 2, height / 2).fill(0xff0000ff);
    seen.new_subpixbuf(width / 2, 0, width / 2, height / 2).fill(0x00ff00ff);
    seen.new_subpixbuf(0, height / 2, width / 2, height / 2).fill(0x0000ffff);
    seen.rotate_simple(GdkPixbuf.PixbufRotation[TURN[note]]).savev(file.get_path(), 'jpeg', [], []);
    const [, jpeg] = file.load_contents(null);
    // Exif with one entry, the way to turn the picture.
    const exif = [0xff, 0xe1, 0, 34, 0x45, 0x78, 0x69, 0x66, 0, 0, 0x49, 0x49, 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, note, 0, 0, 0, 0, 0, 0, 0];
    file.replace_contents(new Uint8Array([...jpeg.subarray(0, 2), ...exif, ...jpeg.subarray(2)]), null, false, 0, null);
};
const corners = (pb) => [[1, 1], [6, 1], [1, 6]].map(([x, y]) => {
    const at = Math.floor(pb.height * y / 8) * pb.rowstride + Math.floor(pb.width * x / 8) * pb.n_channels;
    return ['red', 'green', 'blue'].filter((_, i) => pb.get_pixels()[at + i] > 200).join();
});

for (const note of [1, 3, 6, 8]) {
    for (const [width, height, w, h, wanted] of [[640, 480, 160, 90, [160, 120]], [480, 640, 160, 90, [160, 213]],
        [640, 480, 90, 160, [213, 160]], [480, 640, 90, 160, [120, 160]]]) {
        shoot(width, height, note);
        let decoded = 0;
        // As a wallpaper that covers the screen is loaded.
        const picture = upright((boxW, boxH) => {
            decoded++;
            const [, iw, ih] = Pixbuf.get_file_info(file.get_path());
            return iw / ih > boxW / boxH ? Pixbuf.new_from_file_at_scale(file.get_path(), -1, boxH, true)
                : Pixbuf.new_from_file_at_scale(file.get_path(), boxW, -1, true);
        }, w, h);
        check(`${width}x${height} with note ${note} covers ${w}x${h} upright`,
            [...corners(picture), picture.width, picture.height, decoded],
            ['red', 'green', 'blue', ...wanted, note < 5 ? 1 : 2]);
    }
}
file.delete(null);
System.exit(failed ? 1 : 0);
