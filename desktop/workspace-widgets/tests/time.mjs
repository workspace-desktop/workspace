// Clocks, countdowns and rings that move by themselves: what they show and when
// they need the next wakeup.
//   bash desktop/workspace-widgets/tests/run.sh
import { countdownText, nextTick, share } from '../lib/draw.js';
import { checkTree } from '../lib/tree.js';
import { endKey, endsDue, needsSight } from '../lib/timing.js';
import { is, report } from './check.js';

const T = Date.UTC(2027, 0, 4, 9, 0, 0);
const at = (s) => T - s * 1000;

// What a countdown says.
is('minutes by default', countdownText(T, at(25 * 60), null) === '25 min', countdownText(T, at(25 * 60), null));
is('seconds when asked', countdownText(T, at(25 * 60 - 1), null, true) === '24:59', countdownText(T, at(25 * 60 - 1), null, true));
is('hours with seconds', countdownText(T, at(3899), null, true) === '1:04:59', countdownText(T, at(3899), null, true));
is('days stay days', countdownText(T, at(3 * 86400), null, true) === '3 days');
is('the end says done', countdownText(T, T + 5, 'Break') === 'Break');

// How far a ring is.
is('a timed ring starts empty', share({ from: T, to: T + 1000 }, T - 50) === 0);
is('a timed ring is half full halfway', share({ from: T, to: T + 1000 }, T + 500) === 0.5);
is('a timed ring ends full', share({ from: T, to: T + 1000 }, T + 9000) === 1);
is('a value ring still works', share({ value: 3, max: 4 }) === 0.75);

// When the next wakeup is.
const cd = { type: 'countdown', to: T };
is('a countdown wakes each minute', nextTick(cd, at(25 * 60 + 20)) === 20000, nextTick(cd, at(25 * 60 + 20)));
is('and each second in its last minute', nextTick(cd, at(30)) === 1000);
is('a seconds countdown wakes each second', nextTick({ ...cd, seconds: true }, at(25 * 60 + 0.3)) === 300);
is('an ended countdown needs no wakeup', nextTick(cd, T + 1) === null);
const ring = { type: 'ring', from: T - 25 * 60000, to: T, text: '25' };
is('a 25 minute ring steps every 5 seconds', nextTick(ring, ring.from) === 5000, nextTick(ring, ring.from));
is('a long ring steps once a minute at most', nextTick({ ...ring, from: T - 30 * 86400000 }, T - 86400000) <= 60000);
is('a short ring steps once a second at least', nextTick({ ...ring, from: T - 10000 }, T - 10000) === 1000);
is('a ring without text wakes each second with seconds', nextTick({ ...ring, text: undefined, seconds: true }, at(10.25)) === 250);
const bare = { ...ring, text: undefined };
is('a ring without text wakes when its minute changes', nextTick({ ...bare, from: T - 36020000 }, at(24 * 60 + 2)) === 2000);
is('and each second in its last minute', nextTick({ ...bare, from: T - 86400000 }, at(30.4)) === 400);
is('a bar has no text to keep up', nextTick({ ...bare, type: 'progress', from: T - 86400000 }, at(30)) === 30000);
is('an ended ring needs no wakeup', nextTick(ring, T) === null);

// What the tree accepts.
const ok = (node) => checkTree({ describe: 'x', ...node }).tree !== null;
is('a ring with from and to', ok({ type: 'ring', from: '2027-01-04T09:00', to: '2027-01-04T09:25' }));
is('a progress with from and to', ok({ type: 'progress', from: T, to: T + 1 }));
is('a ring needs a value or times', !ok({ type: 'ring' }));
is('to before from is refused', !ok({ type: 'ring', from: T, to: T - 1 }));
is('to alone is refused', !ok({ type: 'progress', to: T }));
is('a countdown with seconds and an event', ok({ type: 'countdown', to: T, seconds: true, event: 'over' }));
is('an event is a plain name', !ok({ type: 'countdown', to: T, event: 'two words' }));

// A widget that answers each countdown run with a new countdown a second ahead
// (review 2, finding 1) runs once a minute at most, not once a second.
const play = (seconds, { hidden = () => false } = {}) => {
    let now = T;
    let at = now;
    let ends = [{ to: now + 1000, name: 'over' }];
    const fired = new Set();
    let lastEnd = -Infinity;
    let runs = 0;
    const end = T + seconds * 1000;
    while (now < end) {
        const d = endsDue(ends, { at, now, fired, lastEnd });
        if (d.fire && !hidden(now)) {
            for (const e of d.ended) fired.add(endKey(e));
            lastEnd = now;
            runs++;
            at = now;
            ends = [{ to: now + 1000, name: 'over' }];
            continue;
        }
        // The host wakes when endsDue says, or on a change on the desktop each second.
        now += Math.min(Number.isFinite(d.wake) ? Math.max(d.wake, 1) : 1000, 1000);
    }
    return runs;
};
is('the countdown loop runs once a minute at most', play(20) === 1 && play(130) === 3, [play(20), play(130)]);
is('a covered card runs no countdown', play(30, { hidden: () => true }) === 0);
is('and catches up once when it shows', play(25, { hidden: (now) => now < T + 20000 }) === 1);
const ended = endsDue([{ to: T - 10, name: 'a' }, { to: T - 5, name: 'b' }], { at: T - 100, now: T, fired: new Set() });
is('countdowns that end together share one run', ended.fire?.name === 'a' && ended.ended.length === 2, ended);
is('an ended countdown is due now', ended.wake === 0, ended);
const soon = endsDue([{ to: T - 10, name: 'a' }], { at: T - 100, now: T, fired: new Set(), lastEnd: T - 20000 });
is('a run too soon waits for the minute', soon.fire === null && soon.wake === 40000, soon);
is('a countdown from before the tree does not run', endsDue([{ to: T - 10, name: 'a' }], { at: T, now: T, fired: new Set() }).fire === null);

// Sight subscription stays off when no live clock/countdown or hidden pending work needs it.
is('visible periodic widgets need no sight watch', !needsSight([{ spot: true, hidden: false, ready: true, due: true, hasTicks: false, hasEnds: false }], false));
is('a visible ticking clock needs sight watch', needsSight([{ spot: true, hidden: false, ready: true, due: false, hasTicks: true, hasEnds: false }], true));
is('a hidden widget with a due refresh needs sight watch', needsSight([{ spot: true, hidden: true, ready: true, due: true, hasTicks: false, hasEnds: false }], false));
is('a hidden static widget with nothing due needs no sight watch', !needsSight([{ spot: true, hidden: true, ready: true, due: false, hasTicks: false, hasEnds: false }], false));

imports.system.exit(report('time'));
