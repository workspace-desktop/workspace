import GdkPixbuf from 'gi://GdkPixbuf';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { loadAvatar, withNormalizedAvatar } from '../lib/avatar.js';
import { imagePixels } from '../lib/image.js';
import { privateBuses } from './private-buses.js';

privateBuses();
const root = GLib.getenv('WORKSPACE_TEST_ROOT');
const path = (name) => GLib.build_filenamev([root, name]);
const file = (name) => Gio.File.new_for_path(path(name));
function image(name, type, width, height) {
    // Fedora's image library writes no JPEG with an alpha channel.
    const pixbuf = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, type === 'png', 8, width, height);
    pixbuf.fill(0x5050aaff);
    pixbuf.savev(path(name), type, [], []);
}
function check(label, condition) {
    if (!condition) throw new Error(label);
    print(`ok - ${label}`);
}
async function refuses(name) {
    let normalized = false;
    try { await withNormalizedAvatar(path(name), () => { normalized = true; }); }
    catch { return !normalized; }
    return false;
}

image('source.jpg', 'jpeg', 512, 256);
image('large.png', 'png', 2049, 2);
file('symlink.jpg').make_symbolic_link(path('source.jpg'), null);
file('folder').make_directory(null);
const [, data] = GLib.file_get_contents(path('source.jpg'));
const padded = new Uint8Array(1024 * 1024 + 1);
padded.set(data);
GLib.file_set_contents(path('oversized.jpg'), padded);

let normalized;
await withNormalizedAvatar(path('source.jpg'), (png) => {
    normalized = Gio.File.new_for_path(png);
    const [format, width, height] = GdkPixbuf.Pixbuf.get_file_info(png);
    check('JPEG is scaled to a PNG that fits within 256 pixels', format?.get_name() === 'png' && width === 256 && height === 128);
    const permissions = normalized.get_parent().query_info('unix::mode', 0, null).get_attribute_uint32('unix::mode');
    check('the normalized PNG is inside a private directory', (permissions & 0o777) === 0o700);
    const fileMode = normalized.query_info('unix::mode', 0, null).get_attribute_uint32('unix::mode');
    check('only the owner can read or write the normalized PNG', (fileMode & 0o777) === 0o600);
});
check('the temporary PNG and directory are removed after the callback', !normalized.get_parent().query_exists(null));
try {
    await withNormalizedAvatar(path('source.jpg'), (png) => {
        normalized = Gio.File.new_for_path(png);
        throw new Error('simulated AccountsService rejection');
    });
} catch { /* The same cleanup runs after an AccountsService failure. */ }
check('the temporary directory is also removed when the callback fails', !normalized.get_parent().query_exists(null));
check('avatar rejects a symlink to a valid image', await refuses('symlink.jpg'));
check('avatar rejects a directory', await refuses('folder'));
check('avatar rejects a valid header in a file over 1 MiB', await refuses('oversized.jpg'));
check('avatar rejects a compressed image with a dimension over 2048 pixels', await refuses('large.png'));
check('avatar rejects a missing file without invoking the callback', await refuses('missing.png'));
const cancelled = new Gio.Cancellable();
cancelled.cancel();
let ranCancelled = false;
try { await loadAvatar(path('source.jpg'), cancelled); ranCancelled = true; }
catch { /* expected */ }
check('avatar load honors a cancelled cancellable', !ranCancelled);
// A camera held upright stores the picture lying down, with a note to turn it.
const note = [0xff, 0xe1, 0, 34, 0x45, 0x78, 0x69, 0x66, 0, 0, 0x49, 0x49, 42, 0, 8, 0, 0, 0, 1, 0, 0x12, 1, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0];
GLib.file_set_contents(path('turned.jpg'), new Uint8Array([...data.subarray(0, 2), ...note, ...data.subarray(2)]));
const turned = await loadAvatar(path('turned.jpg'));
check('a picture with a note to turn it stands upright', turned.get_width() === 32 && turned.get_height() === 64);
// The same for a picture that covers a frame, if its caller asks for it. The start menu
// does, a wallpaper's preview shows it like the desktop.
const halves = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, 512, 256);
halves.fill(0xff0000ff);
halves.new_subpixbuf(256, 0, 256, 256).fill(0x0000ffff);
halves.savev(path('halves.jpg'), 'jpeg', [], []);
const [, two] = GLib.file_get_contents(path('halves.jpg'));
GLib.file_set_contents(path('halves.jpg'), new Uint8Array([...two.subarray(0, 2), ...note, ...two.subarray(2)]));
const colors = async (turn, ...points) => {
    const data = (await imagePixels(path('halves.jpg'), 64, 64, null, 128, { turn })).get_data();
    return points.map(([x, y]) => ['red', 'green', 'blue'].filter((_, i) => data[(y * 64 + x) * 4 + i] > 200).join()).join(' ');
};
check('a picture that covers a frame stands upright too', await colors(true, [32, 4], [32, 59]) === 'red blue');
check('and lies as it is stored in a preview', await colors(false, [4, 32], [59, 32]) === 'red blue');
const clear = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, true, 8, 64, 64);
clear.fill(0);
clear.savev(path('clear.png'), 'png', [], []);
const seen = async (...under) => [...(await imagePixels(path('clear.png'), 64, 64, null, 128, ...under.map((color) => ({ under: color })))).get_data().subarray(0, 4)];
check('a see-through picture is dark in a preview and stays see-through in the menu',
    `${await seen()} ${(await seen(0))[3]}` === '30,30,34,255 0');
const preview = await loadAvatar(path('source.jpg'));
check('preview uses the bounded loader and fits within 64 pixels', preview.get_width() === 64 && preview.get_height() === 32);
