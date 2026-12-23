import assert from 'node:assert/strict';
import { beside, facing, glide, touches, beginDrag, cursorFor, grip, dragBounds, previewBounds, fallbackSize, area, circleBounds, appointment, appointmentReply, calendar, question, practice, countdown, closesAlone, RECEIPT_MS } from '../magic.js';

for (const [w, h] of [[1920, 1080], [720, 1280], [530, 490]]) {
    for (const x of [0, w / 2, w - 1]) for (const y of [0, h - 1]) {
        const [left, top] = beside([x, y], [w, h], [458, 440]).at;
        assert(left >= 0 && top >= 0 && left + 458 <= w && top + 440 <= h);
        for (const scale of [1, 1.25, 1.5, 2]) {
            const pixels = [w, h].map(n => Math.round(n * scale));
            const rect = area({ bounds: [0, 0, w, h], point: [x, y], scale, pixels });
            for (const [i, [at, length]] of rect.entries()) {
                assert(at >= 0 && at + length <= pixels[i]);
                assert.equal(length, [360, 220][i] * scale);
            }
        }
    }
}
const edge = { point: [270, 347], bounds: [140, 120, 1040, 660], scale: 1, pixels: [1040, 660] };
const target = previewBounds(edge);
assert(beside(edge.point, [1320, 900], [458, 440], target).at[0] > target[0] + target[2]);
{
    // Beside the selection and level with it. Its own side faces it.
    const at = beside(edge.point, [1320, 900], [458, 440], target).at;
    assert.equal(at[1], Math.round(target[1]));
    assert.equal(facing(target, [...at, 458, 440]), 'left');
    assert.equal(facing([700, 50, 300, 200], [100, 50, 458, 440]), 'right');
    assert.equal(facing([100, 50, 300, 200], [100, 268, 458, 440]), 'top');
    assert.equal(facing([100, 600, 300, 200], [100, 100, 458, 440]), 'bottom');
    assert.equal(facing([0, 100, 1300, 200], [700, 100, 458, 440]), null);
}
const event = { title: 'Meeting, lunch; ' + '☎'.repeat(60), date: '2028-02-29', start: '11:30', end: '12:00', location: 'Here' };
for (const patch of [{ title: 'Text\r\nBEGIN:VALARM' }, { date: '2027-02-29' }, { start: '25:63' },
    { end: '10:00' }, { location: {} }, { title: null }, { title: 'abc\u202e' }])
    assert.equal(appointment({ ...event, ...patch }), null);
assert.deepEqual(appointmentReply('```json\n' + JSON.stringify(event) + '\n```'), event);
assert.equal(appointmentReply('```json\n{}\n```'), null);
assert(question('Add to calendar', null, new Date(2028, 1, 29)).includes('2028-02-29'));
const file = calendar(event, 'uid');
assert(file.includes('SUMMARY:Meeting\\, lunch\\;'));
assert(file.split('\r\n').every(s => Buffer.byteLength(s) <= 75));
assert(!file.includes('VALARM'));
assert.equal(question('Ask', null), 'Ask');
assert.equal(question('Ask', '<a>'), 'Ask\n\nSelected text:\n<a>');
for (const [preset, turns] of [['high', 3], ['gentle', 3], ['standard', 3], ['low', 4], ['firm', 5]]) {
    const detect = practice(preset);
    for (let n = 0; n <= turns + 1; n++) {
        assert.equal(detect(n % 2 * 75, 0, n * 68), n > turns);
        assert.equal(detect.progress, Math.max(0, n - 1) / turns);
    }
}
for (const [preset, span] of [['high', 7], ['gentle', 10], ['standard', 16]]) {
    const detect = practice(preset);
    const turns = [0, 280, 680, 910, 1260];
    let opened = false;
    for (let i = 1; i < turns.length; i++) {
        for (let t = 0; t <= 1; t += 1 / 16) {
            const x = span * (i % 2 ? t : 1 - t);
            opened ||= detect(x, (i + t) * 3, turns[i - 1] + t * (turns[i] - turns[i - 1]));
        }
    }
    assert(opened, preset);
}
for (const scale of [1, 1.25, 2]) {
    const tiny = { scale, pixels: [200 * scale, 120 * scale], point: [75, 120], bounds: [20, 40, 200, 120] };
    const [w, h] = fallbackSize(tiny);
    assert(w * h < 0.8 * 200 * 120);
    assert.deepEqual(previewBounds(tiny).map(Math.round), [20, 70, 150, 90]);
}
for (const radius of [25, 45, 80]) {
    const circle = practice('gentle');
    for (let ms = 0; ms < 1000; ms += 8) {
        const a = 2 * Math.PI * ms / 140;
        assert(!circle(radius * Math.cos(a), radius * Math.sin(a), ms));
        assert.equal(circle.progress, 0);
    }
}
console.log('Crop, placement, practice and calendar tests passed.');
// Aim, overshoot, correct. The strokes shrink, so this is not a shake.
const landing = practice('high');
let at = 0;
for (const [ms, x] of [[0, 0], [200, 600], [330, 540], [450, 556], [560, 549], [660, 556]]) {
    const from = at;
    for (let i = 1; i <= 10; i++) assert(!landing(from + (x - from) * i / 10, 0, ms - 10 * (10 - i)));
    at = x;
}
const desktop = [-1920, -900, 3840, 1980];
const selection = [40, 50, 300, 240];
assert.deepEqual(dragBounds(beginDrag(selection, [40, 50]), [-800, -500], desktop), [-760, -450, 1100, 740]);
assert.deepEqual(dragBounds(beginDrag(selection, [40, 130]), [-2200, 50], desktop), [-1920, 50, 2260, 240]);
const loop = beginDrag(selection, [400, 200]);
for (const delta of [[-400, -450], [-800, 0], [-400, 450]]) dragBounds(loop, delta, desktop);
assert.deepEqual(dragBounds(loop, [0, 0], desktop), [-400, -250, 800, 900]);
for (const hz of [60, 75, 120, 144, 1000]) {
    const ellipse = practice('standard');
    for (let i = 0; i < hz * 2; i++) {
        const ms = i * 1000 / hz;
        const a = 2 * Math.PI * ms / 300;
        assert(!ellipse(Math.round(80 * Math.cos(a)), Math.round(20 * Math.sin(a)), ms));
    }
}

// The cursor says what a press there would do.
const cursorAt = point => cursorFor(grip(selection, point));
const [left, top, right, bottom] = [40, 50, 340, 290];
for (const away of [-12, 0, 12]) {
    assert.equal(cursorAt([left + away, 170]), 'ew-resize');
    assert.equal(cursorAt([right + away, 170]), 'ew-resize');
    assert.equal(cursorAt([190, top + away]), 'ns-resize');
    assert.equal(cursorAt([190, bottom + away]), 'ns-resize');
    for (const other of [-12, 0, 12]) {
        assert.equal(cursorAt([left + away, top + other]), 'nwse-resize');
        assert.equal(cursorAt([right + away, top + other]), 'nesw-resize');
        assert.equal(cursorAt([left + away, bottom + other]), 'nesw-resize');
        assert.equal(cursorAt([right + away, bottom + other]), 'nwse-resize');
    }
}
assert.equal(cursorAt([190, 170]), 'all-scroll');
for (const point of [[10, 170], [370, 170], [190, 20], [190, 320], [15, 25]]) assert.equal(cursorAt(point), null);
// The smallest selection can still be moved and resized on every side.
assert.equal(cursorFor(grip([100, 100, 24, 24], [112, 112])), 'all-scroll');
assert.equal(cursorFor(grip([100, 100, 24, 24], [103, 121])), 'nesw-resize');
// A selection can reach over the left and upper screens.
assert.equal(cursorFor(grip([-900, -400, 1200, 700], [-905, -392])), 'nwse-resize');
for (const point of [[40, 170], [340, 290], [190, 170], [10, 10]]) {
    const { edges, outside } = beginDrag(selection, point);
    assert.equal(outside ? null : cursorFor(edges), cursorAt(point));
}

{
    // Only the screens that show the old or the new selection repaint.
    const left = [0, 0, 1920, 1080], right = [1920, 0, 2560, 1440];
    const box = [1700, 300, 200, 100];
    assert(touches(left, [box]));
    assert(!touches(right, [box]));
    // The handles reach a little past the edge of the box.
    assert(!touches(right, [box], 16));
    assert(touches(right, [[1700, 300, 205, 100]], 16));
    // A box that moved across the seam repaints both screens, the old one too.
    assert(touches(left, [box, [2000, 300, 200, 100]]));
    assert(touches(right, [box, [2000, 300, 200, 100]]));
    assert(!touches(right, [null, box]));
    assert(!touches(right, []));
}

// A circle's box is the first selection, exactly, also on a scaled screen
// beside another one.
{
    const meta = { point: [700, 420], bounds: [-1920, 0], scale: 1.5, pixels: [5760, 1620],
        target: [3330, 420, 600, 330] };
    const [x, y, w, h] = circleBounds(meta);
    assert.deepEqual([x, y, w, h], [300, 280, 400, 220]);
    const size = [w, h];
    const offset = size.map((v, i) => [x, y][i] + v / 2 - meta.point[i]);
    assert.deepEqual(area(meta, size, offset), [[3330, 600], [420, 330]]);
}

// The receipt closes the sheet after RECEIPT_MS. Hover pauses the countdown.
{
    let clock = 0;
    const timer = countdown(RECEIPT_MS, () => clock);
    assert.equal(timer.fraction(), 1);
    clock = 1000;
    assert.equal(timer.left(), 2000);
    timer.pause();
    clock = 60000;
    assert.equal(timer.left(), 2000, 'a paused countdown holds');
    assert(timer.paused);
    timer.pause();
    assert.equal(timer.left(), 2000, 'pausing twice changes nothing');
    timer.resume();
    clock = 61500;
    assert.equal(timer.left(), 500);
    assert.equal(timer.fraction(), 500 / RECEIPT_MS);
    clock = 70000;
    assert.equal(timer.left(), 0);
    assert.equal(timer.fraction(), 0);
    assert(RECEIPT_MS >= 2000 && RECEIPT_MS <= 4000);
}
// Only an accepted message closes by itself. A failure or an unknown result stays.
assert(closesAlone({ state: 'accepted', delivery: 'queued' }));
assert(closesAlone({ state: 'accepted' }));
for (const result of [{ state: 'failed' }, { state: 'unknown' }, { state: 'failed', offline: true }, { state: 'changed' }, null])
    assert(!closesAlone(result));
{
    // A drag takes the panel along on its side until there is no room left.
    const size = [440, 460], screen = [1896, 1056], at = [700, 400];
    const sides = [];
    let side = null;
    const go = x => {
        const next = beside(at, screen, size, [x, 300, 400, 250], side);
        if (next.side !== side) sides.push([side = next.side, x]);
    };
    for (let x = 400; x < 1400; x += 5) go(x);
    for (let x = 1400; x > 450; x -= 5) go(x);
    for (let x = 450; x > 0; x -= 5) go(x);
    assert.deepEqual(sides, [['right', 400], ['left', 1040], ['right', 455]]);
    // A trembling hand at the limit changes the side once.
    side = null;
    sides.length = 0;
    for (let i = 0; i < 50; i++) go(1038 + 4 * (i % 2));
    assert.equal(sides.length, 2);
    assert.equal(beside(at, screen, size, [0, 0, 1896, 1056]).side, 'over');
}
{
    // With a drag the panel sticks to the selection. A new side is a smooth way.
    const way = glide([100, 50], 0);
    for (let n = 1; n <= 50; n++) {
        way.to([100 + 6 * n, 50], true, 8 * n);
        assert.deepEqual(way.at(8 * n), [100 + 6 * n, 50]);
        assert(way.still);
    }
    way.to([1100, 50], false, 400);
    let last = way.at(400)[0], step = 0, most = 0, ms = 400;
    assert.equal(last, 400);
    for (; !way.still; ms += 8) {
        const now = way.at(ms)[0];
        assert(now >= last && now - last < 45 && Math.abs(now - last - step) < 20);
        step = now - last;
        most = Math.max(most, step);
        last = now;
    }
    assert(last === 1100 && most > 15 && ms - 400 > 300 && ms - 400 < 800);
    // Frames of any length lead to the same place, also over a turn in between.
    const [a, b] = [0, 1].map(() => glide([0, 0], 0));
    for (const g of [a, b]) g.to([500, 200], false, 0);
    for (let t = 1; t <= 100; t++) a.at(t);
    assert.deepEqual(a.at(100), b.at(100));
    const before = a.at(100);
    a.to([0, 0], false, 100);
    assert.deepEqual(a.at(100), before);
    a.rest();
    assert.deepEqual(a.at(101), [0, 0]);
}
