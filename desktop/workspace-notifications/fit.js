// How many normal toasts fit on screen. No GTK, so the tests can load this
// file headless.
//
// The normal toasts stack in the order they arrived, and the ones on screen
// are always the first few of that order: a toast that does not fit waits,
// and every toast after it waits too, so none jumps the queue.

// The number of normal toasts to show, from the front of `heights`.
//
// - `heights`: each normal toast's height in stacking order, in logical px.
// - `free`: the height the normal stack may take, or null while it is not
//   known yet (the probe surface has not been sized).
// - `spacing`: the gap between two toasts.
// - `keepOne`: true when no other toast is on screen. The first toast then
//   shows even when it alone is taller than `free`, so there is always
//   something to read.
// - `shownNow`: how many are on screen now. Kept as it is while `free` is not
//   known, apart from the one `keepOne` asks for.
export function normalToastsToShow(heights, free, spacing, keepOne, shownNow) {
    const total = heights.length;
    if (typeof free !== 'number' || !Number.isFinite(free)) {
        return Math.min(total, Math.max(shownNow, keepOne ? 1 : 0));
    }
    let used = 0;
    let count = 0;
    for (const h of heights) {
        const next = count === 0 ? h : used + spacing + h;
        if (next > free && !(count === 0 && keepOne)) break;
        used = next;
        count += 1;
    }
    return count;
}
