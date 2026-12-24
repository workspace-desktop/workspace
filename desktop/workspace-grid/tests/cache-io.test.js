// GTK_A11Y=none dbus-run-session -- gjs -m desktop/workspace-grid/tests/cache-io.test.js
//
// The app grid's cache files: written private, read back, stale after an app
// folder changes, and refused when corrupt, oversized or a symlink. Works in a
// temporary folder only; starts and launches nothing.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import system from 'system';

const DesktopAppInfo = (await import('gi://GioUnix').then((m) => m.default).catch(() => null))?.DesktopAppInfo ?? Gio.DesktopAppInfo;
import { MAX_CACHE_BYTES } from '../app-cache.js';
import { appOf, currentFingerprint, entryOf, readCache, writeCache } from '../cache-io.js';

let failures = 0;
const check = (name, ok) => {
    if (ok) print(`ok - ${name}`);
    else {
        failures++;
        print(`FAIL - ${name}`);
    }
};

const tmp = GLib.dir_make_tmp('grid-cache-XXXXXX');
GLib.setenv('XDG_DATA_HOME', tmp, true); // read by GLib at its first look for apps
const apps = GLib.build_filenamev([tmp, 'applications']);
const images = GLib.build_filenamev([tmp, 'Applications']);
GLib.mkdir_with_parents(apps, 0o755);
const dirs = [apps, images];
const path = GLib.build_filenamev([tmp, 'cache', 'grid', 'apps.json']);
const write = (p, text) => GLib.file_set_contents(p, text);

const entries = [
    entryOf({
        id: 'desktop:org.example.Thing.desktop', name: 'Thing', kind: 'native', mtime: 5,
        icon: Gio.ThemedIcon.new_from_names(['org.example.Thing', 'application-x-executable']), images: [],
    }),
    entryOf({
        id: `appimage:${images}/Tool.AppImage`, name: 'Tool', kind: 'appimage', mtime: 7,
        icon: Gio.FileIcon.new(Gio.File.new_for_path('/usr/share/pixmaps/tool.png')),
    }),
];
check('a GIcon becomes a cache icon', entries[0].icon?.names?.[0] === 'org.example.Thing'
    && entries[1].icon?.file === '/usr/share/pixmaps/tool.png');

const fp = currentFingerprint(dirs);
check('the cache is written', writeCache(entries, fp, path));
const info = Gio.File.new_for_path(path).query_info('unix::mode', Gio.FileQueryInfoFlags.NONE, null);
check('the cache file is private (0600)', (info.get_attribute_uint32('unix::mode') & 0o777) === 0o600);
const dinfo = Gio.File.new_for_path(GLib.path_get_dirname(path)).query_info('unix::mode', Gio.FileQueryInfoFlags.NONE, null);
check('the cache folder is private (0700)', (dinfo.get_attribute_uint32('unix::mode') & 0o777) === 0o700);

const read = readCache(fp, path, [images]);
check('it reads back', read?.length === 2 && read[0].desktopId === 'org.example.Thing.desktop');
check('search fields come back with the app', appOf(read[0]).search?.n?.[0] === 'thing'
    && appOf(read[1]).search?.n?.[0] === 'tool');
check('the same folders give the same fingerprint', currentFingerprint(dirs) === fp);

// An app folder changes: a new entry, then the AppImage folder appears.
GLib.usleep(20000);
write(GLib.build_filenamev([apps, 'new.desktop']), '[Desktop Entry]\nType=Application\nName=New\nExec=true\n');
const fp2 = currentFingerprint(dirs);
check('a new desktop entry changes the fingerprint', fp2 !== fp);
check('the old cache is stale then', readCache(fp2, path, [images]) === null);
GLib.mkdir_with_parents(images, 0o755);
check('a new AppImage folder changes the fingerprint', currentFingerprint(dirs) !== fp2);

// Corrupt files.
write(path, '{"version":1,"fingerprint":');
check('a truncated cache is a miss', readCache(fp, path, [images]) === null);
write(path, 'x'.repeat(MAX_CACHE_BYTES + 10));
check('an oversized cache is a miss without being parsed', readCache(fp, path, [images]) === null);
GLib.unlink(path);
check('a missing cache is a miss', readCache(fp, path, [images]) === null);
const elsewhere = GLib.build_filenamev([tmp, 'elsewhere.json']);
writeCache(entries, fp, elsewhere);
Gio.File.new_for_path(path).make_symbolic_link(elsewhere, null);
check('a symlinked cache is a miss', readCache(fp, path, [images]) === null);

// Cached apps launch from their desktop entry, read again at launch.
const gone = appOf({ id: 'desktop:org.example.Gone.desktop', desktopId: 'org.example.Gone.desktop', name: 'Gone', kind: 'native', mtime: 0, icon: null, images: [] });
let threw = false;
try {
    gone.launch();
} catch (e) {
    threw = /no longer installed/.test(e.message);
}
check('a cached app whose entry is gone fails to launch with a message', threw);
write(GLib.build_filenamev([apps, 'org.example.Hidden.desktop']), '[Desktop Entry]\nType=Application\nName=Hidden\nExec=true\nNoDisplay=true\n');
// GLib hears about the new file from a thread of its own.
const find = () => DesktopAppInfo.new('org.example.Hidden.desktop')?.get_name();
for (let i = 0; i < 500 && !find(); i++) GLib.usleep(10000);
check('GLib finds that entry', find() === 'Hidden');
let hidden = '';
try {
    appOf({ id: 'desktop:org.example.Hidden.desktop', desktopId: 'org.example.Hidden.desktop', name: 'Hidden', kind: 'native', mtime: 0, icon: null, images: [] }).launch();
} catch (e) {
    hidden = e.message;
}
check('a cached app that no scan lists does not launch', /no longer installed/.test(hidden));
const tool = appOf(read[1]);
check('a cached AppImage keeps its path and icon', tool.path === `${images}/Tool.AppImage` && tool.icon instanceof Gio.FileIcon);
check('a cached desktop app gets a themed icon', appOf(read[0]).icon instanceof Gio.ThemedIcon);

// Clean up the temporary folder.
for (const p of [path, elsewhere, GLib.build_filenamev([apps, 'new.desktop']), GLib.build_filenamev([apps, 'org.example.Hidden.desktop'])]) GLib.unlink(p);
for (const d of [GLib.path_get_dirname(path), GLib.path_get_dirname(GLib.path_get_dirname(path)), apps, images, tmp]) GLib.rmdir(d);

if (failures) {
    print(`${failures} failed`);
    system.exit(1);
}
print('all cache file checks passed');
