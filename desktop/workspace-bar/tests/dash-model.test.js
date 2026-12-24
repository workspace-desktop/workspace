// Headless checks for the Dash's layout and filter rules (dash-model.js, no gi imports).
// Run: node desktop/workspace-bar/tests/dash-model.test.js
import assert from 'node:assert/strict';

import {
    DASH, DASH_LIMITS, LENS_FILTERS, Lru, appPassesFilter, dashAttach, dashGap, dashGeometry, dashHeaderHeight, dashSize,
    fileKind, filePassesFilter, formatLength, parseLength,
    filesLensItems, homeFilesItems, homeSections, imageHeader, isMedia, jpegSize, newestMatching, pngSize, uniqueByUri,
    pickCover, planSections,
} from '../dash-model.js';

{
    // A screen with room: Unity's seven columns at a fixed size.
    const g = dashGeometry(2048 - 64, 1152 - 26);
    assert.equal(g.columns, 7);
    assert.equal(g.width, 7 * DASH.tile + 2 * DASH.pad);
    assert.equal(g.height, DASH.height);
    // The same Dash on a bigger screen: Unity did not grow it.
    assert.deepEqual(dashGeometry(3840 - 64, 2160 - 26), g);
    // A narrow screen: fewer columns, never wider than the room.
    const n = dashGeometry(800, 500);
    assert.equal(n.columns, 4);
    assert.ok(n.width <= 800);
    assert.equal(n.height, 500);
    // Tiny or unknown room: at least the minimum columns, no NaN.
    const t = dashGeometry(200, 0);
    assert.equal(t.columns, DASH.minColumns);
    assert.equal(t.width, 200);
    assert.equal(t.height, DASH.height);
    const u = dashGeometry(undefined, NaN);
    assert.ok(Number.isFinite(u.width) && Number.isFinite(u.height));
}
{
    // The near corner sits on the bar's far edge; the far corner is the round one.
    assert.deepEqual(dashAttach('left'), { position: 'RIGHT', align: 'START', point: 'top-right', corner: 'bottom-right' });
    assert.deepEqual(dashAttach('right'), { position: 'LEFT', align: 'START', point: 'top-left', corner: 'bottom-left' });
    assert.deepEqual(dashAttach('top'), { position: 'BOTTOM', align: 'START', point: 'bottom-left', corner: 'bottom-right' });
    assert.deepEqual(dashAttach('bottom'), { position: 'TOP', align: 'START', point: 'top-left', corner: 'top-right' });
    assert.deepEqual(dashAttach('left', true), { position: 'RIGHT', align: 'END', point: 'bottom-right', corner: 'top-right' });
    assert.deepEqual(dashAttach('right', true), { position: 'LEFT', align: 'END', point: 'bottom-left', corner: 'top-left' });
    assert.deepEqual(dashAttach('nonsense'), dashAttach('left'));
}
{
    // A bar that floats keeps the Dash at its own distance from the edge.
    assert.equal(dashGap({ top: 4, right: 0, bottom: 4, left: 6 }, 'left'), 6);
    assert.equal(dashGap({ top: 4, right: 0, bottom: 4, left: 0 }, 'left'), 0);
    assert.equal(dashGap({ top: 0, right: 0, bottom: 1, left: 0 }, 'bottom'), 4);
    assert.equal(dashGap({ top: 200 }, 'top'), 24);
    assert.equal(dashGap(undefined, 'left'), 0);
}
{
    // Home: one row per section, the rows left over go to the last one.
    const plan = planSections([{ id: 'recent', total: 30 }, { id: 'apps', total: 150 }], { columns: 7, rows: 3 });
    assert.deepEqual(plan, [
        { id: 'recent', shown: 7, more: 23 },
        { id: 'apps', shown: 14, more: 136 },
    ]);
    // Fewer results than a row: all of them, nothing more.
    assert.deepEqual(planSections([{ id: 'recent', total: 3 }, { id: 'apps', total: 5 }], { columns: 7, rows: 3 }), [
        { id: 'recent', shown: 3, more: 0 },
        { id: 'apps', shown: 5, more: 0 },
    ]);
    // An empty section takes no row and no header.
    assert.deepEqual(planSections([{ id: 'recent', total: 0 }, { id: 'apps', total: 40 }], { columns: 7, rows: 3 }), [
        { id: 'apps', shown: 40, more: 0 },
    ]);
    // "See N more results" expands that section, up to its limit.
    const ex = planSections([{ id: 'recent', total: 30, limit: 20 }, { id: 'apps', total: 150 }],
        { columns: 7, rows: 3, expanded: new Set(['recent']) });
    assert.deepEqual(ex[0], { id: 'recent', shown: 20, more: 0 });
    // Collapsed, it offers only what expanding can show.
    const col = planSections([{ id: 'recent', total: 30, limit: 20 }, { id: 'apps', total: 150 }], { columns: 7, rows: 3 });
    assert.deepEqual(col[0], { id: 'recent', shown: 7, more: 13 });
    // A lens with one section shows it whole, up to its limit.
    assert.deepEqual(planSections([{ id: 'apps', total: 500, limit: 400 }], { columns: 7, rows: 3 }), [
        { id: 'apps', shown: 400, more: 0 },
    ]);
    // More sections than rows: each still gets one row.
    const many = planSections(['a', 'b', 'c', 'd'].map((id) => ({ id, total: 9 })), { columns: 7, rows: 3 });
    assert.deepEqual(many.map((p) => p.shown), [7, 7, 7, 7]);
}
{
    assert.equal(fileKind('inode/directory'), 'folders');
    assert.equal(fileKind('image/png'), 'images');
    assert.equal(fileKind('audio/flac'), 'audio');
    assert.equal(fileKind('video/mp4'), 'videos');
    assert.equal(fileKind('text/plain'), 'documents');
    assert.equal(fileKind('application/pdf'), 'documents');
    assert.equal(fileKind('application/vnd.oasis.opendocument.text'), 'documents');
    assert.equal(fileKind('application/zip'), 'other');
    assert.equal(fileKind(undefined), 'other');

    assert.ok(filePassesFilter('image/png', new Set()));
    assert.ok(filePassesFilter('image/png', new Set(['images'])));
    assert.ok(!filePassesFilter('text/plain', new Set(['images'])));

    // The Files lens keeps recent media, so its type filters can find it.
    const photo = { uri: 'file:///h/a.jpg', mime: 'image/jpeg' };
    const song = { uri: 'file:///h/b.flac', mime: 'audio/flac' };
    const note = { uri: 'file:///h/Documents/c.txt', mime: 'text/plain' };
    assert.deepEqual(filesLensItems([photo, song, note], [note], new Set(['images'])), [photo]);
    assert.deepEqual(filesLensItems([photo, song], [note], new Set(['audio'])), [song]);
    assert.deepEqual(filesLensItems([photo, note], [note], new Set()), [photo, note]);
    assert.deepEqual(uniqueByUri([photo], [photo, note]), [photo, note]);
    // Home's "Files and folders" leaves media out of both sources.
    const docPhoto = { uri: 'file:///h/Documents/scan.jpg', mime: 'image/jpeg' };
    assert.deepEqual(homeFilesItems([photo, note], [docPhoto, note]), [note]);
    assert.ok(isMedia('video/mp4') && !isMedia('application/pdf'));

    // PNG header size, read before decoding.
    const ihdr = (w, h) => Uint8Array.from([
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52,
        (w >>> 24) & 255, (w >>> 16) & 255, (w >>> 8) & 255, w & 255,
        (h >>> 24) & 255, (h >>> 16) & 255, (h >>> 8) & 255, h & 255,
    ]);
    assert.deepEqual(pngSize(ihdr(256, 192)), { width: 256, height: 192 });
    assert.deepEqual(pngSize(ihdr(2048, 70000)), { width: 2048, height: 70000 });
    assert.equal(pngSize(ihdr(1, 1).slice(0, 20)), null);
    assert.equal(pngSize(Uint8Array.from([0xff, 0xd8, 0xff, ...new Array(30).fill(0)])), null);

    // JPEG header size: the first SOFn segment, after any APPn segments.
    const seg = (marker, body) => [0xff, marker, ((body.length + 2) >> 8) & 255, (body.length + 2) & 255, ...body];
    const sof = (marker, w, h) => seg(marker, [8, (h >> 8) & 255, h & 255, (w >> 8) & 255, w & 255, 3]);
    const jpeg = (...parts) => Uint8Array.from([0xff, 0xd8, ...parts.flat()]);
    assert.deepEqual(jpegSize(jpeg(seg(0xe0, new Array(14).fill(0)), sof(0xc0, 4000, 3000))), { width: 4000, height: 3000 });
    assert.deepEqual(jpegSize(jpeg(seg(0xe1, new Array(5000).fill(0)), seg(0xc4, [0, 1]), sof(0xc2, 640, 480))),
        { width: 640, height: 480 }, 'progressive, after EXIF and a DHT');
    assert.equal(jpegSize(jpeg(seg(0xe1, new Array(5000).fill(0)))), null, 'ends before any SOFn');
    assert.equal(jpegSize(jpeg(seg(0xda, [0, 0]), sof(0xc0, 1, 1))), null, 'scan data before a SOFn');
    assert.equal(jpegSize(ihdr(10, 10)), null);
    assert.deepEqual(imageHeader(ihdr(300, 200)), { format: 'png', width: 300, height: 200 });
    assert.deepEqual(imageHeader(jpeg(sof(0xc0, 50, 60))), { format: 'jpeg', width: 50, height: 60 });
    assert.equal(imageHeader(Uint8Array.from([0x47, 0x49, 0x46, 0x38, 0x39, 0x61, 1, 0, 1, 0])), null, 'GIF is not decoded');

    // A folder listing filters before it cuts: an old file that matches the
    // search survives a folder full of newer ones.
    const rows = Array.from({ length: 120 }, (_, i) => ({ name: `new ${i}`, modified: 1000 + i }));
    rows.push({ name: 'old invoice', modified: 1 });
    assert.deepEqual(newestMatching(rows, (f) => f.name.includes('invoice'), 90).map((f) => f.name), ['old invoice']);
    const newest = newestMatching(rows, () => true, 3);
    assert.deepEqual(newest.map((f) => f.modified), [1119, 1118, 1117]);

    assert.ok(appPassesFilter('Graphics;Viewer;', new Set()));
    assert.ok(appPassesFilter('Graphics;Viewer;', new Set(['Graphics', 'Office'])));
    assert.ok(!appPassesFilter('Game;', new Set(['Graphics'])));
    assert.ok(!appPassesFilter(null, new Set(['Graphics'])));

    assert.deepEqual(homeSections(new Set()), ['recent', 'apps']);
    assert.deepEqual(homeSections(new Set(['photos', 'apps'])), ['apps', 'photos']);
    // Every lens with filters has ids that the filter functions understand.
    for (const f of LENS_FILTERS.files) assert.notEqual(f.id, '');
    assert.equal(LENS_FILTERS.recent, LENS_FILTERS.files);
    assert.equal(LENS_FILTERS.photos, undefined);
}
{
    assert.equal(pickCover(['01 Song.mp3', 'Cover.JPG']), 'Cover.JPG');
    assert.equal(pickCover(['folder.png', 'cover.jpg']), 'cover.jpg'); // cover wins over folder
    assert.equal(pickCover(['song.mp3', 'notes.txt']), null);
    assert.equal(pickCover([]), null);
}
{
    // Count cap.
    const l = new Lru(2);
    l.set('a', 1);
    l.set('b', 2);
    assert.equal(l.get('a'), 1); // a is now the newest
    l.set('c', 3);
    assert.ok(l.has('a') && l.has('c') && !l.has('b'));
    // Cost cap: the oldest goes until the total fits.
    const c = new Lru(10, { maxCost: 100, cost: (v) => v });
    c.set('x', 60);
    c.set('y', 30);
    assert.equal(c.total, 90);
    c.set('z', 50);
    assert.ok(!c.has('x') && c.has('y') && c.has('z'));
    assert.equal(c.total, 80);
    // An entry that alone costs more than the cap is refused, and the rest stay.
    assert.equal(c.set('huge', 500), false);
    assert.ok(!c.has('huge') && c.has('y') && c.has('z'));
    assert.equal(c.total, 80);
    // So is a new value for a key that is there, and the old value stays.
    assert.equal(c.set('y', 500), false);
    assert.equal(c.get('y'), 30);
    assert.equal(c.total, 80);
    assert.equal(c.set('fits', 100), true);
    assert.equal(c.size, 1);
    assert.equal(c.total, 100);
    // Replacing a key replaces its cost.
    c.set('huge', 10);
    assert.equal(c.total, 10);
    assert.ok(c.delete('huge'));
    assert.equal(c.total, 0);
    c.set('q', 1);
    c.clear();
    assert.equal(c.size, 0);
    assert.equal(c.total, 0);
}
{
    // The search row lines up with a launcher button at the top of the bar,
    // and keeps its usual height when the button sits further down.
    assert.equal(dashHeaderHeight(32, 64), 64);
    assert.equal(dashHeaderHeight(20, 64), 52);
    assert.equal(dashHeaderHeight(540, 64), 56);
    assert.equal(dashHeaderHeight(NaN, 64), 56);
}
{
    // A set size: px, "px" strings and percentages; anything else is no setting.
    assert.deepEqual(parseLength(900), { value: 900, unit: 'px' });
    assert.deepEqual(parseLength('900px'), { value: 900, unit: 'px' });
    assert.deepEqual(parseLength(' 60% '), { value: 60, unit: '%' });
    for (const bad of [0, -5, NaN, '', 'wide', '60 %%', '-10%', null, undefined, {}, '1e9']) {
        assert.equal(parseLength(bad), null, String(bad));
    }
    assert.equal(formatLength(900.4, 'px'), 900);
    assert.equal(formatLength(60, '%'), '60%');

    // No setting: exactly the default size.
    const room = [1920 - 64, 1080 - 26];
    const plain = dashSize({}, ...room);
    assert.deepEqual(plain, { ...dashGeometry(...room), rows: DASH.rows });
    assert.deepEqual(dashSize(undefined, ...room), plain);
    assert.deepEqual(dashSize({ width: 'junk', height: -1 }, ...room), plain);
    // Setting the default px size gives the default layout.
    const same = dashSize({ width: plain.width, height: DASH.height }, ...room);
    assert.deepEqual(same, plain);

    // px: taken as set, with columns and rows to fill it.
    const px = dashSize({ width: 1500, height: 900 }, ...room);
    assert.equal(px.width, 1500);
    assert.equal(px.height, 900);
    assert.equal(px.columns, Math.floor((1500 - 2 * DASH.pad) / DASH.tile));
    assert.ok(px.rows > DASH.rows);

    // Percentages are of the room on each screen, in logical px: a 2560x1440
    // screen at scale 1.25 is 2048x1152.
    const pct = { width: '50%', height: '75%' };
    const scaled = dashSize(pct, 2048 - 64, 1152 - 26);
    assert.equal(scaled.width, Math.round((2048 - 64) / 2));
    assert.equal(scaled.height, Math.round((1152 - 26) * 0.75));
    const plainScreen = dashSize(pct, ...room);
    assert.equal(plainScreen.width, Math.round(room[0] / 2));
    assert.equal(plainScreen.height, Math.round(room[1] * 0.75));
    assert.notEqual(scaled.width, plainScreen.width);

    // Bounds: never smaller than the layout needs, never larger than the room.
    const tiny = dashSize({ width: 10, height: '1%' }, ...room);
    assert.equal(tiny.width, DASH_LIMITS.minWidth);
    assert.equal(tiny.height, DASH_LIMITS.minHeight);
    assert.equal(tiny.columns, DASH.minColumns);
    assert.equal(tiny.rows, 1);
    const huge = dashSize({ width: 99999, height: '250%' }, ...room);
    assert.equal(huge.width, room[0]);
    assert.equal(huge.height, room[1]);
    assert.ok(huge.columns <= DASH_LIMITS.maxColumns && huge.rows <= DASH_LIMITS.maxRows);
    // A screen smaller than the minimum: the room wins.
    const small = dashSize({ width: 600, height: 400 }, 480, 300);
    assert.equal(small.width, 480);
    assert.equal(small.height, 300);
    // A percentage of an unknown room is no setting; px still applies.
    const unknown = dashSize({ width: '50%', height: 700 }, 0, NaN);
    assert.equal(unknown.width, dashGeometry(0, NaN).width);
    assert.equal(unknown.height, 700);
}
console.log('dash-model tests passed');
