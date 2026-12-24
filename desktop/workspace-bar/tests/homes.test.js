// Headless checks for bar home resolution (homes.js — no gi imports).
// Run: node desktop/workspace-bar/tests/homes.test.js
import assert from 'node:assert/strict';

import { instanceKey, largestMonitor, orphanedScreens, resolveHomes } from '../homes.js';

// The user's desk: a vertical LG on the left, an HP upside down on top, the
// LG Ultragear as the main screen. DP-3 is the one that gets unplugged.
const DP1 = { connector: 'DP-1', width: 1080, height: 1920 };
const DP2 = { connector: 'DP-2', width: 1920, height: 1080 };
const DP3 = { connector: 'DP-3', width: 2560, height: 1440 };
const all = [DP1, DP2, DP3];
const top = { id: 'garden-top', output: 'primary' };
const dash = { id: 'garden-dash', output: 'primary' };

{
    // primary follows the Core's main screen
    const homes = resolveHomes([top, dash], all, 'DP-3');
    assert.deepEqual(homes.map((h) => h.connector), ['DP-3', 'DP-3']);
    assert.ok(homes.every((h) => h.orphanOf === null));
}
{
    // a primary the Gdk list does not know yet → unset, the compositor decides
    const homes = resolveHomes([top], all, 'HDMI-A-9');
    assert.equal(homes[0].connector, null);
    assert.equal(resolveHomes([top], all, null)[0].connector, null);
}
{
    // 'all' is one instance per monitor, not a connector called "all"
    const homes = resolveHomes([{ id: 'b', output: 'all' }], all, 'DP-3');
    assert.deepEqual(homes.map((h) => h.connector), ['DP-1', 'DP-2', 'DP-3']);
    assert.deepEqual(homes.map((h) => instanceKey(h.bar.id, h.connector)),
        ['b@DP-1', 'b@DP-2', 'b@DP-3']);
    // no monitors at all: one instance, compositor default
    assert.deepEqual(resolveHomes([{ id: 'b', output: 'all' }], [], null),
        [{ bar: { id: 'b', output: 'all' }, connector: null, orphanOf: null }]);
    // monitors Gdk left unnamed arrive with opaque ids from the caller, one bar each
    const anon = resolveHomes([{ id: 'b', output: 'all' }], [DP1, { connector: 'anon:1', width: 1, height: 1 }], null);
    assert.deepEqual(anon.map((h) => h.connector), ['DP-1', 'anon:1']);
    // a monitor with NO identity at all (caller bug) still yields the default bar
    assert.deepEqual(resolveHomes([{ id: 'b', output: 'all' }], [{ connector: null, width: 1, height: 1 }], null)
        .map((h) => h.connector), [null]);
}
{
    // pinned to a present port
    const homes = resolveHomes([{ id: 'left', output: 'DP-1' }], all, 'DP-3');
    assert.deepEqual(homes, [{ bar: { id: 'left', output: 'DP-1' }, connector: 'DP-1', orphanOf: null }]);
}
{
    // the pinned port is gone: orphan on the biggest screen left, listed FIRST.
    // DP-1 and DP-2 are the same panel turned; equal area, so the earlier wins.
    const remaining = [DP1, DP2];
    const pinned = { id: 'main-bar', output: 'DP-3' };
    const left = { id: 'left', output: 'DP-1' };
    const homes = resolveHomes([left, pinned], remaining, 'DP-2');
    assert.deepEqual(homes, [
        { bar: pinned, connector: 'DP-1', orphanOf: 'DP-3' },
        { bar: left, connector: 'DP-1', orphanOf: null },
    ]);
    assert.deepEqual(orphanedScreens(homes), ['DP-3']);
    // the two instances of the shared screen have distinct keys
    assert.notEqual(instanceKey(pinned.id, 'DP-1'), instanceKey(left.id, 'DP-1'));
}
{
    // the user's answer
    const remaining = [DP1, DP2];
    const pinned = { id: 'main-bar', output: 'DP-3' };
    const hp = { id: 'hp-bar', output: 'DP-2' };
    const left = { id: 'left', output: 'DP-1' };
    const keepThis = resolveHomes([hp, left, pinned], remaining, 'DP-2', new Map([['DP-3', 'this']]));
    assert.deepEqual(keepThis.map((h) => h.bar.id), ['hp-bar', 'left']);
    const keepUnplugged = resolveHomes([hp, left, pinned], remaining, 'DP-2', new Map([['DP-3', 'unplugged']]));
    // the landing screen's own bar goes, the OTHER screen's bar is untouched
    assert.deepEqual(keepUnplugged.map((h) => h.bar.id), ['main-bar', 'hp-bar']);
    const both = resolveHomes([hp, left, pinned], remaining, 'DP-2', new Map([['DP-3', 'both']]));
    assert.equal(both.length, 3);
    // the screen comes back: no orphans, the answer is moot
    const back = resolveHomes([hp, left, pinned], all, 'DP-3', new Map([['DP-3', 'this']]));
    assert.deepEqual(orphanedScreens(back), []);
    assert.equal(back.length, 3);
}
{
    // biggest by area, ties stable; no monitors → null
    assert.equal(largestMonitor(all), DP3);
    assert.equal(largestMonitor([DP2, { connector: 'X', width: 1080, height: 1920 }]), DP2);
    assert.equal(largestMonitor([]), null);
    // a monitor with no connector name can never be a home
    const homes = resolveHomes([{ id: 'p', output: 'DP-9' }], [{ connector: null, width: 9, height: 9 }], null);
    assert.deepEqual(homes, [{ bar: { id: 'p', output: 'DP-9' }, connector: null, orphanOf: null }]);
}
console.log('homes.test.js: ok');
