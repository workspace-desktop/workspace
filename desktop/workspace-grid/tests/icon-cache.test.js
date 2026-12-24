// XDG_CACHE_HOME=$(mktemp -d) GTK_A11Y=none WAYLAND_DISPLAY=wayland-nonexistent \
//   dbus-run-session -- gjs -m desktop/workspace-grid/tests/icon-cache.test.js
//
// It writes into $XDG_CACHE_HOME/workspace/grid/icons, so it refuses to run
// unless XDG_CACHE_HOME is a folder under the temporary directory.
// The app grid's pre-scaled icon files: a cached icon loads at the size it
// was written for, and anything else (missing, another size, a symlink, too
// large, not a PNG) falls back to the icon theme. Needs no display; works in a
// temporary cache folder.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gdk from 'gi://Gdk?version=4.0';
import system from 'system';

const tmp = GLib.get_user_cache_dir();
if (!tmp.startsWith(`${GLib.get_tmp_dir()}/`)) {
    print('not run: set XDG_CACHE_HOME to a folder under the temporary directory');
    system.exit(1);
}
const IconCache = await import('../icon-cache.js');

let failures = 0;
const check = (name, ok) => {
    if (ok) print(`ok - ${name}`);
    else {
        failures++;
        print(`FAIL - ${name}`);
    }
};

const dir = IconCache.iconDir();
check('the icon folder is under XDG_CACHE_HOME', dir.startsWith(tmp));
GLib.mkdir_with_parents(dir, 0o700);

// A PNG of `px` square, as refresh() would write it.
const png = (px) => {
    const bytes = new Uint8Array(px * px * 4).fill(200);
    return Gdk.MemoryTexture.new(px, px, Gdk.MemoryFormat.R8G8B8A8, new GLib.Bytes(bytes), px * 4)
        .save_to_png_bytes().toArray();
};
const icon = Gio.ThemedIcon.new_from_names(['org.example.Thing']);
check('no file is a miss', IconCache.cachedTexture(icon, 96, 1) === null);

// The one file cachedTexture reads for this icon at `px`: a hash of the icon,
// the icon theme (none without a display) and the size.
const keyFor = (px) => {
    const theme = '';
    // GLib adds the -symbolic names to a themed icon itself.
    const entry = JSON.stringify({ names: icon.get_names() });
    return GLib.compute_checksum_for_string(GLib.ChecksumType.SHA256, `${entry}|${theme}|${px}`, -1).slice(0, 32);
};
const path96 = GLib.build_filenamev([dir, `${keyFor(96)}.png`]);
GLib.file_set_contents(path96, png(96));
const tex = IconCache.cachedTexture(icon, 96, 1);
check('a cached icon loads', tex !== null && tex.get_width() === 96);
check('the same icon at scale 2 is another file (a miss)', IconCache.cachedTexture(icon, 96, 2) === null);
check('another icon is a miss', IconCache.cachedTexture(Gio.ThemedIcon.new_from_names(['other']), 96, 1) === null);

GLib.file_set_contents(path96, png(64));
check('a file of the wrong size is a miss', IconCache.cachedTexture(icon, 96, 1) === null);
check('and it goes, so the icon is written again', !GLib.file_test(path96, GLib.FileTest.EXISTS));
GLib.file_set_contents(path96, 'not a png');
check('a file that is not a PNG is a miss', IconCache.cachedTexture(icon, 96, 1) === null);
GLib.file_set_contents(path96, png(96).slice(0, 200));
check('a PNG that breaks off is a miss and goes', IconCache.cachedTexture(icon, 96, 1) === null
    && !GLib.file_test(path96, GLib.FileTest.EXISTS));
GLib.file_set_contents(path96, new Uint8Array(600 * 1024));
check('a file over the size limit is a miss', IconCache.cachedTexture(icon, 96, 1) === null);
GLib.unlink(path96);
const real = GLib.build_filenamev([tmp, 'real.png']);
GLib.file_set_contents(real, png(96));
Gio.File.new_for_path(path96).make_symbolic_link(real, null);
check('a symlinked file is a miss', IconCache.cachedTexture(icon, 96, 1) === null);
check('an icon that is neither themed nor a file is never cached',
    IconCache.cachedTexture(Gio.BytesIcon.new(new GLib.Bytes(png(8))), 96, 1) === null);
check('the scale without a display is 1', IconCache.iconScale() === 1);

for (const p of [path96, real]) GLib.unlink(p);
GLib.rmdir(dir);
GLib.rmdir(GLib.path_get_dirname(dir));
GLib.rmdir(GLib.path_get_dirname(GLib.path_get_dirname(dir)));

if (failures) {
    print(`${failures} failed`);
    system.exit(1);
}
print('all icon cache checks passed');
