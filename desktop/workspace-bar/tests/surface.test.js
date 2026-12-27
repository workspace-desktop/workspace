// Headless checks for the pure surface derivation (surface.js — no gi imports).
// Run: node desktop/workspace-bar/tests/surface.test.js
import assert from 'node:assert/strict';

import { deriveSurface, grownFrom } from '../surface.js';

const base = {
    id: 't',
    mode: 'bar',
    edge: 'top',
    length: 'fill',
    align: 'center',
    exclusive: 'auto',
    size: 32,
    layer: 'top',
    margin: { top: 0, right: 0, bottom: 0, left: 0 },
    keyboard: 'none',
};

// --- anchors follow edge + length/align ------------------------------------------------

{
    const d = deriveSurface({ ...base });
    assert.deepEqual(d.anchors, { top: true, bottom: false, left: true, right: true });
    assert.equal(d.orientation, 'horizontal');
}
{
    const d = deriveSurface({ ...base, edge: 'left' });
    assert.deepEqual(d.anchors, { top: true, bottom: true, left: true, right: false });
    assert.equal(d.orientation, 'vertical');
}
{
    // fit + align start anchors the edge + the perpendicular start only
    const d = deriveSurface({ ...base, edge: 'left', length: 'fit', align: 'start' });
    assert.deepEqual(d.anchors, { top: true, bottom: false, left: true, right: false });
}
{
    // fit + align center anchors only the edge (centered, natural size)
    const d = deriveSurface({ ...base, edge: 'bottom', length: 'fit' });
    assert.deepEqual(d.anchors, { top: false, bottom: true, left: false, right: false });
}

// --- exclusive zone derivation ----------------------------------------------------------

{
    // 'auto' ALWAYS reserves the measured size: the configured thickness is only a size
    // request, and content can exceed it (font scale) — reserving the number left the
    // surplus unreserved and a tucked-in dock crossed into the bar's bottom edge.
    const d = deriveSurface({ ...base, size: 32 });
    assert.equal(d.exclusiveZone, 'auto-natural');
    assert.equal(deriveSurface({ ...base, size: 0 }).exclusiveZone, 'auto-natural');
}
{
    assert.equal(deriveSurface({ ...base, exclusive: 'respect' }).exclusiveZone, 0);
    assert.equal(deriveSurface({ ...base, exclusive: 'ignore' }).exclusiveZone, -1);
    // an explicit int passes through untouched
    assert.equal(deriveSurface({ ...base, exclusive: 40 }).exclusiveZone, 40);
}

// --- free placement ----------------------------------------------------------------------

{
    const d = deriveSurface({
        ...base,
        mode: 'free',
        x: 100,
        y: 60,
        width: 300,
        height: 0,
    });
    // single-corner anchor + margins as the offset; reserves nothing
    assert.deepEqual(d.anchors, { top: true, bottom: false, left: true, right: false });
    assert.deepEqual(d.margins, { top: 60, left: 100, right: 0, bottom: 0 });
    assert.equal(d.exclusiveZone, -1);
    assert.equal(d.width, 300);
    assert.equal(d.height, 0); // 0 = natural
}

for (const reveal of ['autohide', 'dodge']) {
    const d = deriveSurface({ ...base, reveal, edge: 'right', align: 'start', length: 'fit' });
    assert.equal(d.namespace, `workspace-reveal:${reveal}:right:t`);
    assert.equal(d.exclusiveZone, 0);
    assert.equal(deriveSurface({ ...base, reveal, exclusive: 40 }).exclusiveZone, 0);
    assert.equal(deriveSurface({ ...base, reveal, layer: 'bottom' }).layer, 'top');
}

// Where a bar is after it got longer or thicker.
{
    const wide = { x: 100, y: 10, width: 400, height: 40 };
    const tall = { x: 10, y: 100, width: 40, height: 400 };
    const at = (place, size, bar, packed = true) => {
        const { x, y } = grownFrom(place, size, { mode: 'bar', align: 'center', ...bar }, packed);
        return [x, y];
    };
    // 60 longer: by alignment.
    assert.deepEqual(at(wide, [460, 40], { edge: 'top', align: 'start' }), [100, 10]);
    assert.deepEqual(at(wide, [460, 40], { edge: 'top' }), [70, 10]);
    assert.deepEqual(at(wide, [460, 40], { edge: 'top', align: 'end' }), [40, 10]);
    assert.deepEqual(at(tall, [40, 460], { edge: 'left' }), [10, 70]);
    // 20 thicker: away from its edge.
    assert.deepEqual(at(wide, [400, 60], { edge: 'top' }), [100, 10]);
    assert.deepEqual(at(wide, [400, 60], { edge: 'bottom' }), [100, -10]);
    assert.deepEqual(at(tall, [60, 400], { edge: 'left' }), [10, 100]);
    assert.deepEqual(at(tall, [60, 400], { edge: 'right' }), [-10, 100]);
    // A bar over the whole edge keeps its start, a free bar its corner.
    assert.deepEqual(at(wide, [460, 60], { edge: 'bottom' }, false), [100, -10]);
    assert.deepEqual(at(wide, [460, 60], { edge: 'bottom', mode: 'free' }), [100, 10]);
}

console.log('surface.test.js: all assertions passed');
