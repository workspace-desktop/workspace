// node desktop/workspace-grid/tests/app-cache.test.js
//   (or: dbus-run-session -- gjs -m desktop/workspace-grid/tests/app-cache.test.js)
//
// The app grid's app list cache format: write, read back, invalidate, and
// refuse files that were not written by the grid.
import {
    CACHE_VERSION, MAX_APPS, MAX_CACHE_BYTES, fingerprintOf, iconEntry, parseCache, sameEntries,
    serializeCache,
} from '../app-cache.js';
import { rankApps, searchFields } from '../../workspace-launcher/app-search.js';

let failures = 0;
const say = typeof print === 'function' ? print : console.log;
const check = (name, ok) => {
    if (ok) say(`ok - ${name}`);
    else {
        failures++;
        say(`FAIL - ${name}`);
    }
};

const FP = fingerprintOf([['/usr/share/applications', '1700000000.5'], ['/home/u/Applications', null]], 'en_US');
const AI_DIRS = ['/home/u/Applications', '/home/u/AppImages', '/home/u/.local/bin'];
const APPS = [
    {
        id: 'desktop:org.gnome.Nautilus.desktop', name: 'Files', kind: 'native', mtime: 1700000000,
        icon: { names: ['org.gnome.Nautilus', 'org.gnome.Nautilus-symbolic'] }, images: [],
        search: searchFields({
            name: 'Files', id: 'org.gnome.Nautilus.desktop', keywords: ['folder', 'manager'],
            exec: 'nautilus --new-window %U', categories: ['GNOME', 'FileManager'], comment: 'Access and organize files',
        }),
    },
    {
        id: 'desktop:com.valvesoftware.Steam.desktop', name: 'Steam', kind: 'flatpak', mtime: 1690000000,
        icon: { file: '/var/lib/flatpak/exports/share/icons/hicolor/128x128/apps/steam.png' }, images: [],
        search: searchFields({ name: 'Steam', id: 'com.valvesoftware.Steam.desktop', categories: ['Game'] }),
    },
    {
        id: 'appimage:/home/u/Applications/Krita-5.2.AppImage', name: 'Krita', kind: 'appimage', mtime: 1680000000,
        icon: { names: ['application-vnd.appimage', 'application-x-executable'] },
        search: searchFields({ name: ['Krita', 'Krita-5.2'] }),
    },
    {
        id: 'desktop:no-icon.desktop', name: 'No icon', kind: 'app', mtime: 0, icon: null, images: [],
        search: searchFields({ name: 'No icon', id: 'no-icon.desktop' }),
    },
];

// Round trip.
const text = serializeCache(APPS, FP);
const back = parseCache(text, FP, { appImageDirs: AI_DIRS });
check('a written list reads back', Array.isArray(back) && back.length === APPS.length);
check('it reads back the same list', back && sameEntries(back, APPS));
check('desktop entries keep their desktop id', back?.[0].desktopId === 'org.gnome.Nautilus.desktop');
check('AppImages keep their path', back?.[2].path === '/home/u/Applications/Krita-5.2.AppImage');
check('no command line is stored', !text.includes('Exec') && !text.includes('launch'));
check('the file is small (under 2 KB for 4 apps)', text.length < 2048);
check('search fields read back and still match',
    rankApps(back || [], 'file manager').map((a) => a.name).join() === 'Files'
    && rankApps(back || [], 'games').map((a) => a.name).join() === 'Steam');

// Invalidation.
const otherFp = fingerprintOf([['/usr/share/applications', '1700000099.0'], ['/home/u/Applications', null]], 'en_US');
check('a changed folder changes the fingerprint', otherFp !== FP);
check('another fingerprint is a miss', parseCache(text, otherFp, { appImageDirs: AI_DIRS }) === null);
check('another language is a miss',
    parseCache(text, fingerprintOf([['/usr/share/applications', '1700000000.5'], ['/home/u/Applications', null]], 'de_DE'),
        { appImageDirs: AI_DIRS }) === null);
check('a folder appearing changes the fingerprint',
    fingerprintOf([['/usr/share/applications', '1700000000.5'], ['/home/u/Applications', '1.0']], 'en_US') !== FP);
const orangeFp = fingerprintOf([['/usr/share/applications', '1700000000.5'], ['/home/u/Applications', null]], 'en_US', 'orange');
const purpleFp = fingerprintOf([['/usr/share/applications', '1700000000.5'], ['/home/u/Applications', null]], 'en_US', 'purple');
check('another accent changes the fingerprint and misses the cache',
    orangeFp !== purpleFp && orangeFp !== FP && parseCache(text, orangeFp, { appImageDirs: AI_DIRS }) === null);
const other = JSON.parse(text);
other.version = CACHE_VERSION + 1;
check('another version is a miss', parseCache(JSON.stringify(other), FP) === null);

// Corrupt or foreign files.
check('an empty file is a miss', parseCache('', FP) === null);
check('a truncated file is a miss', parseCache(text.slice(0, text.length / 2), FP) === null);
check('not JSON is a miss', parseCache('\u0000\u0001garbage', FP) === null);
check('a JSON array is a miss', parseCache('[]', FP) === null);
check('null is a miss', parseCache('null', FP) === null);
check('a non-string is a miss', parseCache(42, FP) === null);
check('a file over the size limit is a miss', parseCache(' '.repeat(MAX_CACHE_BYTES + 1), FP) === null);
const withApps = (apps) => JSON.stringify({ version: CACHE_VERSION, fingerprint: FP, apps });
check('apps that is not an array is a miss', parseCache(withApps({}), FP) === null);
check('too many apps is a miss', parseCache(withApps(new Array(MAX_APPS + 1).fill(APPS[0])), FP) === null);
check('a duplicate id is a miss', parseCache(withApps([APPS[0], APPS[0]]), FP) === null);
const one = (patch) => parseCache(withApps([{ ...APPS[0], ...patch }]), FP, { appImageDirs: AI_DIRS });
check('an unknown id scheme is a miss', one({ id: 'exec:/bin/sh' }) === null);
check('a desktop id with a folder is a miss', one({ id: 'desktop:../../evil.desktop' }) === null);
check('a desktop id that is not .desktop is a miss', one({ id: 'desktop:/bin/sh' }) === null);
check('an unknown kind is a miss', one({ kind: 'script' }) === null);
check('a missing name is a miss', one({ name: '' }) === null);
check('a name with a NUL is a miss', one({ name: 'a\u0000b' }) === null);
check('a non-string name is a miss', one({ name: { toString: 1 } }) === null);
const ai = (patch) => parseCache(withApps([{ ...APPS[2], ...patch }]), FP, { appImageDirs: AI_DIRS });
check('an AppImage outside the AppImage folders is a miss', ai({ id: 'appimage:/tmp/x.AppImage' }) === null);
check('an AppImage in a sub folder is a miss', ai({ id: 'appimage:/home/u/Applications/sub/x.AppImage' }) === null);
check('an AppImage path with .. is a miss', ai({ id: 'appimage:/home/u/Applications/../x.AppImage' }) === null);
check('another program in an AppImage folder is a miss', ai({ id: 'appimage:/home/u/Applications/tool' }) === null
    && ai({ id: 'appimage:/home/u/Applications/.appimage' }) === null);
check('a relative AppImage path is a miss', ai({ id: 'appimage:x.AppImage' }) === null);
check('an AppImage entry of another kind is a miss', ai({ kind: 'native' }) === null);
check('missing search fields are a miss', one({ search: undefined }) === null);
check('bad search fields are a miss', one({ search: { ...APPS[0].search, k: 'folder' } }) === null
    && one({ search: { ...APPS[0].search, d: [7] } }) === null);
check('a version 1 file is a miss', parseCache(JSON.stringify({ ...JSON.parse(text), version: 1 }), FP) === null);
check('a bad icon becomes no icon, not a miss', one({ icon: { names: ['../x'] } })?.[0].icon === null
    && one({ icon: { file: 'relative.png' } })?.[0].icon === null
    && one({ icon: 'string' })?.[0].icon === null);
check('a bad mtime becomes 0', one({ mtime: -5 })?.[0].mtime === 0 && one({ mtime: 'x' })?.[0].mtime === 0);
check('a relative image path is dropped', one({ images: ['rel', '/abs/x.AppImage'] })?.[0].images.join() === '/abs/x.AppImage');

// Writing refuses lists it could not read back whole.
check('a list with an uncacheable app is not written',
    serializeCache([...APPS, { id: 'desktop:a/b.desktop', name: 'x', kind: 'app', icon: null }], FP) === null);
// Fewer characters than the limit, but more bytes: the grid would never read it back.
const wide = Array.from({ length: 3500 }, (_, i) => ({ ...APPS[0], id: `desktop:w${i}.desktop`, name: 'あ'.repeat(500) }));
const wideText = JSON.stringify(wide);
check('the size limit counts bytes', wideText.length < MAX_CACHE_BYTES
    && new TextEncoder().encode(wideText).length > MAX_CACHE_BYTES && serializeCache(wide, FP) === null);
check('the same apps with short names are written', serializeCache(wide.map((a) => ({ ...a, name: 'あ' })), FP) !== null);
check('too many apps are not written', serializeCache(new Array(MAX_APPS + 1).fill(APPS[0]), FP) === null);

// Icons.
check('themed icon names are kept', iconEntry({ names: ['firefox'] })?.names[0] === 'firefox');
check('an absolute icon file is kept', iconEntry({ file: '/usr/share/pixmaps/x.png' })?.file === '/usr/share/pixmaps/x.png');
check('an icon name with a slash is dropped', iconEntry({ names: ['a/b'] }) === null);

// Comparing lists.
check('a renamed app is a change', !sameEntries(APPS, [{ ...APPS[0], name: 'Files 2' }, ...APPS.slice(1)]));
check('new search fields are a change',
    !sameEntries(APPS, [{ ...APPS[0], search: searchFields({ name: 'Files', keywords: ['new'] }) }, ...APPS.slice(1)]));
check('a new icon is a change', !sameEntries(APPS, [{ ...APPS[0], icon: { names: ['x'] } }, ...APPS.slice(1)]));
check('an added app is a change', !sameEntries(APPS, [...APPS, APPS[0]]));
check('the same list is no change', sameEntries(APPS, APPS.map((a) => ({ ...a }))));

if (failures) {
    say(`${failures} failed`);
    if (typeof process !== 'undefined') process.exit(1);
    else imports.system.exit(1);
} else {
    say('all app cache checks passed');
}
