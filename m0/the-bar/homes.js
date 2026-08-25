// Where each configured bar lives, given the monitors that exist RIGHT NOW.
//
// Pure: no gi imports, so it runs under node for tests. The bar process feeds it
// the Gdk monitor list (connector + geometry), the Core's primary connector, and
// the session's answers to "a screen with bars was unplugged — keep which?".
//
// A bar's `output` is one of:
//   'primary'      — the Core's main screen; follows it when the main screen changes.
//   'all'          — one instance per monitor. (CONFIG.md promised this; the bar
//                    used to look for a connector literally named "all" and fall
//                    back to the primary.)
//   '<connector>'  — pinned to that port, e.g. "DP-3".
//
// A pinned bar whose port is gone is an ORPHAN. Rather than vanish, it is placed
// on the biggest screen left — the same rule the compositor uses for windows —
// and marked with `orphanOf`, so the bar process can stack it outermost, start
// the cable-swap grace period, and ask the user which set to keep.

/** Largest monitor by area, or null. Ties go to the earlier one (stable). */
export function largestMonitor(monitors) {
    let best = null;
    for (const m of monitors) {
        const area = (m.width || 0) * (m.height || 0);
        if (!best || area > best.area) best = { m, area };
    }
    return best ? best.m : null;
}

/** A stable key for one bar instance on one screen. */
export function instanceKey(barId, connector) {
    return `${barId}@${connector ?? 'default'}`;
}

/**
 * Resolve every enabled bar to the screen(s) it should be on.
 *
 * @param bars     enabled bar configs (need `id`, `output`)
 * @param monitors [{ connector, width, height }] — the live set
 * @param primary  the Core's primary connector, or null
 * @param choices  Map<orphanConnector, 'this' | 'unplugged' | 'both'> — the user's
 *                 answer for a screen that went away; absent = 'both'
 * @returns [{ bar, connector, orphanOf }] with orphans FIRST, so that when two bars
 *          share an edge the orphan's exclusive zone is claimed first and it sits
 *          outermost — the unplugged screen's bar outside this screen's own.
 */
export function resolveHomes(bars, monitors, primary, choices = new Map()) {
    const present = new Set(monitors.map((m) => m.connector).filter(Boolean));
    const fallback = largestMonitor(monitors)?.connector ?? null;
    const natives = [];
    const orphans = [];
    for (const bar of bars) {
        const want = bar.output || 'primary';
        if (want === 'all') {
            // One per NAMED monitor, plus one default instance if there are none or
            // if Gdk left any monitor unnamed (connector names are nullable): the
            // compositor puts that one on its primary, so the bar is never simply
            // absent (review).
            const named = monitors.filter((m) => m.connector);
            for (const m of named) natives.push({ bar, connector: m.connector, orphanOf: null });
            if (named.length < monitors.length || monitors.length === 0) {
                natives.push({ bar, connector: null, orphanOf: null });
            }
        } else if (want === 'primary') {
            const connector = primary && present.has(primary) ? primary : null;
            natives.push({ bar, connector, orphanOf: null });
        } else if (present.has(want)) {
            natives.push({ bar, connector: want, orphanOf: null });
        } else if (fallback) {
            orphans.push({ bar, connector: fallback, orphanOf: want });
        } else {
            // No screens at all: nothing to be an orphan on. The compositor's
            // default output (if it ever appears) gets it.
            natives.push({ bar, connector: null, orphanOf: null });
        }
    }
    // The user's answer for each unplugged screen. 'this' drops the orphans;
    // 'unplugged' drops THIS screen's own bars where the orphans landed; 'both'
    // (or no answer yet) keeps everything so nothing stops working.
    const dropNativesOn = new Set();
    const kept = orphans.filter((o) => {
        const choice = choices.get(o.orphanOf) ?? 'both';
        if (choice === 'this') return false;
        if (choice === 'unplugged') dropNativesOn.add(o.connector);
        return true;
    });
    const keptNatives = natives.filter((n) => !dropNativesOn.has(n.connector));
    return [...kept, ...keptNatives];
}

/** Which unplugged screens currently have bars living somewhere else. */
export function orphanedScreens(homes) {
    const out = [];
    for (const h of homes) if (h.orphanOf && !out.includes(h.orphanOf)) out.push(h.orphanOf);
    return out;
}
