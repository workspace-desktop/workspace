// Headless checks for the pure items[] transforms (items.js — no gi imports).
// Run: node desktop/workspace-bar/tests/items.test.js
import assert from 'node:assert/strict';

import {
    upsertExt,
    extHide,
    extShow,
    extMoveToSlot,
    extReorder,
    materializeSeq,
    insertAt,
    moveTo,
    reorderSeq,
    removeSpacer,
    patchSpacer,
} from '../items.js';

const ext = (uuid, slot, order, extra = {}) => ({ type: 'extension', uuid, slot, order, ...extra });
const spacer = (slot, order, extra = {}) => ({ type: 'spacer', slot, order, grow: true, size: 32, ...extra });

// --- upsertExt -------------------------------------------------------------------------

{
    // updates in place, never duplicates
    const items = [ext('a', 'start', 10), spacer('start', 20)];
    const out = upsertExt(items, 'a', { order: 99 });
    assert.equal(out.length, 2);
    assert.equal(out[0].order, 99);
    // appends when missing
    const out2 = upsertExt(items, 'b', { slot: 'end', order: 10 });
    assert.equal(out2.length, 3);
    assert.deepEqual(out2[2], { type: 'extension', uuid: 'b', slot: 'end', order: 10 });
    // never touches the input
    assert.equal(items[0].order, 10);
}

// --- moveTo (dragging a part) --------------------------------------------------------------

{
    const items = [ext('a', 'start', 10), spacer('start', 20), ext('b', 'start', 30), ext('c', 'end', 10, { settings: { x: 1 } })];
    const start = [{ kind: 'extension', uuid: 'a' }, { kind: 'spacer', spacerIndex: 0 }, { kind: 'extension', uuid: 'b' }];
    const order = (out, slot) => out.filter((it) => it.slot === slot).sort((x, y) => x.order - y.order).map((it) => it.uuid ?? '_');
    // Along its slot, past a spacer. `at` does not count the part itself.
    assert.deepEqual(order(moveTo(items, start, 'start', 2, 'a'), 'start'), ['_', 'b', 'a']);
    assert.deepEqual(order(moveTo(items, start, 'start', 0, 'b'), 'start'), ['b', 'a', '_']);
    // From another slot, with its settings.
    const over = moveTo(items, start, 'start', 1, 'c');
    assert.deepEqual(order(over, 'start'), ['a', 'c', '_', 'b']);
    assert.deepEqual(order(over, 'end'), []);
    assert.deepEqual(over.find((it) => it.uuid === 'c').settings, { x: 1 });
    // One that has no entry yet, because the bar put it there by itself.
    assert.deepEqual(order(moveTo(items, start, 'end', 0, 'new'), 'end').includes('new'), true);
}

// --- insertAt (the "+" picker) -----------------------------------------------------------

{
    // items: ext a + one spacer in start; insert a NEW extension between them
    const items = [ext('a', 'start', 10), spacer('start', 20)];
    const seq = [
        { kind: 'extension', uuid: 'a' },
        { kind: 'spacer', spacerIndex: 0 },
    ];
    const out = insertAt(items, seq, 'start', 1, { type: 'extension', uuid: 'x' });
    const byUuid = (u) => out.find((it) => it.type === 'extension' && it.uuid === u);
    assert.equal(byUuid('a').order, 10);
    assert.equal(byUuid('x').order, 20);
    assert.equal(byUuid('x').enabled, true);
    assert.equal(out.find((it) => it.type === 'spacer').order, 30);
}

{
    // inserting an extension that has a HIDDEN tombstone re-enables it (no duplicate)
    const items = [ext('x', 'end', 50, { enabled: false })];
    const out = insertAt(items, [], 'start', 0, { type: 'extension', uuid: 'x' });
    const xs = out.filter((it) => it.uuid === 'x');
    assert.equal(xs.length, 1);
    assert.deepEqual([xs[0].slot, xs[0].order, xs[0].enabled], ['start', 10, true]);
}

{
    // inserting a spacer at position 0 appends a fresh spacer item ordered first
    const items = [ext('a', 'start', 10)];
    const out = insertAt(items, [{ kind: 'extension', uuid: 'a' }], 'start', 0, {
        type: 'spacer',
        grow: true,
        size: 32,
    });
    const sp = out.find((it) => it.type === 'spacer');
    assert.deepEqual([sp.slot, sp.order, sp.grow], ['start', 10, true]);
    assert.equal(out.find((it) => it.uuid === 'a').order, 20);
}

// --- reorderSeq (context-menu nudge, through the MIXED sequence) --------------------------

{
    const items = [ext('a', 'start', 10), spacer('start', 20), ext('b', 'start', 30)];
    const seq = [
        { kind: 'extension', uuid: 'a' },
        { kind: 'spacer', spacerIndex: 0 },
        { kind: 'extension', uuid: 'b' },
    ];
    // nudge b one step earlier: it swaps with the SPACER, not with a
    const out = reorderSeq(items, seq, 'start', 2, -1);
    assert.equal(out.find((it) => it.uuid === 'a').order, 10);
    assert.equal(out.find((it) => it.uuid === 'b').order, 20);
    assert.equal(out.find((it) => it.type === 'spacer').order, 30);
    // boundary: can't move the first entry earlier
    assert.equal(reorderSeq(items, seq, 'start', 0, -1), null);
    assert.equal(reorderSeq(items, seq, 'start', 2, +1), null);
}

// --- materializeSeq keeps other slots untouched -------------------------------------------

{
    const items = [ext('a', 'start', 10), ext('z', 'end', 70), spacer('end', 80)];
    const out = materializeSeq(items, [{ kind: 'extension', uuid: 'a' }], 'start');
    assert.equal(out.find((it) => it.uuid === 'z').order, 70);
    assert.equal(out.find((it) => it.type === 'spacer').order, 80);
}

// --- materializeSeq rebases a same-slot entry whose extension isn't mounted yet ------------

{
    // 'ghost' is enabled in 'start' but absent from the mounted sequence (still
    // loading): after arranging [a, b] its stale order 5 must not drop it between
    // them when it mounts — it gets rebased after the arrangement.
    const items = [ext('ghost', 'start', 5), ext('a', 'start', 10)];
    const seq = [
        { kind: 'extension', uuid: 'a' },
        { kind: 'new', item: { type: 'extension', uuid: 'b' } },
    ];
    const out = materializeSeq(items, seq, 'start');
    assert.equal(out.find((it) => it.uuid === 'a').order, 10);
    assert.equal(out.find((it) => it.uuid === 'b').order, 20);
    assert.equal(out.find((it) => it.uuid === 'ghost').order, 30);
    // a HIDDEN tombstone in the slot is not touched (it isn't part of the arrangement)
    const items2 = [ext('gone', 'start', 5, { enabled: false })];
    const out2 = materializeSeq(items2, [{ kind: 'new', item: { type: 'extension', uuid: 'c' } }], 'start');
    assert.equal(out2.find((it) => it.uuid === 'gone').order, 5);
}

// --- spacer index addressing ---------------------------------------------------------------

{
    // removeSpacer removes exactly the nth spacer (array order), nothing else
    const items = [spacer('start', 10, { size: 1 }), ext('a', 'start', 20), spacer('end', 30, { size: 2 })];
    const out = removeSpacer(items, 1);
    assert.equal(out.length, 2);
    assert.equal(out.filter((it) => it.type === 'spacer').length, 1);
    assert.equal(out.find((it) => it.type === 'spacer').size, 1);
    // patchSpacer patches exactly the nth spacer
    const out2 = patchSpacer(items, 1, { grow: false, size: 64 });
    assert.equal(out2[0].size, 1);
    assert.deepEqual([out2[2].grow, out2[2].size], [false, 64]);
}

// --- catalog transforms (popup editor + context menu share these) --------------------------

{
    const catalog = [
        { uuid: 'a', enabled: true, currentSlot: 'start', currentOrder: 10 },
        { uuid: 'b', enabled: true, currentSlot: 'start', currentOrder: 20 },
        { uuid: 'c', enabled: true, currentSlot: 'end', currentOrder: 10 },
        { uuid: 'h', enabled: false, currentSlot: 'start', currentOrder: 30 },
    ];
    const items = [];
    // move lands at the END of the target slot
    const moved = extMoveToSlot(items, catalog, catalog[0], 'end');
    assert.deepEqual(moved, [{ type: 'extension', uuid: 'a', slot: 'end', order: 20 }]);
    // ... which includes SPACERS the catalog can't see (else a trailing spacer stays last)
    const withSpacer = [spacer('end', 50)];
    const moved2 = extMoveToSlot(withSpacer, catalog, catalog[0], 'end');
    assert.equal(moved2.find((it) => it.uuid === 'a').order, 60);
    // moving to the current slot is a no-op
    assert.equal(extMoveToSlot(items, catalog, catalog[0], 'start'), null);
    // reorder swaps a and b, materializing the slot's orders
    const swapped = extReorder(items, catalog, catalog[0], +1);
    assert.equal(swapped.find((it) => it.uuid === 'b').order, 10);
    assert.equal(swapped.find((it) => it.uuid === 'a').order, 20);
    // reorder at the boundary is a no-op
    assert.equal(extReorder(items, catalog, catalog[1], +1), null);
    // hide remembers where the extension was; show re-enables
    const hidden = extHide(items, catalog[0]);
    assert.deepEqual(hidden, [{ type: 'extension', uuid: 'a', slot: 'start', order: 10, enabled: false }]);
    const shown = extShow(hidden, catalog[3]);
    assert.equal(shown.find((it) => it.uuid === 'h').enabled, true);
}

console.log('items.test.js: all assertions passed');
