// When the pictures of a new style show (swap.js has no gi imports).
// Run: node desktop/workspace-wallpaper/tests/swap.test.js
import assert from 'node:assert/strict';

import { HOLD_MS, swapTogether, windowSwap } from '../swap.js';

let clock = 0;
const now = () => clock;
const settle = () => new Promise(done => setImmediate(done));

// A screen that shows workspace 0 in the light style.
const screen = () => ({
    current: 'light 0', style: 'light', workspace: 0, closed: false, log: [],
    due() { return `${this.style} ${this.workspace}`; },
    look() { this.log.push(`look ${this.style}`); },
    show(key, next) { this.current = key; this.log.push(`show ${next}`); },
    drop(next) { if (next) this.log.push(`drop ${next}`); },
});
const change = (screens, style, ms, fade, hold) => swapTogether(screens, s => {
    if (s.broken) throw new Error('no picture');
    if (s === screens[0]) clock += ms;
    s.style = style;
    const key = s.due();
    return windowSwap(s, key, key === s.current ? null : `picture ${key}`);
}, now, fade, hold);
// A Core that answers when the test says so.
const core = () => {
    const c = { asked: 0 };
    c.fade = () => new Promise(done => {
        c.asked++;
        c.answer = done;
    });
    return c;
};

{
    // Fast enough for the fade that runs: at once, and no second fade.
    const [a, b, c] = [screen(), screen(), core()];
    change([a, b], 'dark', HOLD_MS - 1, c.fade);
    assert.equal(c.asked, 0);
    for (const s of [a, b]) assert.deepEqual(s.log, ['look dark', 'show picture dark 0']);
}
{
    // Another wallpaper, and no fade runs yet: it asks for one, however fast it loads.
    const [a, b, c] = [screen(), screen(), core()];
    change([a, b], 'red', 0, c.fade, 0);
    await settle();
    assert.equal(c.asked, 1);
    assert.deepEqual([a.log, b.log], [[], []]);
    c.answer();
    await settle();
    for (const s of [a, b]) assert.deepEqual(s.log, ['look red', 'show picture red 0']);
}
{
    // Slow: nothing changes on any screen until the Core has its copies.
    const [a, b, c] = [screen(), screen(), core()];
    change([a, b], 'dark', HOLD_MS, c.fade);
    await settle();
    assert.equal(c.asked, 1);
    assert.deepEqual([a.log, b.log], [[], []]);
    c.answer();
    await settle();
    for (const s of [a, b]) assert.deepEqual(s.log, ['look dark', 'show picture dark 0']);
}
{
    // Dark and back to light before the answer: the light picture never left.
    const [s, first, second] = [screen(), core(), core()];
    change([s], 'dark', 600, first.fade);
    change([s], 'light', 0, second.fade);
    first.answer();
    await settle();
    assert.equal(s.current, 'light 0');
    assert.deepEqual(s.log, ['look light', 'drop picture dark 0']);
}
{
    // Another workspace before the answer showed its own picture already.
    const [s, c] = [screen(), core()];
    change([s], 'dark', 600, c.fade);
    s.workspace = 1;
    s.show(s.due(), 'picture dark 1');
    c.answer();
    await settle();
    assert.equal(s.current, 'dark 1');
    assert.deepEqual(s.log, ['show picture dark 1', 'look dark', 'drop picture dark 0']);
}
{
    // The window went away while the Core was asked: nothing touches it.
    const [s, c] = [screen(), core()];
    change([s], 'dark', 600, c.fade);
    s.closed = true;
    c.answer();
    await settle();
    assert.deepEqual(s.log, ['drop picture dark 0']);
}
{
    // One screen fails: the picture made for the other one goes, with its timer.
    const [a, b, c] = [screen(), screen(), core()];
    b.broken = true;
    assert.throws(() => change([a, b], 'dark', 600, c.fade), /no picture/);
    assert.equal(c.asked, 0);
    assert.deepEqual(a.log, ['drop picture dark 0']);
}
{
    // One picture for both styles stays, and only the color behind it changes.
    const s = screen();
    s.due = () => 'one';
    s.current = 'one';
    change([s], 'dark', 0, core().fade);
    assert.deepEqual(s.log, ['look dark']);
}
console.log('swap.test.js: all passed');
