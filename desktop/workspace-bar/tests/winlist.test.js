// Headless checks for the Windows1 helpers the dock-like extensions share
// (winlist.js, no gi imports).
// Run: node desktop/workspace-bar/tests/winlist.test.js
import assert from 'node:assert/strict';

import {
    fullScreenEntry,
    idKey,
    indicatorKey,
    inTaskbar,
    makeLru,
    makeRefresher,
    planKeyed,
    runningByApp,
    sameRunning,
    taskbarClick,
    taskbarEntries,
} from '../winlist.js';

// A fake main loop: schedule() queues, turn() runs what is queued.
function fakeLoop() {
    const queue = [];
    return {
        schedule: (fn) => queue.push(fn),
        turn: () => {
            const now = queue.splice(0);
            for (const fn of now) fn();
        },
        get pending() {
            return queue.length;
        },
    };
}

// --- makeRefresher -----------------------------------------------------------------------

{
    // A burst of signals in one turn: one read.
    const loop = fakeLoop();
    let reads = 0;
    const r = makeRefresher({ schedule: loop.schedule, fetch: (done) => { reads += 1; done(); } });
    for (let i = 0; i < 50; i++) r.request();
    assert.equal(loop.pending, 1);
    loop.turn();
    assert.equal(reads, 1);
    assert.equal(loop.pending, 0);
}
{
    // Signals while a read is out: exactly one more read after it, never two at once.
    const loop = fakeLoop();
    let reads = 0;
    let inFlight = 0;
    let finish = null;
    const r = makeRefresher({
        schedule: loop.schedule,
        fetch: (done) => {
            reads += 1;
            inFlight += 1;
            assert.equal(inFlight, 1);
            finish = () => { inFlight -= 1; done(); };
        },
    });
    r.request();
    loop.turn();
    assert.equal(reads, 1);
    for (let i = 0; i < 10; i++) r.request();
    assert.equal(loop.pending, 0); // nothing scheduled while the read is out
    finish();
    assert.equal(loop.pending, 1);
    loop.turn();
    assert.equal(reads, 2);
    finish();
    assert.equal(loop.pending, 0); // nothing new came in: rest
}
{
    // done() twice (a buggy caller) does not schedule twice; dispose stops everything.
    const loop = fakeLoop();
    let reads = 0;
    let doneFn = null;
    const r = makeRefresher({ schedule: loop.schedule, fetch: (done) => { reads += 1; doneFn = done; } });
    r.request();
    loop.turn();
    r.request();
    doneFn();
    doneFn();
    assert.equal(loop.pending, 1);
    r.dispose();
    loop.turn();
    assert.equal(reads, 1);
    r.request();
    assert.equal(loop.pending, 0);
}
{
    // A fetch that throws still frees the refresher for the next request.
    const loop = fakeLoop();
    let reads = 0;
    const r = makeRefresher({ schedule: loop.schedule, fetch: () => { reads += 1; throw new Error('bus gone'); } });
    r.request();
    assert.throws(() => loop.turn(), /bus gone/);
    r.request();
    assert.equal(loop.pending, 1);
    assert.throws(() => loop.turn(), /bus gone/);
    assert.equal(reads, 2);
}

// --- planKeyed ---------------------------------------------------------------------------

{
    assert.deepEqual(planKeyed([], ['a', 'b']), { remove: [], add: ['a', 'b'], reordered: true });
    assert.deepEqual(planKeyed(['a', 'b'], ['a', 'b']), { remove: [], add: [], reordered: false });
    assert.deepEqual(planKeyed(['a', 'b', 'c'], ['a', 'c']), { remove: ['b'], add: [], reordered: false });
    assert.deepEqual(planKeyed(['a', 'b'], ['b', 'a']), { remove: [], add: [], reordered: true });
    assert.deepEqual(planKeyed(['a', 'b'], ['a', 'b', 'c']), { remove: [], add: ['c'], reordered: true });
}

// --- taskbarEntries ----------------------------------------------------------------------

const W = (id, app_id, extra = {}) => ({ id, app_id, title: `t${id}`, focused: false, minimized: false, ...extra });
{
    const wins = [W(1, 'org.gnome.Nautilus'), W(2, 'firefox', { focused: true }), W(3, 'Firefox.desktop')];
    const flat = taskbarEntries(wins);
    assert.deepEqual(flat.map((e) => e.key), ['win:1', 'win:2', 'win:3']);
    assert.deepEqual(flat[1].wins.map((w) => w.id), [2]);
    const grouped = taskbarEntries(wins, { group: true });
    assert.deepEqual(grouped.map((e) => e.key), ['app:org.gnome.nautilus', 'app:firefox']);
    assert.equal(grouped[1].wins.length, 2);
    assert.equal(grouped[1].focused, true);
    // Windows with no app_id never group with each other.
    const anon = taskbarEntries([W(4, ''), W(5, '')], { group: true });
    assert.deepEqual(anon.map((e) => e.key), ['app:win:4', 'app:win:5']);
    // Pinned apps are the dock's; reverse flips the order.
    const rest = taskbarEntries(wins, { pinned: new Set(['firefox']), reverse: true });
    assert.deepEqual(rest.map((e) => e.key), ['win:1']);
    assert.deepEqual(taskbarEntries(wins, { reverse: true }).map((e) => e.id), [3, 2, 1]);
    // The input is not touched.
    assert.equal(wins[0].key, undefined);
}

// --- runningByApp / sameRunning / indicatorKey ---------------------------------------------

{
    const a = runningByApp([W(1, 'Firefox'), W(2, 'firefox.desktop', { focused: true }), W(3, '')]);
    assert.deepEqual([...a.keys()], ['firefox']);
    assert.deepEqual(a.get('firefox'), { count: 2, focused: true, ids: [1, 2], titles: ['t1', 't2'], focusedId: 2 });
    const same = runningByApp([W(1, 'Firefox'), W(2, 'firefox.desktop', { focused: true }), W(3, '')]);
    assert.ok(sameRunning(a, same));
    assert.equal(indicatorKey(a), indicatorKey(same));
    // A title change is a change for the hover list, not for the indicators.
    const retitled = runningByApp([W(1, 'Firefox', { title: 'new' }), W(2, 'firefox', { focused: true })]);
    assert.ok(!sameRunning(a, retitled));
    assert.equal(indicatorKey(a), indicatorKey(retitled));
    // Focus moving between two windows of the app matters to click cycling, but
    // the indicator still shows a focused app with two windows.
    const refocused = runningByApp([W(1, 'Firefox', { focused: true }), W(2, 'firefox')]);
    assert.ok(!sameRunning(a, refocused));
    assert.equal(indicatorKey(a), indicatorKey(refocused));
    // A window closing, or the app losing focus, redraws.
    assert.notEqual(indicatorKey(a), indicatorKey(runningByApp([W(1, 'Firefox')])));
    assert.notEqual(indicatorKey(a), indicatorKey(runningByApp([W(1, 'Firefox'), W(2, 'firefox')])));
    assert.ok(!sameRunning(a, new Map()));
}

// --- makeLru ----------------------------------------------------------------------------

{
    const lru = makeLru(2);
    let computed = 0;
    const get = (k) => lru.get(k, () => { computed += 1; return k === 'missing' ? null : k.toUpperCase(); });
    assert.equal(get('a'), 'A');
    assert.equal(get('a'), 'A');
    assert.equal(computed, 1);
    // A miss is cached as well.
    assert.equal(get('missing'), null);
    assert.equal(get('missing'), null);
    assert.equal(computed, 2);
    // 'a' was used before 'missing', so it is the one evicted.
    get('b');
    assert.equal(lru.size, 2);
    get('a');
    assert.equal(computed, 4);
    // set() replaces and counts as a use.
    lru.set('a', 'A2');
    assert.equal(get('a'), 'A2');
    assert.equal(lru.size, 2);
    lru.clear();
    assert.equal(lru.size, 0);
}

assert.equal(idKey('Org.Gnome.Nautilus.desktop'), 'org.gnome.nautilus');
assert.equal(idKey(undefined), '');

// --- fullScreenEntry ---------------------------------------------------------------

assert.deepEqual(fullScreenEntry(['floating']),
    { label: 'Full screen', state: 'compositor-fullscreen', value: true });
assert.deepEqual(fullScreenEntry(undefined),
    { label: 'Full screen', state: 'compositor-fullscreen', value: true });
// The compositor's own kind reports both names; either kind leaves the same way.
assert.deepEqual(fullScreenEntry(['fullscreen', 'compositor-fullscreen', 'tiled']),
    { label: 'Leave full screen', state: 'fullscreen', value: false });
assert.deepEqual(fullScreenEntry(['fullscreen']),
    { label: 'Leave full screen', state: 'fullscreen', value: false });

// The file picker belongs to the app under it. Minimised it needs a button to come back.
assert.equal(inTaskbar([]), true);
assert.equal(inTaskbar(['floating']), true);
assert.equal(inTaskbar(['floating', 'dialog']), false);
assert.equal(inTaskbar(['floating', 'dialog', 'minimized']), true);

// A click on a taskbar button.
{
    const one = (extra = {}) => taskbarEntries([{ id: 7, app_id: 'a', ...extra }])[0];
    assert.deepEqual(taskbarClick(one()), { id: 7, minimize: false });
    assert.deepEqual(taskbarClick(one({ focused: true })), { id: 7, minimize: false }, 'icons never minimise');
    assert.deepEqual(taskbarClick(one({ focused: true }), { minimize: true }), { id: 7, minimize: true });
    assert.deepEqual(taskbarClick(one(), { minimize: true }), { id: 7, minimize: false });
    assert.deepEqual(taskbarClick(one({ minimized: true }), { minimize: true }), { id: 7, minimize: false });
    // The press took the focus away before the click arrived, and the other way round.
    assert.deepEqual(taskbarClick(one(), { focused: 7, minimize: true }), { id: 7, minimize: true });
    assert.deepEqual(taskbarClick(one({ focused: true }), { focused: 0, minimize: true }), { id: 7, minimize: false });
    // A window that was minimised by something else since the press comes back.
    assert.deepEqual(taskbarClick(one({ minimized: true }), { focused: 7, minimize: true }), { id: 7, minimize: false });

    const group = (...wins) => taskbarEntries(wins.map((w) => ({ app_id: 'a', ...w })), { group: true })[0];
    assert.deepEqual(taskbarClick(group({ id: 1 }, { id: 2, focused: true }, { id: 3 }), { minimize: true }),
        { id: 3, minimize: false }, 'a group goes through its windows');
    assert.deepEqual(taskbarClick(group({ id: 1 }, { id: 2 }, { id: 3 }), { focused: 3, minimize: true }),
        { id: 1, minimize: false }, 'also when the press took the focus');
    assert.deepEqual(taskbarClick(group({ id: 1, minimized: true }, { id: 2 })), { id: 2, minimize: false });
    assert.deepEqual(taskbarClick(group({ id: 1, minimized: true }, { id: 2, minimized: true })), { id: 1, minimize: false });
}

console.log('winlist.test.js: ok');
