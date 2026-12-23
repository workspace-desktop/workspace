// When a countdown that ended may run its widget. Plain functions, so the tests
// can play many minutes in a moment.

/** A widget runs for an ended countdown at most once in this time. */
const END_GAP = 60000;

const key = (e) => `${e.name}@${e.to}`;

/**
 * `ends` are the countdowns of the shown tree, [{ to, name }]. `at` is when that
 * tree was made, `fired` the keys that already ran, `lastEnd` when the last such
 * run started. Returns { fire, ended, wake }: the countdown to run for now or
 * null, every ended one (they share that run), and the milliseconds until
 * something here is due again, 0 when that is now.
 */
export function endsDue(ends, { at, now, fired, lastEnd = -Infinity }) {
    const pending = ends.filter((e) => e.to > at && !fired.has(key(e)));
    const ended = pending.filter((e) => e.to <= now + 50);
    let wake = Infinity;
    for (const e of pending) if (e.to > now + 50) wake = Math.min(wake, e.to - now);
    if (ended.length === 0) return { fire: null, ended, wake };
    const open = lastEnd + END_GAP;
    if (now + 50 >= open) return { fire: ended[0], ended, wake: 0 };
    return { fire: null, ended, wake: Math.min(wake, open - now) };
}

export const endKey = key;

/**
 * Whether the host needs to subscribe to window/lock/blanking changes.
 * Only needed when a visible card has a live ticking clock/countdown (so covering
 * it stops the 1s timer), or when a hidden card has a pending refresh, clock, or
 * countdown waiting to catch up once uncovered.
 */
export function needsSight(desks, anyLiveTick) {
    if (anyLiveTick) return true;
    for (const d of desks) {
        if (!d.spot || !d.hidden) continue;
        if (d.hasTicks) return true;
        if (d.ready && (d.due || d.hasEnds)) return true;
    }
    return false;
}
