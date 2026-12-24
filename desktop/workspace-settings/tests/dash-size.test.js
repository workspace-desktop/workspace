// The Dash size rows on the Extensions page: what they read from config.json
// and what they write to it.
//
//   node desktop/workspace-settings/tests/dash-size.test.js
import assert from 'node:assert/strict';

import {
    DASH_DEFAULT, DASH_MIXED_NOTE, applyDashSize, dashItems, dashSizeNote, readDashSize,
} from '../lib/dash-size.js';
import { dashSize } from '../../workspace-bar/dash-model.js';

const config = () => ({
    bars: [
        { id: 'panel', items: [{ uuid: 'clock@workspace' }] },
        { id: 'launcher', items: [{ uuid: 'dash@workspace', slot: 'start' }, { uuid: 'pinned-dock@workspace', settings: { x: 1 } }] },
        { id: 'second', items: [{ uuid: 'dash@workspace', settings: { width: 900, keep: true } }] },
        { id: 'off', items: [{ uuid: 'dash@workspace', enabled: false }] },
        null,
        { id: 'junk', items: [null, 7] },
    ],
});

{
    // Only enabled Dash items count.
    assert.equal(dashItems(config()).length, 2);
    // A Dash on a disabled bar does not count either, even when listed first:
    // it neither sets the shown size nor gets its saved settings overwritten.
    const parked = { bars: [
        { id: 'old', enabled: false, items: [{ uuid: 'dash@workspace', settings: { width: '30%' } }] },
        { id: 'launcher', items: [{ uuid: 'dash@workspace', settings: { width: 1000 } }] },
    ] };
    assert.equal(dashItems(parked).length, 1);
    assert.deepEqual(readDashSize(parked).width, { value: 1000, unit: 'px', set: true, mixed: false });
    assert.ok(applyDashSize(parked, 'width', 70, '%'));
    assert.deepEqual(parked.bars[0].items[0].settings, { width: '30%' });
    assert.deepEqual(parked.bars[1].items[0].settings, { width: '70%' });
    assert.equal(dashItems({}).length, 0);
    assert.equal(dashItems({ bars: 'x' }).length, 0);
}
{
    // Unset axes read as the default in px.
    const cfg = { bars: [{ items: [{ uuid: 'dash@workspace' }] }] };
    assert.deepEqual(readDashSize(cfg), {
        width: { value: DASH_DEFAULT.width, unit: 'px', set: false, mixed: false },
        height: { value: DASH_DEFAULT.height, unit: 'px', set: false, mixed: false },
    });
    // The default is what the Dash draws without a setting.
    const room = [1920 - 64, 1080 - 26];
    assert.equal(dashSize({}, ...room).width, DASH_DEFAULT.width);
    assert.equal(dashSize({}, ...room).height, DASH_DEFAULT.height);
}
{
    // A write sets every enabled Dash and keeps their other settings.
    const cfg = config();
    assert.ok(applyDashSize(cfg, 'width', 60, '%'));
    assert.ok(applyDashSize(cfg, 'height', 720, 'px'));
    const [a, b] = dashItems(cfg);
    assert.deepEqual(a.settings, { width: '60%', height: 720 });
    assert.deepEqual(b.settings, { width: '60%', keep: true, height: 720 });
    assert.equal(cfg.bars[3].items[0].settings, undefined, 'a removed Dash is left alone');
    assert.deepEqual(cfg.bars[1].items[1].settings, { x: 1 }, 'other extensions are left alone');
    assert.deepEqual(readDashSize(cfg).width, { value: 60, unit: '%', set: true, mixed: false });
    // What was written is what the Dash resolves.
    assert.equal(dashSize(a.settings, 2000, 1000).width, 1200);

    // Reset removes the keys and only those.
    assert.ok(applyDashSize(cfg, 'width', null) && applyDashSize(cfg, 'height', null));
    assert.deepEqual(dashItems(cfg)[1].settings, { keep: true });
    assert.equal(readDashSize(cfg).height.set, false);
}
{
    // No Dash placed, or a bad axis name: nothing is written.
    const cfg = { bars: [{ items: [{ uuid: 'clock@workspace' }] }] };
    assert.equal(applyDashSize(cfg, 'width', 900, 'px'), false);
    assert.equal(applyDashSize(config(), 'depth', 900, 'px'), false);
    // A settings value that is not an object is replaced, not spread.
    const odd = { bars: [{ items: [{ uuid: 'dash@workspace', settings: [1, 2] }] }] };
    applyDashSize(odd, 'height', 50, '%');
    assert.deepEqual(odd.bars[0].items[0].settings, { height: '50%' });
}
{
    // Dashes set to different sizes read as mixed on that axis, and the rows
    // say so; the same sizes do not.
    const cfg = config(); // launcher Dash unset, second Dash 900 px wide
    const size = readDashSize(cfg);
    assert.equal(size.width.mixed, true);
    assert.equal(size.width.set, false, 'the first Dash is still the one shown');
    assert.equal(size.height.mixed, false, 'neither sets a height');
    assert.equal(dashSizeNote(size.width, 'plain'), DASH_MIXED_NOTE, 'the row says they differ');
    assert.equal(dashSizeNote(size.height, 'plain'), 'plain');
    assert.ok(applyDashSize(cfg, 'width', 900, 'px'));
    assert.equal(readDashSize(cfg).width.mixed, false, 'one write makes them match');
    assert.equal(dashSizeNote(readDashSize(cfg).width, 'plain'), 'plain', 'and the note goes after the save');
    // A write to the other axis leaves a width difference, and its note, in place.
    const apart = config();
    assert.ok(applyDashSize(apart, 'height', 600, 'px'));
    assert.equal(dashSizeNote(readDashSize(apart).width, 'plain'), DASH_MIXED_NOTE);
    // "900px" and 900 are the same size.
    const same = { bars: [
        { items: [{ uuid: 'dash@workspace', settings: { width: 900 } }] },
        { items: [{ uuid: 'dash@workspace', settings: { width: '900px' } }] },
    ] };
    assert.equal(readDashSize(same).width.mixed, false);
    assert.equal(readDashSize({}).width.mixed, false, 'no Dash is not mixed');
}
console.log('dash-size tests passed');
