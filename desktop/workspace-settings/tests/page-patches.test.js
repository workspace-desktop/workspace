// Headless checks for the config values Settings pages write ("Add Bar",
// "Choose Folder"), for the Appearance page's wallpaper and accent helpers,
// the DNS page's status line and the Multitasking page's helpers.
//
//   dbus-run-session -- gjs -m desktop/workspace-settings/tests/page-patches.test.js
import System from 'system';
import { barStatuses, newBar } from '../pages/bars.js';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import GdkPixbuf from 'gi://GdkPixbuf';
import {
    accentForeground, configuredWallpaperPaths, croppedTextureAsync, currentWallpapers, extraTilesToEvict, shownWallpapers,
    folderWithPath, introCfg, listWallpapersAsync, scanWallpaperDirsAsync, withIntro, withoutScreen,
} from '../pages/appearance.js';
import { withPick } from '../lib/mode-pick.js';
import { showsPlain, unpickedPictures } from '../../workspace-theme/wallpapers.js';
import {
    layoutSpacing, riverLookInPlace, restoringPick, edgeSnapOn, snapGapOn, maximizeGapOn,
    hotCornerSection, hotCornerActions, withHotCornerAction, hotCornerNeighbours, hotCornerMeetsText,
} from '../pages/multitasking.js';
import { resolverRouting, resolverStatusText } from '../pages/dns.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

/** `promise`, or the string 'timeout' after `ms` milliseconds. */
function withDeadline(promise, ms) {
    return Promise.race([
        promise,
        new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            resolve('timeout');
            return GLib.SOURCE_REMOVE;
        })),
    ]);
}

// --- Add Bar ---
{
    const bar = newBar([{ id: 'top-bar' }, { id: 'dock' }]);
    check('a new bar is opt-in (autoMount false), like every preset bar', bar.autoMount === false);
    check('a new bar starts empty', Array.isArray(bar.items) && bar.items.length === 0);
    check('a new bar is enabled', bar.enabled === true);
    check('the id follows the count', bar.id === 'bar-3');
    const taken = newBar([{ id: 'bar-2' }, { id: 'bar-3' }]);
    check('a taken id is skipped', taken.id === 'bar-4' && taken.name === 'Bar 4');
    check('junk entries in bars[] do not throw', newBar([null, 7, { id: 'bar-3' }]).id === 'bar-4');
}

// --- Intro (shell.intro) ---
{
    const d = introCfg(undefined);
    check('the intro defaults to sweep after the screen wakes, like the Core', d.style === 'sweep' && d.timing === 'after-wake');
    const c = introCfg({ style: 'letters', timing: 'none' });
    check('a valid intro reads back', c.style === 'letters' && c.timing === 'none');
    const bad = introCfg({ style: 'fireworks', timing: 'immediate' });
    check('a wrong style falls back on its own', bad.style === 'sweep' && bad.timing === 'immediate');
    check('junk reads as the defaults', introCfg([1]).style === 'sweep' && introCfg('x').timing === 'after-wake');
    const cur = { style: 'switcher', timing: 'immediate', future: 1 };
    const next = withIntro(cur, { style: 'wordmark' });
    check('a style write keeps the timing and unknown keys', next.timing === 'immediate' && next.future === 1 && next.style === 'wordmark');
    check('the current intro is not mutated', cur.style === 'switcher');
    check('a write over junk starts fresh', JSON.stringify(withIntro(null, { timing: 'none' })) === '{"timing":"none"}');
}

// --- Screen edge gap for snapped and maximised windows ---
{
    check('edges snap unless set off', edgeSnapOn(undefined) && edgeSnapOn({}) && edgeSnapOn({ edgeSnap: 0 }) && !edgeSnapOn({ edgeSnap: false }));
    check('the snap gap is on with no layout section', snapGapOn(undefined) === true);
    check('the snap gap is on with no key', snapGapOn({}) === true);
    check('the snap gap is on when set on', snapGapOn({ snapGap: true }) === true);
    check('the snap gap is off when set off', snapGapOn({ snapGap: false }) === false);
    check('a snap gap value that is not a boolean reads as on, like the compositor', snapGapOn({ snapGap: 'no' }) === true);
    check('the maximise gap is off with no layout section', maximizeGapOn(undefined) === false);
    check('the maximise gap is off with no key', maximizeGapOn({}) === false);
    check('the maximise gap is on when set on', maximizeGapOn({ maximizeGap: true }) === true);
    check('a maximise gap value that is not a boolean reads as off, like the compositor', maximizeGapOn({ maximizeGap: 1 }) === false);
}

// --- Choose Folder ---
{
    const slideshow = { light: '/a', dark: '/b', rotation: 'random', interval: 300, fade: false };
    const before = JSON.stringify(slideshow);
    const out = folderWithPath(slideshow, '/pics');
    check('both themes point at the picked folder', out.light === '/pics' && out.dark === '/pics');
    check('rotation survives', out.rotation === 'random');
    check('interval survives', out.interval === 300);
    check('fade survives', out.fade === false);
    check('the current value is not mutated', JSON.stringify(slideshow) === before);
    const fromString = folderWithPath('/old/folder', '/pics');
    check('a legacy string folder becomes an object', fromString.light === '/pics' && fromString.dark === '/pics'
        && Object.keys(fromString).length === 2);
    check('a missing folder becomes an object', JSON.stringify(folderWithPath(undefined, '/p')) === '{"light":"/p","dark":"/p"}');
    check('an array is not spread into the object', JSON.stringify(folderWithPath(['x'], '/p')) === '{"light":"/p","dark":"/p"}');
}

// --- Bars the loader drops ---
{
    const st = barStatuses([{ id: 'top' }, { id: 'dock' }, { id: 'top' }, { name: 'x' }, null, [1], { id: '' }]);
    check('later duplicate ids are marked, the first stays active',
        JSON.stringify(st) === JSON.stringify(['active', 'active', 'duplicate', 'noid', 'invalid', 'invalid', 'noid']));
    check('a junk bars value gives no statuses', barStatuses('x').length === 0);
}

// --- River look trial revert ---
{
    const before = { accent: '#ed5b00', transparency: 0.4 };
    const set = { accent: '#ed5b00', transparency: 0, transparencyFromProfile: { name: 'River look', previous: 0.4 } };
    check('the trial value is recognized', riverLookInPlace(set, before));
    check('a transparency changed meanwhile is not reverted', !riverLookInPlace({ ...set, transparency: 0.3 }, before));
    check('a Settings edit (no marker) is not reverted',
        !riverLookInPlace({ accent: '#ed5b00', transparency: 0 }, before));
    check('a profile applied meanwhile is not reverted',
        !riverLookInPlace({ ...set, transparencyFromProfile: { name: 'River', previous: 0.4 } }, before));
    check('no user value before: null matches',
        riverLookInPlace({ transparency: 0, transparencyFromProfile: { name: 'River look', previous: null } }, {}));
    check('junk shell is not ours', !riverLookInPlace('junk', before) && !riverLookInPlace([0], before));
}

// --- DNS status line ---
{
    const installed = { hasBinaries: true, hasPrivilegedCtl: true };
    check('the routing claim needs NetworkManager to report the resolver',
        resolverStatusText({ ...installed, active: true, routed: 'all' }).includes('Queries go through 127.0.0.60'));
    check('a partial takeover does not say every query goes through the resolver',
        resolverStatusText({ ...installed, active: true, routed: 'some' })
            === 'Workspace resolver is on, but some connections use other DNS servers.');
    check('a running service nobody points at does not claim routing',
        !resolverStatusText({ ...installed, active: true, routed: 'none' }).includes('Queries go through'));
    check('no servers reported makes no routing claim',
        resolverStatusText({ ...installed, active: true, routed: null }) === 'Workspace resolver is on.');
    check('only the resolver in use is all', resolverRouting(['127.0.0.60', '127.0.0.60']) === 'all');
    check('the resolver next to another server is some', resolverRouting(['127.0.0.60', '192.168.1.1']) === 'some');
    check('the mixed list produces the partial status line',
        resolverStatusText({ ...installed, active: true, routed: resolverRouting(['192.168.1.1', '127.0.0.60']) })
            === 'Workspace resolver is on, but some connections use other DNS servers.');
    check('other servers only is none', resolverRouting(['1.1.1.1', '192.168.1.1']) === 'none');
    check('no servers reported is null', resolverRouting([]) === null);
    check('a failed status read does not say off',
        !resolverStatusText({ ...installed, known: false, active: false }).includes('off'));
    check('off says off', resolverStatusText({ ...installed, active: false }).startsWith('Workspace resolver is off'));
    check('not installed wins over status',
        resolverStatusText({ hasBinaries: false, hasPrivilegedCtl: false, known: false, active: true })
            .includes('not installed'));
}

// --- Window gaps and screen edge margin (pages/multitasking.js layoutSpacing) ---
{
    const sp = (l) => JSON.stringify(layoutSpacing(l));
    const want = (gap, edgeMargin) => JSON.stringify({ gap, edgeMargin });
    check('no layout section: both 8 px', sp(undefined) === want(8, 8) && sp({}) === want(8, 8));
    check('an old config keeps its gap, and the edge follows it', sp({ gap: 4 }) === want(4, 4));
    check('a set edge margin is shown as it is', sp({ gap: 8, edgeMargin: 24 }) === want(8, 24));
    check('zero is a real edge margin', sp({ gap: 12, edgeMargin: 0 }) === want(12, 0));
    check('a non-integer edge margin falls back to the gap',
        sp({ gap: 12, edgeMargin: 2.5 }) === want(12, 12) && sp({ gap: 12, edgeMargin: '24' }) === want(12, 12));
    check('a non-integer gap falls back to the default', sp({ gap: 'wide' }) === want(8, 8));
}

// --- Switcher dropdown rollback ---
{
    // A stand-in dropdown: set_selected delivers its notify now or later, as
    // GTK may do either.
    const run = (deferred) => {
        let stored = 1;
        let fail = false;
        const writes = [];
        const later = [];
        const saved = (ok, restore) => { if (!ok) restore(); return ok; };
        const write = (i) => { writes.push(i); if (fail) return false; stored = i; return true; };
        const pick = restoringPick(write, () => stored, saved);
        const dd = {
            sel: stored,
            get_selected() { return this.sel; },
            set_selected(i) {
                if (i === this.sel) return;
                this.sel = i;
                if (deferred) later.push(i);
                else pick(i, this);
            },
            user(i) { this.sel = i; pick(i, this); },
        };
        dd.user(2);
        const ok = writes.length === 1 && stored === 2;
        fail = true;
        dd.user(0);
        for (const i of later.splice(0)) pick(i, dd);
        return { ok, writes, sel: dd.sel, stored, dd, later, pick };
    };
    for (const deferred of [false, true]) {
        const when = deferred ? 'a late notify' : 'a notify during the restore';
        const r = run(deferred);
        check(`a user pick writes once (${when})`, r.ok);
        check(`a failed save restores the stored choice and does not write it again (${when})`,
            r.sel === 2 && r.stored === 2 && JSON.stringify(r.writes) === '[2,0]');
        r.dd.user(1);
        check(`the next user pick still writes (${when})`, r.writes.length === 3 && r.writes[2] === 1);
    }
}

// --- Wallpaper scan ---
{
    const dir = GLib.dir_make_tmp('ws-wallscan-XXXXXX');
    try {
        // A filename that is not valid UTF-8 (old zip archives, Latin-1 shares) must
        // be skipped, not stall the scan and empty the whole grid.
        GLib.file_set_contents(`${dir}/a.png`, 'x');
        GLib.file_set_contents(`${dir}/b.jpg`, 'x');
        const [ok, , , status] = GLib.spawn_sync(null,
            ['/bin/sh', '-c', ': > "$1/$(printf \'caf\\351.png\')"', 'sh', dir], null, 0, null);
        check('a non-UTF-8 filename was created for the test', ok && status === 0);
        const found = await withDeadline(listWallpapersAsync([dir]), 5000);
        check('the scan finishes with a non-UTF-8 filename in the folder', Array.isArray(found));
        check('the readable images are still listed',
            Array.isArray(found) && found.length === 2 && found.every((f) => f.endsWith('.png') || f.endsWith('.jpg')));
        // A FIFO named like an image must be rejected, not open() a worker thread
        // into a read that never returns.
        const [fok, , , fstatus] = GLib.spawn_sync(null, ['/usr/bin/mkfifo', `${dir}/pipe.png`], null, 0, null);
        check('a FIFO was created for the test', fok && fstatus === 0);
        const decoded = await withDeadline(
            croppedTextureAsync(`${dir}/pipe.png`, 64, 36).then(() => 'decoded', () => 'rejected'), 3000);
        check('a FIFO wallpaper is rejected before it is opened', decoded === 'rejected');
        const png = `${dir}/real.png`;
        GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, 32, 18).savev(png, 'png', [], []);
        const real = await withDeadline(croppedTextureAsync(png, 16, 9).then((t) => t, (e) => e), 5000);
        check('a regular image still decodes', real && typeof real.get_width === 'function' && real.get_width() === 16);

        const odd = await croppedTextureAsync(png, 13, 7);
        check('an odd width has no row padding in the returned texture',
            odd.get_width() === 13 && odd.get_height() === 7);
        const cancel = new Gio.Cancellable();
        const pending = croppedTextureAsync(png, 64, 36, cancel);
        cancel.cancel();
        check('leaving during a decode reports cancellation instead of an unreadable file',
            await withDeadline(pending.then(() => false, (err) => err.cancelled), 3000) === true);

        // The chooser decodes a pick before saving it. A file that is not an image,
        // whatever its name, must be rejected so it never becomes the wallpaper.
        GLib.file_set_contents(`${dir}/notes.txt`, 'just some text\n');
        GLib.file_set_contents(`${dir}/fake.png`, 'not a png either\n');
        const txt = await withDeadline(
            croppedTextureAsync(`${dir}/notes.txt`, 16, 9).then(() => 'decoded', () => 'rejected'), 5000);
        check('a text file picked as a wallpaper is rejected', txt === 'rejected');
        const fake = await withDeadline(
            croppedTextureAsync(`${dir}/fake.png`, 16, 9).then(() => 'decoded', () => 'rejected'), 5000);
        check('a text file named .png is rejected', fake === 'rejected');
        const dirPick = await withDeadline(
            croppedTextureAsync(dir, 16, 9).then(() => 'decoded', () => 'rejected'), 5000);
        check('a directory picked as a wallpaper is rejected', dirPick === 'rejected');

    } finally {
        GLib.spawn_sync(null, ['/bin/rm', '-rf', '--', dir], null, 0, null);
    }
}

// --- System backgrounds cannot crowd out the user's pictures ---
{
    const sys = GLib.dir_make_tmp('ws-wallsys-XXXXXX');
    const user = GLib.dir_make_tmp('ws-walluser-XXXXXX');
    try {
        for (let i = 0; i < 6; i++) GLib.file_set_contents(`${sys}/s${i}.png`, 'x');
        GLib.file_set_contents(`${user}/mine-a.jpg`, 'x');
        GLib.file_set_contents(`${user}/mine-b.jpg`, 'x');
        const got = await withDeadline(scanWallpaperDirsAsync([user], [sys], null, 4), 5000);
        check('the scan with a full system folder finishes', Array.isArray(got));
        check('the limit holds', Array.isArray(got) && got.length === 4);
        check('the user pictures are listed when the system folder fills the limit',
            Array.isArray(got) && got.includes(`${user}/mine-a.jpg`) && got.includes(`${user}/mine-b.jpg`));
        check('system images come first in the grid',
            Array.isArray(got) && got[0].startsWith(sys) && got[got.length - 1].startsWith(user));
        const many = await withDeadline(scanWallpaperDirsAsync([user], [sys], null, 2), 5000);
        check('user pictures alone may fill the limit',
            Array.isArray(many) && many.length === 2 && many.every((p) => p.startsWith(user)));
        for (const [file, w, h] of [[`${sys}/s0.png`, 256, 256], [`${sys}/s1.png`, 1280, 720], [`${user}/mine-a.jpg`, 64, 64]]) {
            GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, w, h).savev(file, 'png', [], []);
        }
        const large = await withDeadline(scanWallpaperDirsAsync([user], [sys]), 5000);
        check('a small pattern of the system is no wallpaper', Array.isArray(large) && !large.includes(`${sys}/s0.png`)
            && large.includes(`${sys}/s1.png`));
        const [first] = await withDeadline(scanWallpaperDirsAsync([], [sys], null, 1), 5000);
        check('and takes no place from one', first === `${sys}/s1.png`);
        check('a small picture of the user stays', Array.isArray(large) && large.includes(`${user}/mine-a.jpg`));
    } finally {
        GLib.spawn_sync(null, ['/bin/rm', '-rf', '--', sys, user], null, 0, null);
    }
}

// --- The sun and the moon on the wallpapers ---
{
    const is = (got, light, dark) => got.light === light && got.dark === dark;
    const output = { outputs: { 'DP-1': { light: '/l.png' } } };
    check('a screen with only a light image shows it in dark mode too',
        is(currentWallpapers(output, { screen: 'DP-1' }), '/l.png', '/l.png'));
    check('a default with only a dark image shows it in light mode too',
        is(currentWallpapers({ default: { dark: '/d.png' } }), '/d.png', '/d.png'));
    check('one path is for both modes', is(currentWallpapers({ default: '/a.png' }), '/a.png', '/a.png'));
    check('each mode has its own image',
        is(currentWallpapers({ default: { light: '/l.png', dark: '/d.png' } }), '/l.png', '/d.png'));
    check('an empty entry has no image', is(currentWallpapers({ default: {} }), null, null));
    check('a folder has no single image', is(currentWallpapers({ source: 'folder', default: '/a.png' }), null, null));
    check('a workspace image wins over a folder',
        is(currentWallpapers({ source: 'folder', workspaces: { 1: { default: '/w.png' } } }, { workspace: 1 }), '/w.png', '/w.png'));
    // What the grid marks, and what a pick for one mode keeps for the other.
    const nested = {
        default: '/a.png', outputs: { 'DP-1': '/s.png' },
        workspaces: { 1: { default: '/w.png', outputs: { 'DP-1': '/ws.png' } } },
    };
    const shown = (screen, workspace) => shownWallpapers(nested, { screen, workspace }).light;
    check('a scope without a picture takes the next one', [
        shown('DP-1', 1), shown('DP-2', 1), shown(null, 1), shown('DP-1', 2), shown('DP-2', 2), shown(null, null),
    ].join() === '/ws.png,/w.png,/w.png,/s.png,/a.png,/a.png');
    const pack = { light: '/p-l.jpg', dark: '/p-d.jpg' };
    const bare = { workspaces: { 1: { default: '/w.png' } } };
    check('the package comes last', is(shownWallpapers(bare, { workspace: 1 }, pack), '/w.png', '/w.png')
        && is(shownWallpapers(bare, { screen: 'DP-1', workspace: 1 }, pack), '/w.png', '/w.png')
        && is(shownWallpapers(bare, { workspace: 2 }, pack), '/p-l.jpg', '/p-d.jpg'));
    check('a folder has no picture to mark', is(shownWallpapers({ source: 'folder' }, { workspace: 2 }), null, null));
    check('the moon on a workspace keeps the light picture of the package',
        is(withPick(shownWallpapers(bare, { workspace: 2 }, pack), '/n.png', 'dark'), '/p-l.jpg', '/n.png'));
    // One screen gets a picture and loses it again. The others showed the package's meanwhile.
    const without = (wp) => withoutScreen({ source: 'image', mode: 'cover', ...wp }, 'DP-1');
    const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
    const left = without({ default: pack, from_package: pack, outputs: { 'DP-1': '/n.png' } });
    const packs = [{ ...pack, pictures: [] }];
    check('nobody has picked a picture any more', same(left, { mode: 'cover' }));
    check('a theme that paints the desktop shows again', unpickedPictures(left, packs, true, []) === null
        && is(unpickedPictures(left, packs, false, []), '/p-l.jpg', '/p-d.jpg'));
    check('a picture somebody picked stays, also one of the package', [pack, '/a.png'].every((all) =>
        same(without({ default: all, outputs: { 'DP-1': '/n.png' } }), { source: 'image', mode: 'cover', default: all })));
    check('a picture somebody picked elsewhere since then stays',
        without({ default: '/a.png', from_package: pack, outputs: { 'DP-1': '/n.png' } }).default === '/a.png');
    check('a folder somebody chose since then stays',
        without({ source: 'folder', default: pack, from_package: pack, outputs: { 'DP-1': '/n.png' } }).source === 'folder');
    check('another screen keeps its picture',
        same(without({ default: pack, from_package: pack, outputs: { 'DP-1': '/n.png', 'DP-2': '/m.png' } }),
            { source: 'image', mode: 'cover', default: pack, from_package: pack, outputs: { 'DP-2': '/m.png' } }));
    const plain = (wp, own = [], theme = false) => showsPlain(wp, own, theme, []);
    check('the ring is on "No picture" when the desktop shows none', [{ source: 'image' }, {}, undefined,
        { folder: { rotation: 'random' } }, { outputs: { 'DP-1': '/n.png' }, folder: { light: '/f' } }].every((wp) => plain(wp))
        && plain({}, packs, true));
    check('and not when it shows one', [{ source: 'image', default: '/a.png' }, { source: 'folder' }, { default: '/a.png' },
        { folder: { light: '/f' } }].every((wp) => !plain(wp)) && !plain({}, packs));
    check('a picture is for both modes', is(withPick({ light: '/l.png', dark: '/d.png' }, '/n.png'), '/n.png', '/n.png'));
    check('the moon leaves the light image alone', is(withPick('/a.png', '/n.png', 'dark'), '/a.png', '/n.png'));
    check('the sun leaves the dark image alone', is(withPick({ dark: '/d.png' }, '/n.png', 'light'), '/n.png', '/d.png'));
    check('the first pick of all is for both modes', is(withPick(undefined, '/n.png', 'dark'), '/n.png', '/n.png'));
}

// --- Out-of-scan wallpaper tiles stay bounded ---
{
    const cfg = {
        default: { light: '/a.png', dark: '/b.png' },
        outputs: { 'DP-1': '/c.png', 'DP-2': null },
        workspaces: { 0: { default: '/d.png', outputs: { 'HDMI-1': { dark: '/e.png' } } }, 1: 'junk' },
    };
    const used = configuredWallpaperPaths(cfg);
    check('every configured path is found',
        ['/a.png', '/b.png', '/c.png', '/d.png', '/e.png'].every((p) => used.has(p)) && used.size === 5);
    check('a junk config names no paths', configuredWallpaperPaths('x').size === 0
        && configuredWallpaperPaths(null).size === 0);

    const order = Array.from({ length: 12 }, (_, i) => `/x${i}.png`); // x0 is the oldest
    const evicted = extraTilesToEvict(order, new Set(['/x0.png']), 8);
    check('the oldest unused tiles are evicted beyond the limit',
        JSON.stringify(evicted.sort()) === JSON.stringify(['/x1.png', '/x2.png', '/x3.png']));
    check('a tile the config uses is never evicted, however old', !evicted.includes('/x0.png'));
    check('nothing is evicted under the limit', extraTilesToEvict(order.slice(0, 8), new Set(), 8).length === 0);
}

// --- Accent text colour ---
{
    check('white accent gets black text', accentForeground('#ffffff') === '#000000');
    check('pale yellow accent gets black text', accentForeground('#ffd700') === '#000000');
    check('the stock blue keeps white text', accentForeground('#3584e4') === '#ffffff');
    check('the stock orange keeps white text', accentForeground('#ed5b00') === '#ffffff');
    check('a junk accent falls back to white text', accentForeground('nope') === '#ffffff');
}

// --- Hot corners per screen ---
{
    const desk = [
        { name: 'DP-1', x: 0, y: 800, width: 1080, height: 1920 },
        { name: 'DP-2', x: 1080, y: 0, width: 1920, height: 1080 },
        { name: 'DP-3', x: 1080, y: 1080, width: 2560, height: 1440 },
    ];
    const n = hotCornerNeighbours(desk);
    check('DP-3 top-left meets DP-1 and DP-2', JSON.stringify(n['DP-3']['top-left']) === '["DP-1","DP-2"]');
    check('DP-3 bottom-left meets DP-1', JSON.stringify(n['DP-3']['bottom-left']) === '["DP-1"]');
    check('DP-3 right corners are outer edges', !n['DP-3']['top-right'].length && !n['DP-3']['bottom-right'].length);
    check('DP-1 top-right meets DP-2', JSON.stringify(n['DP-1']['top-right']) === '["DP-2"]');
    check('DP-1 bottom-right is an outer corner', !n['DP-1']['bottom-right'].length);

    const empty = hotCornerSection({});
    check('defaults are top-left Overview with no screens',
        empty.corner === 'top-left' && empty.action === 'overview' && !Object.keys(empty.screens).length);
    const main = hotCornerActions(empty, 'DP-3', true);
    check('an unlisted main screen uses the top-level corner',
        main['top-left'] === 'overview' && main['bottom-right'] === 'off');
    check('an unlisted other screen has no corners',
        Object.values(hotCornerActions(empty, 'DP-1', false)).every((a) => a === 'off'));

    const text = hotCornerMeetsText(main, n['DP-3']);
    check('the note names both neighbours', text === 'Top-left meets DP-1 and DP-2. The pointer stops there.');
    check('an off corner gets no note', hotCornerMeetsText(hotCornerActions(empty, 'DP-1', false), n['DP-1']) === '');

    // The first edit of the main screen keeps its top-level corner.
    const raw = { corner: 'top-left', action: 'app-grid', screen: 'DP-1', future: 1 };
    const out = withHotCornerAction(raw, 'DP-3', true, 'bottom-right', 'show-desktop');
    check('the first edit writes a screens entry seeded from the top level',
        JSON.stringify(out.screens) === '{"DP-3":{"top-left":"app-grid","bottom-right":"show-desktop"}}');
    check('the unreleased screen key goes, others stay', !('screen' in out) && out.future === 1 && out.action === 'app-grid');
    check('the input is not mutated', raw.screen === 'DP-1' && !('screens' in raw));
    const off = withHotCornerAction(out, 'DP-3', true, 'top-left', 'off');
    check('turning a corner off drops it', JSON.stringify(off.screens['DP-3']) === '{"bottom-right":"show-desktop"}');
    const other = withHotCornerAction(off, 'DP-1', false, 'top-left', 'overview');
    check('another screen starts from nothing', JSON.stringify(other.screens['DP-1']) === '{"top-left":"overview"}');
    const listed = hotCornerSection({ hotCorner: other });
    check('a listed main screen uses only its map',
        hotCornerActions(listed, 'DP-3', true)['top-left'] === 'off');

    const junk = hotCornerSection({ hotCorner: { corner: 5, action: 'explode', screens: { 'DP-1': 'x', '': {}, 'DP-2': { 'top-left': 'nope', middle: 'overview' } } } });
    check('junk falls back', junk.corner === 'top-left' && junk.action === 'overview'
        && !junk.screens['DP-1'] && JSON.stringify(Object.keys(junk.screens)) === '["DP-2"]'
        && junk.screens['DP-2']['top-left'] === 'off');
    check('a junk hotCorner gives an object back', typeof withHotCornerAction('x', 'DP-1', false, 'top-left', 'overview') === 'object');
    const many = {};
    for (let i = 0; i < 20; i++) many[`HDMI-${String(i).padStart(2, '0')}`] = { 'top-left': 'overview' };
    check('at most 16 screens are read', Object.keys(hotCornerSection({ hotCorner: { screens: many } }).screens).length === 16);
}

if (failures) {
    print(`${failures} failure(s)`);
    System.exit(1);
}
print('page-patches: all checks passed');
