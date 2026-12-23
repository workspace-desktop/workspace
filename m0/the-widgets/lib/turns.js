// How many sandboxes run at once in the host, for widget runs and pictures
// together. lib/budget.js adds up what they may hold:
//   - at most three at once,
//   - refreshes and pictures take at most two of them, so one place is always
//     there for a click, which then never waits behind slow refreshes,
//   - at most one of them decodes a picture, the largest sandbox.
// A click that waits goes first. The others go in the order they came, but one
// that cannot go yet does not hold up one behind it that can.

const AT_ONCE = 3;
const NOT_CLICKS = 2;
const PICTURES = 1;

const busy = { all: 0, notClicks: 0, pictures: 0 };
const waiting = [];

const fits = (kind) => busy.all < AT_ONCE
    && (kind === 'click' || busy.notClicks < NOT_CLICKS)
    && (kind !== 'picture' || busy.pictures < PICTURES);

function change(kind, by) {
    busy.all += by;
    if (kind !== 'click') busy.notClicks += by;
    if (kind === 'picture') busy.pictures += by;
}

function wake() {
    for (;;) {
        const clicks = waiting.filter((w) => w.kind === 'click');
        const next = [...clicks, ...waiting.filter((w) => w.kind !== 'click')].find((w) => fits(w.kind));
        if (!next) return;
        waiting.splice(waiting.indexOf(next), 1);
        // The place is taken before the waiter wakes, so nobody can take it first.
        change(next.kind, 1);
        next.go();
    }
}

/**
 * Runs `job()` once a place for `kind` is free: 'click', 'refresh' (every run
 * that is not a click) or 'picture'. Resolves or rejects as the job does.
 */
export async function inPlace(kind, job) {
    if (fits(kind) && waiting.length === 0) change(kind, 1);
    else {
        await new Promise((go) => {
            waiting.push({ kind, go });
            wake();
        });
    }
    try {
        return await job();
    } finally {
        change(kind, -1);
        wake();
    }
}

/** For the tests: how many places are taken now, by kind. */
export const sandboxesBusy = () => ({ ...busy });
