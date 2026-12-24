// The screen logic of the screenshot tool and the screencast picker, kept free of
// GTK so the tests can import it without starting either app: which screens can be
// captured and the number each one goes by, which overlay goes on which monitor,
// how a region dragged over one or more screens maps to the Core's global layout and
// to the pixels of their frozen frames, and how those become one picture.

import { screenNumber } from '../workspace-theme/screen-numbers.js';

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
 * coordinates of the screen it started on, kept inside `box` (desktopBox, or only
 * that screen). While a button is held the pointer stays with the surface it was
 * pressed on, so a drag that runs onto the next screen reports points outside this
 * one: negative, or past its size.
 */
export function dragRect(sx, sy, dx, dy, box) {
    const x0 = Math.round(clampTo(Math.min(sx, sx + dx), box.x, box.w));
    const x1 = Math.round(clampTo(Math.max(sx, sx + dx), box.x, box.w));
    const y0 = Math.round(clampTo(Math.min(sy, sy + dy), box.y, box.h));
    const y1 = Math.round(clampTo(Math.max(sy, sy + dy), box.y, box.h));
    return { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
}

/** `v` kept between `start` and `start + length`. */
export function clampTo(v, start, length) {
    return Math.min(Math.max(start, v), start + Math.max(0, length));
}

/**
 * The rectangle around every screen, in the coordinates of the one at `origin`.
 * `screens` are `{ origin: { x, y }, size: { w, h } }` in logical pixels.
 */
export function desktopBox(origin, screens) {
    const x0 = Math.min(...screens.map((s) => s.origin.x));
    const y0 = Math.min(...screens.map((s) => s.origin.y));
    const x1 = Math.max(...screens.map((s) => s.origin.x + s.size.w));
    const y1 = Math.max(...screens.map((s) => s.origin.y + s.size.h));
    return { x: x0 - origin.x, y: y0 - origin.y, w: x1 - x0, h: y1 - y0 };
}

/** `r`, given in the coordinates of the screen at `from`, in those of the one at `to`. */
export function shiftRegion(r, from, to) {
    return { x: r.x + from.x - to.x, y: r.y + from.y - to.y, w: r.w, h: r.h };
}

/**
 * What of `r` (in the coordinates of the screen at `origin`) is on which screen, the
 * largest part first: `{ on, x, y, w, h, at }`, `on` being the entry of `screens`,
 * x and y in that screen's own coordinates and `at` the part's place inside `r`.
 */
export function regionParts(r, origin, screens) {
    const parts = [];
    for (const on of screens) {
        const l = shiftRegion(r, origin, on.origin);
        const x = Math.max(0, l.x);
        const y = Math.max(0, l.y);
        const w = Math.min(on.size.w, l.x + l.w) - x;
        const h = Math.min(on.size.h, l.y + l.h) - y;
        if (w > 0 && h > 0) parts.push({ on, x, y, w, h, at: { x: x - l.x, y: y - l.y } });
    }
    return parts.sort((a, b) => b.w * b.h - a.w * a.h);
}

/**
 * How the frozen frames of several screens become one picture of `r`. `parts` as
 * regionParts gives them, each with `img`, its frame's size `{ w, h }` in pixels.
 * The picture has the pixels of the sharpest screen, so nothing is scaled down;
 * frames with that scale are copied, the others enlarged. Returns
 * `{ w, h, gaps, pieces }`: `gaps` is whether some of `r` is on no screen, and each
 * piece copies `src` of its part's frame to `dst`, both `{ x, y, w, h }`.
 */
export function stitchPlan(r, parts) {
    const scaleOf = (p) => p.img.w / Math.max(1, p.on.size.w);
    const scale = Math.max(...parts.map(scaleOf));
    const W = Math.max(1, Math.round(r.w * scale));
    const H = Math.max(1, Math.round(r.h * scale));
    const pieces = parts.map((p) => {
        // Both edges are rounded from the same grid, so neighbours meet without a gap.
        const x = Math.min(Math.round(p.at.x * scale), W - 1);
        const y = Math.min(Math.round(p.at.y * scale), H - 1);
        const dst = {
            x,
            y,
            w: Math.max(1, Math.min(W, Math.round((p.at.x + p.w) * scale)) - x),
            h: Math.max(1, Math.min(H, Math.round((p.at.y + p.h) * scale)) - y),
        };
        const src = regionToPixels(p, p.on.size, p.img);
        // The same scale up to rounding: take exactly the pixels, never a blur.
        if (Math.abs(src.w - dst.w) <= 1 && Math.abs(src.h - dst.h) <= 1) {
            src.w = dst.w = Math.min(dst.w, p.img.w);
            src.h = dst.h = Math.min(dst.h, p.img.h);
            src.x = Math.min(src.x, p.img.w - src.w);
            src.y = Math.min(src.y, p.img.h - src.h);
        }
        return { part: p, src, dst };
    });
    const covered = parts.reduce((sum, p) => sum + p.w * p.h, 0);
    return { w: W, h: H, gaps: covered < r.w * r.h, pieces };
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
