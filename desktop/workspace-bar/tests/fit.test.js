// Run: node desktop/workspace-bar/tests/fit.test.js
import assert from 'node:assert/strict';
import { FIT_MIN, fitSize, roomFor } from '../fit.js';

// A dock of `n` square items with 16 px of padding.
const dock = (n, size, room, full = 60) => {
    let s = size;
    let applied = 0;
    const got = fitSize({ full, size, room, apply: (v) => { s = v; applied++; }, length: () => 16 + n * s });
    assert.equal(s, got, 'the last size laid out is the one returned');
    return { got, applied };
};

assert.deepEqual(dock(5, 60, 900), { got: 60, applied: 0 });
{
    const { got } = dock(20, 60, 900);
    assert.ok(got < 60 && 16 + 20 * got <= 900 && 16 + 20 * (got + 4) > 900, 'the thickest size that fits');
    assert.equal(dock(20, got, 900).got, got, 'stable when nothing changed');
    assert.equal(dock(10, got, 900).got, 60, 'grows back when windows close');
}
assert.equal(dock(200, 60, 900).got, FIT_MIN, 'never thinner than the minimum');
assert.equal(dock(200, 24, 900, 24).got, 24, 'a thin bar keeps its size');

const margin = (m) => ({ top: 0, right: 0, bottom: 0, left: 0, ...m });
assert.equal(roomFor(1000, { edge: 'left', margin: margin({ left: 6 }) }), 1000);
assert.equal(roomFor(1000, { edge: 'left', margin: margin({ top: 4, bottom: 4 }) },
    [{ edge: 'top', size: 36, margin: margin({ top: 6 }) }]), 1000 - 42 - 8 - 4);
assert.equal(roomFor(1600, { edge: 'bottom', margin: margin({}) },
    [{ edge: 'top', size: 36, margin: margin({ top: 6 }) }, { edge: 'left', size: 60, margin: margin({}) }]), 1600 - 60 - 8);
console.log('fit tests passed');
