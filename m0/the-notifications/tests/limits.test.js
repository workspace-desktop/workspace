// Headless checks of limits.js: text caps, the tag strip, action parsing, id
// allocation and the per-sender rate limit. No GTK and no bus.
//   dbus-run-session -- gjs -m m0/the-notifications/tests/limits.test.js
import GLib from 'gi://GLib';
import {
    MAX_ACTIONS, MAX_ACTION_KEY, MAX_ACTION_LABEL, MAX_ACTION_PAIRS_EXAMINED, MAX_BODY, MAX_ICON,
    clampText, stripTags, iconText, parseActions, IdAllocator, SenderRateLimiter, TokenBucket,
    QuietTracker, chooseDisplay,
} from '../limits.js';

let failed = 0;
function check(name, cond) {
    if (cond) print(`ok   ${name}`);
    else { print(`FAIL ${name}`); failed += 1; }
}

// ---- clampText
check('short text is unchanged', clampText('hello', 10) === 'hello');
check('long text is cut', clampText('a'.repeat(50), 10) === 'a'.repeat(10));
check('a non-string becomes empty', clampText(42, 10) === '' && clampText(null, 10) === '');
// U+1F600 is the pair d83d de00; a cut between the halves drops the high half.
const emoji = '\u{1F600}';
const cut = clampText(`abc${emoji}`, 4);
check('a cut never splits a surrogate pair', cut === 'abc');
check('a whole pair at the end is kept', clampText(`abc${emoji}`, 5) === `abc${emoji}`);
const hi = cut.charCodeAt(cut.length - 1);
check('no lone high surrogate at the end', !(hi >= 0xd800 && hi <= 0xdbff));

// ---- stripTags
check('tags are removed', stripTags('<b>bold</b> and <i>it</i>') === 'bold and it');
check('an unterminated < is kept as text', stripTags('a < b') === 'a < b');
check('text after a lone < is kept', stripTags('<b>x</b> 1 < 2 and more') === 'x 1 < 2 and more');
check('the result is capped', stripTags('x'.repeat(5000)).length === MAX_BODY);
check('a non-string body becomes empty', stripTags(undefined) === '');
// The old regex took quadratic time on this; the scan must stay linear.
const t0 = GLib.get_monotonic_time();
const hostile = '<'.repeat(4 * 1024 * 1024);
const out = stripTags(hostile);
const ms = (GLib.get_monotonic_time() - t0) / 1000;
check(`4 MiB of unterminated < is fast (${ms.toFixed(1)} ms)`, ms < 500);
check('unterminated < output is capped', out.length <= MAX_BODY);
check('an unclosed < before the end is kept', stripTags('<'.repeat(5000)).length === MAX_BODY);
const longTag = `visible <a href="${'x'.repeat(20000)}">link</a>`;
check('a tag cut by the working limit is not shown', stripTags(longTag) === 'visible ');
// '<ab>' divides the 16 KiB working length, so no half tag is left at the cut.
const many = '<ab>'.repeat(1024 * 1024);
check('a body made only of tags strips to empty', stripTags(many) === '');
check('the cut after the strip keeps pairs whole',
    !/[\ud800-\udbff]$/.test(stripTags(`${'x'.repeat(MAX_BODY - 1)}${emoji}`)));

// ---- iconText
check('an icon name is kept', iconText('firefox') === 'firefox');
check('an over-long path is dropped, not cut', iconText(`/${'a'.repeat(MAX_ICON)}`) === '');
check('a non-string icon is dropped', iconText(['x']) === '');

// ---- parseActions
const acts = parseActions(['default', 'Open', 'reply', 'Reply']);
check('pairs parse', acts.length === 2 && acts[1].key === 'reply' && acts[1].label === 'Reply');
const lots = [];
for (let i = 0; i < 1000; i++) lots.push(`k${i}`, `label ${i}`);
check('the action count is capped', parseActions(lots).length === MAX_ACTIONS);
check('a long label is cut', parseActions(['k', 'L'.repeat(500)])[0].label.length === MAX_ACTION_LABEL);
check('a long key drops the action',
    parseActions(['k'.repeat(MAX_ACTION_KEY + 1), 'x', 'ok', 'OK']).map((a) => a.key).join() === 'ok');
check('an odd trailing key is ignored', parseActions(['a', 'A', 'b']).length === 1);
check('a non-array is no actions', parseActions('x').length === 0);
const junk = [];
for (let i = 0; i < MAX_ACTION_PAIRS_EXAMINED; i++) junk.push('', 'empty key');
junk.push('late', 'Late');
check('pairs past the examined limit are not looked at', parseActions(junk).length === 0);

// ---- IdAllocator
const live = new Set();
const ids = new IdAllocator();
check('ids start at 1', ids.allocate((id) => live.has(id)) === 1);
const wrap = new IdAllocator(0xfffffffe);
check('allocates the top ids', wrap.allocate(() => false) === 0xfffffffe && wrap.allocate(() => false) === 0xffffffff);
check('wraps to 1, never 0', wrap.allocate(() => false) === 1);
const busy = new Set([0xffffffff, 1, 2]);
const skip = new IdAllocator(0xffffffff);
check('skips ids in use across the wrap', skip.allocate((id) => busy.has(id)) === 3);
check('a start of 0 is moved to 1', new IdAllocator(0).allocate(() => false) === 1);

// ---- SenderRateLimiter
let now = 0;
const rl = new SenderRateLimiter({ burst: 3, perSecond: 1, maxSenders: 4, now: () => now });
check('a burst is allowed', rl.take(':1.1') && rl.take(':1.1') && rl.take(':1.1'));
check('past the burst is refused', !rl.take(':1.1'));
check('another sender has its own bucket', rl.take(':1.2'));
now += 1000;
check('one token back after a second', rl.take(':1.1') && !rl.take(':1.1'));
for (let i = 0; i < 100; i++) rl.take(`:2.${i}`);
check('the sender map stays bounded', rl.buckets.size <= 4);

// ---- TokenBucket
let tnow = 0;
const tb = new TokenBucket({ burst: 2, perSecond: 2, now: () => tnow });
check('the session bucket allows its burst', tb.take() && tb.take() && !tb.take());
tnow += 500;
check('the session bucket refills', tb.take() && !tb.take());

// ---- QuietTracker
let qnow = 0;
const qt = new QuietTracker({ quietMs: 1000, max: 2, now: () => qnow });
check('a new app is quiet', qt.wasQuiet('a'));
check('an app that just posted is not', !qt.wasQuiet('a'));
qnow += 1000;
check('an app is quiet again after the window', qt.wasQuiet('a'));
qt.wasQuiet('b');
qt.wasQuiet('c');
check('the tracker stays bounded', qt.last.size === 2 && !qt.last.has('a'));

// ---- chooseDisplay
const empty = () => ({ take: () => false });
const full = () => ({ take: () => true });
const base = { dnd: false, critical: false, sandboxed: false, onScreen: false, quiet: false };
check('within the display budget: full', chooseDisplay(base, full(), empty()) === 'full');
check('budget spent, busy app: not shown', chooseDisplay(base, empty(), full()) === 'none');
check('budget spent, quiet app: full from the quiet budget',
    chooseDisplay({ ...base, quiet: true }, empty(), full()) === 'full');
check('both budgets spent, quiet app: not shown',
    chooseDisplay({ ...base, quiet: true }, empty(), empty()) === 'none');
check('budgets spent, critical: full', chooseDisplay({ ...base, critical: true }, empty(), empty()) === 'full');
check('budgets spent, sandboxed: full', chooseDisplay({ ...base, sandboxed: true }, empty(), empty()) === 'full');
let hostSpent = 0;
chooseDisplay({ ...base, sandboxed: true }, { take: () => { hostSpent += 1; return true; } }, empty());
check('a sandboxed app spends no host display token', hostSpent === 0);
check('DND holds back a sandboxed one', chooseDisplay({ ...base, dnd: true, sandboxed: true }, full(), full()) === 'none');
check('budgets spent, update on screen: plain', chooseDisplay({ ...base, onScreen: true }, empty(), empty()) === 'plain');
check('DND holds back a normal one', chooseDisplay({ ...base, dnd: true }, full(), full()) === 'none');
check('DND lets a critical one through in full', chooseDisplay({ ...base, dnd: true, critical: true }, empty(), empty()) === 'full');
let spent = 0;
chooseDisplay({ ...base, dnd: true }, { take: () => { spent += 1; return true; } }, empty());
check('DND spends no display token', spent === 0);

if (failed) {
    print(`limits.test.js: ${failed} failed`);
    imports.system.exit(1);
}
print('limits.test.js: all passed');
