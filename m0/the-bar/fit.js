// The thickness a bar reports to its items, so a dock with many windows shrinks
// its icons instead of running off the screen. No gi imports.

/** Docks stay readable and clickable down to this thickness in px. */
export const FIT_MIN = 32;
/** What dock items assume when the bar has no thickness of its own (size 0). */
export const NATURAL_SIZE = 48;
const STEP = 4;
const APART = 8; // px kept free towards a bar on the next edge

/**
 * Length in px a bar may take along its edge.
 *
 * @param screen length of the screen along that edge
 * @param bar { edge, margin } of the bar itself
 * @param others [{ edge, size, margin }] of the other bars on the same screen
 */
export function roomFor(screen, bar, others = []) {
    const vertical = bar.edge === 'left' || bar.edge === 'right';
    const sides = vertical ? ['top', 'bottom'] : ['left', 'right'];
    let room = screen;
    for (const side of sides) {
        let taken = 0;
        for (const o of others) if (o.edge === side) taken += (o.margin?.[side] || 0) + (o.size || 0);
        room -= taken + Math.max(bar.margin?.[side] || 0, taken ? APART : 0);
    }
    return Math.max(0, room);
}

/**
 * The thickest size up to `full` whose items fit in `room`. `apply(size)` lays the
 * items out and `length()` then measures them. Starts at `size`, the one in use,
 * so a bar that already fits is measured once and not laid out again.
 */
export function fitSize({ full, size, room, apply, length }) {
    const min = Math.min(full, FIT_MIN);
    let now = size;
    if (length() > room) {
        while (now > min && length() > room) apply(now = Math.max(min, now - STEP));
        return now;
    }
    while (now < full) {
        const next = Math.min(full, now + STEP);
        apply(next);
        if (length() > room) {
            apply(now);
            break;
        }
        now = next;
    }
    return now;
}
