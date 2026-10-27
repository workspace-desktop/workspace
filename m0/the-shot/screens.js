// The screen logic of the screenshot tool and the screencast picker, kept free of
// GTK so the tests can import it without starting either app: which screens can be
// captured and the number each one goes by, which overlay goes on which monitor,
// and how a region dragged on one screen maps to the Core's global layout and to
// the pixels of that screen's frozen frame.

import { screenNumber } from '../the-theme/screen-numbers.js';

/**
 * A screen's name for people: make and model, the way Settings → Displays shows it.
 * A screen without a usable EDID comes back from the Core as make "unknown" and the
 * connector as its model, so it reads "DP-1", not "unknown DP-1".
 */
export function screenLabel(o) {
    const make = o.make && o.make !== 'unknown' ? o.make : '';
    return [make, o.model].filter(Boolean).join(' ').trim() || o.name;
}

/**
 * The screens that can be captured or shared, in number order.
 *
 * `state` is the parsed Outputs1.GetState reply. A disabled screen has nothing to
 * capture. A mirror shows its source's picture under a connector nobody looks at, so
 * capturing it means capturing the source. Both are left out, but the numbers come
 * from the full list (screenNumber), so every screen keeps the number Settings gives it.
 */
export function captureTargets(state) {
    const outputs = state && Array.isArray(state.outputs) ? state.outputs : [];
    return outputs
        .filter((o) => o && o.name && o.enabled !== false && !o.mirror_of)
        .map((o) => ({
            name: o.name,
            number: screenNumber(outputs, o.name),
            label: screenLabel(o),
            x: o.x || 0,
            y: o.y || 0,
            width: o.width || 0,
            height: o.height || 0,
            primary: !!o.primary,
            output: o,
        }));
}

/** The screen the tool opens on and the picker suggests: the primary, else the first. */
export function homeTarget(targets) {
    return targets.find((t) => t.primary) ?? targets[0] ?? null;
}

/**
 * The screen number a key stands for: 1 to 9 on the main row or on the keypad,
 * else 0. `keys` holds the keysyms, Gdk itself in the apps (KEY_0, KEY_1, KEY_9,
 * KEY_KP_0, KEY_KP_1, KEY_KP_9).
 */
export function numberKey(keyval, keys) {
    if (keyval >= keys.KEY_1 && keyval <= keys.KEY_9) return keyval - keys.KEY_0;
    if (keyval >= keys.KEY_KP_1 && keyval <= keys.KEY_KP_9) return keyval - keys.KEY_KP_0;
    return 0;
}

/**
 * The target with number `n`, or null. Number keys pick screens by the number on
 * their badge, which is not their place in `targets` once a screen is disabled or
 * mirrored: with screen 2 switched off, the key 2 picks nothing and 3 picks screen 3.
 */
export function targetByNumber(targets, n) {
    return targets.find((t) => t.number === n) ?? null;
}

/**
 * Which overlay goes on which monitor. `monitors` is a list of
 * `{ connector, monitor }`, one per Gdk monitor; only targets with a monitor of
 * the same connector get an overlay (a screen GTK has not heard of yet cannot show
 * one). The home overlay, the one that carries the controls, comes first: the
 * primary if it has a monitor, else the lowest-numbered screen that has one.
 * Empty when nothing matches.
 */
export function planOverlays(targets, monitors) {
    const byName = new Map();
    for (const m of monitors) {
        if (m && m.connector && !byName.has(m.connector)) byName.set(m.connector, m.monitor);
    }
    const plans = targets
        .filter((t) => byName.has(t.name))
        .map((t) => ({ target: t, monitor: byName.get(t.name), home: false }));
    if (!plans.length) return [];
    const home = plans.find((p) => p.target.primary) ?? plans[0];
    home.home = true;
    return [home, ...plans.filter((p) => p !== home)];
}

/**
 * Sort the overlay windows that exist (`existing`) against this opening's `plans`
 * (planOverlays). A window is used again for the plan with its connector and its
 * role (home or not), whatever monitor object GTK has for that connector now: a
 * screen that comes back gets a new one, and its window must not be left behind
 * for it. Of the windows left over, a clean one can be destroyed; a dirty one
 * (`dirty`: it showed a frozen frame that no painted frame has covered yet) keeps
 * that frame's texture for good if it is destroyed, so it goes to `flush`: it has
 * to paint an empty frame first. Returns `{ pairs, destroy, flush }`, `pairs` in
 * plan order as `[plan, window or null]`.
 */
export function sortOverlays(plans, existing) {
    const left = [...existing];
    const pairs = plans.map((p) => {
        const name = p.target?.name ?? null;
        const i = left.findIndex((ov) => ov.connector === name && ov.home === p.home);
        return [p, i < 0 ? null : left.splice(i, 1)[0]];
    });
    return {
        pairs,
        destroy: left.filter((ov) => !ov.dirty),
        flush: left.filter((ov) => ov.dirty),
    };
}

/**
 * The notice for a capture the tool dropped because its opening closed first.
 * `closedBy` is what closed it: 'screens' when a screen came or went.
 */
export function droppedNotice(closedBy) {
    return {
        summary: 'Screenshot canceled',
        body: closedBy === 'screens'
            ? 'Nothing was captured. A screen was connected or disconnected during the capture.'
            : 'Nothing was captured. The screenshot tool closed before the capture finished.',
    };
}

/**
 * The rectangle of a drag that started at (sx, sy) and moved by (dx, dy), in the
 * coordinates of the screen it started on, clamped to that screen's `width` and
 * `height`. While a button is held the pointer stays with the surface it was pressed
 * on, so a drag that runs onto the next screen reports points outside this one.
 * Selecting across two screens is not supported, so the region stops at the edge.
 */
export function dragRect(sx, sy, dx, dy, width, height) {
    const clamp = (v, max) => Math.min(Math.max(0, v), Math.max(0, max));
    const x0 = Math.round(clamp(Math.min(sx, sx + dx), width));
    const x1 = Math.round(clamp(Math.max(sx, sx + dx), width));
    const y0 = Math.round(clamp(Math.min(sy, sy + dy), height));
    const y1 = Math.round(clamp(Math.max(sy, sy + dy), height));
    return { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
}

/**
 * A region in one screen's window coordinates, as the Core's AREA request wants it:
 * global layout coordinates. `origin` is that screen's x and y from GetState. The
 * Core picks the screen that holds the region's centre and subtracts its origin
 * again (udev.rs, capture_with), so a region sent window-local lands on whichever
 * screen sits at 0,0.
 */
export function regionToGlobal(origin, r) {
    return {
        x: Math.round((origin?.x || 0) + r.x),
        y: Math.round((origin?.y || 0) + r.y),
        w: Math.round(r.w),
        h: Math.round(r.h),
    };
}

/**
 * A region in window coordinates (logical pixels) as a rectangle of the frozen
 * frame (physical pixels). The scale is the frame's size over the window's, per
 * axis, which holds for any output scale. It also holds for a rotated screen,
 * because the Core writes a screenshot upright (screenshot.rs, capture_to_png): a
 * portrait screen's frame is portrait, the same shape as its window. Clamped so the
 * crop never leaves the frame.
 */
export function regionToPixels(r, win, img) {
    const sx = img.w / Math.max(1, win.w);
    const sy = img.h / Math.max(1, win.h);
    let x = Math.round(r.x * sx);
    let y = Math.round(r.y * sy);
    let w = Math.max(1, Math.round(r.w * sx));
    let h = Math.max(1, Math.round(r.h * sy));
    x = Math.min(Math.max(0, x), img.w - 1);
    y = Math.min(Math.max(0, y), img.h - 1);
    w = Math.min(w, img.w - x);
    h = Math.min(h, img.h - y);
    return { x, y, w, h };
}

/**
 * What Capture saves in Screen mode, never another screen's frame:
 * - the chosen screen's frozen frame if it has landed (`{ freeze: overlay }`);
 * - else that frame if it is on its way, the Core having answered but not yet
 *   written the file (`{ pending: overlay }`). A new capture would queue behind the
 *   freezes in the Core's PNG writer and could take seconds on a slow machine;
 * - else a live capture of that screen (`{ live: name }`, name null when no screen
 *   is known).
 * `screens` are objects with `connector`, `freezePath` and `pendingPath`.
 */
export function screenCapture(screens, chosen) {
    const ov = chosen ? screens.find((o) => o.connector === chosen) : null;
    if (ov && ov.freezePath) return { freeze: ov };
    if (ov && ov.pendingPath) return { pending: ov };
    return { live: chosen ?? null };
}
