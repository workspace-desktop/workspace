// Headless checks for the wallpaper texture prune (texture-cache.js has no gi imports).
// Run: node desktop/workspace-wallpaper/tests/texture-cache.test.js
import assert from 'node:assert/strict';

import { devicePixels, parseTextureKey, staleTextureKeys } from '../texture-cache.js';

const wide = (16 / 9).toFixed(4);
const tall = (9 / 16).toFixed(4);
const key = (path, mode, shape, mtime) => `${path}|${mode}|${shape}|${mtime}`;

{
    // a path containing the separator still splits from the right
    const p = parseTextureKey(key('/pics/a|b.jpg', 'cover', wide, '7'));
    assert.deepEqual(p, { path: '/pics/a|b.jpg', mode: 'cover', shape: wide, mtime: '7' });
    assert.equal(parseTextureKey('garbage'), null);
}
{
    // Workspace 1 is active with its own file; workspace 0 shows the global image.
    // The rebuild decoded only the override. The global texture must survive, or
    // the next switch to workspace 0 decodes the full image again.
    const globalKey = key('/pics/global.jpg', 'cover', wide, '100');
    const overrideKey = key('/pics/ws1.jpg', 'cover', wide, '200');
    const stale = staleTextureKeys([globalKey, overrideKey], {
        used: new Set([overrideKey]),
        retain: new Map([['/pics/global.jpg', 100], ['/pics/ws1.jpg', 200]]),
        mode: 'cover',
        shapes: new Set([wide]),
    });
    assert.deepEqual(stale, []);
}
{
    // The override saved in place three times: only the current mtime stays.
    const old1 = key('/pics/ws1.jpg', 'cover', wide, '200');
    const old2 = key('/pics/ws1.jpg', 'cover', wide, '201');
    const cur = key('/pics/ws1.jpg', 'cover', wide, '202');
    const stale = staleTextureKeys([old1, old2, cur], {
        used: new Set([cur]),
        retain: new Map([['/pics/ws1.jpg', 202]]),
        mode: 'cover',
        shapes: new Set([wide]),
    });
    assert.deepEqual(stale, [old1, old2]);
}
{
    // An inactive workspace's file saved in place: the old copy goes too, even
    // though nothing in this pass used the new one.
    const old = key('/pics/ws2.jpg', 'cover', wide, '300');
    const stale = staleTextureKeys([old], {
        used: new Set(),
        retain: new Map([['/pics/ws2.jpg', 301]]),
        mode: 'cover',
        shapes: new Set([wide]),
    });
    assert.deepEqual(stale, [old]);
}
{
    // Replaced wallpapers, a changed mode and a departed screen shape all go.
    const replaced = key('/pics/old.jpg', 'cover', wide, '1');
    const otherMode = key('/pics/global.jpg', 'contain', wide, '100');
    const goneShape = key('/pics/global.jpg', 'cover', tall, '100');
    const live = key('/pics/global.jpg', 'cover', wide, '100');
    const stale = staleTextureKeys([replaced, otherMode, goneShape, live], {
        used: new Set(),
        retain: new Map([['/pics/global.jpg', 100]]),
        mode: 'cover',
        shapes: new Set([wide]),
    });
    assert.deepEqual(stale, [replaced, otherMode, goneShape]);
}
{
    // Tile keys use the exact size as their shape.
    const tile = key('/pics/t.png', 'tile', '1920x1080', '5');
    const opts = {
        used: new Set(),
        retain: new Map([['/pics/t.png', 5]]),
        mode: 'tile',
        shapes: new Set(['1920x1080']),
    };
    assert.deepEqual(staleTextureKeys([tile], opts), []);
    assert.deepEqual(staleTextureKeys([tile], { ...opts, shapes: new Set(['2560x1440']) }), [tile]);
}

{
    // A fractional scale: the mode is exact, logical size times scale is not.
    const o = { width: 1707, height: 960, scale: 1.5, current_mode: { width: 2560, height: 1440 } };
    assert.deepEqual(devicePixels(o), { w: 2560, h: 1440 });
    assert.equal((2560 / 1440).toFixed(4), (1920 / 1080).toFixed(4), 'shares a shape with 1080p');
    // A portrait screen swaps the mode's edges.
    assert.deepEqual(devicePixels({ ...o, orientation: '90' }), { w: 1440, h: 2560 });
    assert.deepEqual(devicePixels({ ...o, orientation: 'flipped-270' }), { w: 1440, h: 2560 });
    assert.deepEqual(devicePixels({ ...o, orientation: '180' }), { w: 2560, h: 1440 });
    // No mode: the rounded logical size is the fallback.
    assert.deepEqual(devicePixels({ width: 1280, height: 720, scale: 2 }), { w: 2560, h: 1440 });
    assert.equal(devicePixels({ width: 0, height: 0, scale: 1 }), null);
}

console.log('texture-cache: ok');
