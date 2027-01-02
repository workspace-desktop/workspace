// What the screenshot tool does with a key, and the region selection's geometry.
// Kept free of GTK so the tests can import it without starting the tool.
//
// The rules follow GNOME's screenshot UI (gnome-shell js/ui/screenshot.js):
// Enter, Space and the shutter always capture, in every mode, whatever widget has
// the keyboard; Escape and the close button cancel. Region mode always has a
// selection: the last one, or a quarter-size rectangle in the middle of the home
// screen, so Enter in Region mode never does nothing. Window mode always has a
// window: the focused one, else the first on this workspace.

import { cleanAudio } from './audio.js';
import { clampTo } from './screens.js';

/**
 * The action a key stands for, or null. `keys` holds the keysyms (Gdk itself in
 * the tool). `ctrl` is whether Control is held.
 * - 'capture': Return, the keypad's Enter, ISO Enter, Space, Ctrl+C.
 * - 'cancel': Escape.
 * - 'mode:region' (S), 'mode:screen' (C), 'mode:window' (W): GNOME's letters.
 * - 'pointer' (P): show or hide the pointer.
 * - 'video' (V): switch between screenshot and screen recording.
 * - 'audio' (A): open the recording's sound menu (only does something in video mode).
 */
export function keyAction(keyval, keys, ctrl = false) {
    const is = (...names) => names.some((n) => keys[n] !== undefined && keyval === keys[n]);
    if (is('KEY_Escape')) return 'cancel';
    if (is('KEY_Return', 'KEY_KP_Enter', 'KEY_ISO_Enter', 'KEY_space', 'KEY_KP_Space')) return 'capture';
    if (ctrl && is('KEY_c', 'KEY_C')) return 'capture';
    if (ctrl) return null;
    if (is('KEY_s', 'KEY_S')) return 'mode:region';
    if (is('KEY_c', 'KEY_C')) return 'mode:screen';
    if (is('KEY_w', 'KEY_W')) return 'mode:window';
    if (is('KEY_p', 'KEY_P')) return 'pointer';
    if (is('KEY_v', 'KEY_V')) return 'video';
    if (is('KEY_a', 'KEY_A')) return 'audio';
    return null;
}

/**
 * The pill's line under the mode buttons. `mode` is 'screen', 'window' or 'region';
 * `video` whether the shutter records; `region` the selection's size `{ w, h }` or
 * null; `screen` the chosen screen's number when there are several screens to pick
 * from, else null; `tooSmall` whether the selection is too small to record. The only
 * source of this text, so `hintSamples` can list every shape it takes.
 */
export function hintText(mode, video, region = null, screen = null, tooSmall = false) {
    if (video) {
        if (tooSmall) return 'Records the selected area. Make it larger to start.';
        const what = mode === 'region' ? 'the selected area' : mode === 'window' ? 'the highlighted window' : 'the whole screen';
        return `Records ${what}. Press Enter to start, and the screenshot key or the stop button to stop.`;
    }
    if (mode === 'region') {
        return region
            ? `${region.w} × ${region.h}. Drag inside to move it, a handle or side to resize, or outside for a new area.`
            : 'Drag on any screen to select an area';
    }
    if (mode === 'window') return 'Click a window to choose it, then press Enter. A double click captures it right away.';
    return screen
        ? `Captures screen ${screen}. Click a screen to choose another.`
        : 'Captures the whole screen. Press Enter to capture.';
}

/** The widest numbers a hint shows: a region side and a screen number. */
export const HINT_WIDEST_SIDE = 99999;
export const HINT_WIDEST_SCREEN = 99;

/**
 * Every shape the hint takes, with the widest numbers it can show. The pill is as
 * wide as the widest of these (with tabular figures every digit is as wide as a
 * 9), so the pill keeps one width in every mode and while a selection is dragged.
 */
export function hintSamples() {
    const out = [];
    for (const mode of ['screen', 'window', 'region']) {
        for (const video of [false, true]) {
            out.push(hintText(mode, video));
            out.push(hintText(mode, video, { w: HINT_WIDEST_SIDE, h: HINT_WIDEST_SIDE }, HINT_WIDEST_SCREEN));
            out.push(hintText(mode, video, null, null, true));
        }
    }
    return [...new Set(out)];
}

/** Smallest region side, in logical pixels. A click without a drag selects nothing. */
const MIN_REGION = 4;

/**
 * GNOME's starting selection: a quarter of the screen's width and height, in the
 * middle (gnome-shell starts at 3/8 and ends at 5/8 of the primary monitor).
 */
export function defaultRegion(width, height) {
    const w = Math.max(MIN_REGION, Math.round(width / 4));
    const h = Math.max(MIN_REGION, Math.round(height / 4));
    return {
        x: Math.max(0, Math.round((width - w) / 2)),
        y: Math.max(0, Math.round((height - h) / 2)),
        w: Math.min(w, Math.max(MIN_REGION, width)),
        h: Math.min(h, Math.max(MIN_REGION, height)),
    };
}

/**
 * A saved region, if it still fits: `saved` is `{ connector, x, y, w, h }` and `size`
 * that screen's window size now. A region saved with `across` covered other screens
 * too, so it has to fit in `box`, the whole desktop in that screen's coordinates
 * (desktopBox), and still touch its own. Null when the screen is gone, the region no
 * longer fits (the resolution or the scale changed), or the record is not valid.
 */
export function restoreRegion(saved, connector, size, box = null) {
    if (!saved || typeof saved !== 'object' || saved.connector !== connector) return null;
    const n = (v) => (Number.isFinite(v) ? Math.round(v) : NaN);
    const r = { x: n(saved.x), y: n(saved.y), w: n(saved.w), h: n(saved.h) };
    if (![r.x, r.y, r.w, r.h].every(Number.isFinite)) return null;
    if (!size || r.w < MIN_REGION || r.h < MIN_REGION) return null;
    const across = saved.across === true;
    const b = across ? box : { x: 0, y: 0, ...size };
    if (!b || r.x < b.x || r.y < b.y || r.x + r.w > b.x + b.w || r.y + r.h > b.y + b.h) return null;
    if (across && (r.x >= size.w || r.y >= size.h || r.x + r.w <= 0 || r.y + r.h <= 0)) return null;
    return r;
}

/** How close, in logical pixels, a press must be to a handle or an edge to grab it. */
export const HANDLE_REACH = 14;

/**
 * The selection's eight handles as `[name, x, y]`: the corners and the middle of each
 * side, clockwise from the top-left. The tool draws them and `regionHit` grabs them
 * from this one list, so a handle is always where a press finds it.
 */
export function handlePoints(r) {
    const x0 = r.x;
    const y0 = r.y;
    const x1 = r.x + r.w;
    const y1 = r.y + r.h;
    const mx = r.x + r.w / 2;
    const my = r.y + r.h / 2;
    return [
        ['nw', x0, y0], ['n', mx, y0], ['ne', x1, y0], ['e', x1, my],
        ['se', x1, y1], ['s', mx, y1], ['sw', x0, y1], ['w', x0, my],
    ];
}

/**
 * What a press at (x, y) grabs on the selection `r`: a handle ('nw', 'n', 'ne', 'e',
 * 'se', 's', 'sw', 'w'), a side anywhere along it (named like its middle handle),
 * the inside ('move'), or nothing (null, which starts a new selection). Handles win
 * over sides and sides over the inside, so a small selection can still be resized.
 */
export function regionHit(r, x, y, reach = HANDLE_REACH) {
    if (!r) return null;
    // The nearest handle within reach: on a small selection several are.
    let best = null;
    let bestD = Infinity;
    for (const [name, hx, hy] of handlePoints(r)) {
        const dx = Math.abs(x - hx);
        const dy = Math.abs(y - hy);
        if (dx <= reach && dy <= reach && dx + dy < bestD) {
            best = name;
            bestD = dx + dy;
        }
    }
    if (best) return best;
    // A side, anywhere between its corners, within reach inside or outside.
    const alongX = x >= r.x && x <= r.x + r.w;
    const alongY = y >= r.y && y <= r.y + r.h;
    const sides = [
        ['n', Math.abs(y - r.y), alongX],
        ['s', Math.abs(y - (r.y + r.h)), alongX],
        ['w', Math.abs(x - r.x), alongY],
        ['e', Math.abs(x - (r.x + r.w)), alongY],
    ];
    for (const [name, d, along] of sides) {
        if (along && d <= reach && d < bestD) {
            best = name;
            bestD = d;
        }
    }
    if (best) return best;
    if (alongX && alongY) return 'move';
    return null;
}

/** The pointer's look over what `regionHit` found: a resize arrow, move, or a crosshair. */
export function grabCursor(grab) {
    if (grab === 'move') return 'move';
    if (grab) return `${grab}-resize`;
    return 'crosshair';
}

/**
 * The selection after dragging what `grab` grabbed on `r` by (dx, dy), kept inside
 * `box` (`{ x, y, w, h }`, as dragRect). 'move' keeps the size and stops at the edges; a
 * handle moves its corner or side, and dragging past the opposite one flips the
 * rectangle the way a fresh drag would. A side handle changes one dimension only.
 */
export function dragRegion(r, grab, dx, dy, box) {
    if (grab === 'move') {
        return {
            x: Math.round(clampTo(r.x + dx, box.x, box.w - r.w)),
            y: Math.round(clampTo(r.y + dy, box.y, box.h - r.h)),
            w: r.w,
            h: r.h,
        };
    }
    let x0 = r.x;
    let y0 = r.y;
    let x1 = r.x + r.w;
    let y1 = r.y + r.h;
    const g = String(grab ?? '');
    if (g.includes('w')) x0 += dx;
    else if (g.includes('e')) x1 += dx;
    if (g.includes('n')) y0 += dy;
    else if (g.includes('s')) y1 += dy;
    const ax = Math.round(clampTo(Math.min(x0, x1), box.x, box.w));
    const bx = Math.round(clampTo(Math.max(x0, x1), box.x, box.w));
    const ay = Math.round(clampTo(Math.min(y0, y1), box.y, box.h));
    const by = Math.round(clampTo(Math.max(y0, y1), box.y, box.h));
    return { x: ax, y: ay, w: bx - ax, h: by - ay };
}

/** How far the arrow keys move the selection: one pixel, ten with Shift. */
const NUDGE_STEP = 1;
export const NUDGE_STEP_SHIFT = 10;

/**
 * The move an arrow key stands for, `{ dx, dy }`, or null for any other key. `keys`
 * holds the keysyms (Gdk in the tool); `shift` is whether Shift is held.
 */
export function nudgeKey(keyval, keys, shift = false) {
    const step = shift ? NUDGE_STEP_SHIFT : NUDGE_STEP;
    const is = (...names) => names.some((n) => keys[n] !== undefined && keyval === keys[n]);
    if (is('KEY_Left', 'KEY_KP_Left')) return { dx: -step, dy: 0 };
    if (is('KEY_Right', 'KEY_KP_Right')) return { dx: step, dy: 0 };
    if (is('KEY_Up', 'KEY_KP_Up')) return { dx: 0, dy: -step };
    if (is('KEY_Down', 'KEY_KP_Down')) return { dx: 0, dy: step };
    return null;
}

/**
 * `r` made to fit a `width` x `height` screen: shrunk to it if bigger, then moved
 * inside. Used when a screen turns out smaller than the selection on it.
 */
export function fitRegion(r, width, height) {
    const w = Math.max(1, Math.min(Math.round(r.w), Math.round(width)));
    const h = Math.max(1, Math.min(Math.round(r.h), Math.round(height)));
    const x = Math.min(Math.max(0, Math.round(r.x)), Math.max(0, Math.round(width) - w));
    const y = Math.min(Math.max(0, Math.round(r.y)), Math.max(0, Math.round(height) - h));
    return { x, y, w, h };
}

/** Whether a dragged rectangle is big enough to be a selection. */
export function bigEnough(r) {
    return !!r && r.w >= MIN_REGION && r.h >= MIN_REGION;
}

/** The Core's smallest recording side, in logical pixels (recording.rs, MIN_SIDE). */
const MIN_RECORD_SIDE = 64;

/** The Core drops the last row or column of an odd picture (recording.rs, even_size). */
const even = (v) => v - (v % 2);

/**
 * The answer of `run-recorder.sh --probe-min`, `{ w, h }` in pixels: the smallest
 * picture any working encoder takes. No limit for anything else.
 */
export function parseMinimum(text) {
    const m = /^(\d{1,5}) (\d{1,5})$/.exec(String(text ?? '').trim());
    return { w: Number(m?.[1] ?? 0), h: Number(m?.[2] ?? 0) };
}

/**
 * Null when the area `r`, in logical pixels on a screen with `scale`, can be
 * recorded. Else the smallest that can, `{ w, h }` in pixels of the screen. `min` is
 * the encoders' smallest picture (parseMinimum).
 */
export function tooSmallToRecord(r, scale, min) {
    const pixels = (side) => even(Math.round(side * scale));
    const need = (side) => Math.max(side + (side % 2), pixels(MIN_RECORD_SIDE));
    const w = need(min.w);
    const h = need(min.h);
    const fits = r.w >= MIN_RECORD_SIDE && r.h >= MIN_RECORD_SIDE && pixels(r.w) >= w && pixels(r.h) >= h;
    return fits ? null : { w, h };
}

/**
 * Where the note about a too small area goes, `{ x, y }`: under the area `r`, else
 * above it, else inside it, always on the screen and clear of `avoid` (the pill, or
 * null). `size` is the note's `{ w, h }`, `screen` the screen's.
 */
export function notePlace(r, size, screen, avoid = null, gap = 10) {
    const x = Math.round(clampTo(r.x + r.w / 2 - size.w / 2, gap, screen.w - size.w - 2 * gap));
    const free = (y) => y >= gap && y + size.h <= screen.h - gap && !(avoid &&
        x < avoid.x + avoid.w && x + size.w > avoid.x && y < avoid.y + avoid.h && y + size.h > avoid.y);
    const y = [r.y + r.h + gap, r.y - size.h - gap, r.y + gap].find(free) ?? gap;
    return { x, y: Math.round(y) };
}

/**
 * The window Window mode starts on: the focused one, else the topmost, else null.
 * `windows` are the ones on screen (windowsOnScreen).
 */
export function defaultWindow(windows) {
    return (windows.find((w) => w.focused) ?? windows[0])?.id ?? null;
}

/**
 * The windows that are on screen, the topmost first. `windows` are
 * `{ id, workspace, focused, minimized, rect }` and `stack` the ids the Core lists,
 * the topmost first. Without that list (an older Core) the focused window counts as
 * the topmost.
 */
export function windowsOnScreen(windows, workspace, stack = null) {
    const here = windows.filter((w) => w.workspace === workspace && !w.minimized && w.rect);
    if (!stack) return here.sort((a, b) => Number(b.focused) - Number(a.focused));
    return here.filter((w) => stack.includes(w.id)).sort((a, b) => stack.indexOf(a.id) - stack.indexOf(b.id));
}

/** The window at a point of the global layout, or null. `windows` as windowsOnScreen gives them. */
export function windowAt(windows, x, y) {
    return windows.find(({ rect: r }) => x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h) ?? null;
}

/** The id `step` places after window `id` in `windows`, around the end. */
export function nextWindow(windows, id, step) {
    if (!windows.length) return null;
    const i = windows.findIndex((w) => w.id === id);
    return windows[(Math.max(i, 0) + step + windows.length) % windows.length].id;
}

/** How many screens' regions the settings file keeps. */
export const MAX_SAVED_REGIONS = 8;

/** A region record as saved, `{ x, y, w, h }` in whole logical pixels, or null. */
function cleanRegion(r) {
    if (!r || typeof r !== 'object' || !['x', 'y', 'w', 'h'].every((k) => Number.isFinite(r[k]))) return null;
    return { x: Math.round(r.x), y: Math.round(r.y), w: Math.round(r.w), h: Math.round(r.h) };
}

/**
 * The settings after a region was used on `connector`: it becomes the last region,
 * and that screen's saved one. The other screens keep theirs, up to
 * MAX_SAVED_REGIONS, the least recently used dropped first. A region `across` screens
 * is only the last one: once one of its screens is gone, the saved one is still there.
 */
export function rememberRegionIn(settings, connector, r, across = false) {
    const rect = cleanRegion(r);
    if (!connector || !rect) return settings;
    if (across) return { ...settings, region: { connector, ...rect, across } };
    const regions = {};
    for (const [c, v] of Object.entries(settings.regions ?? {})) if (c !== connector) regions[c] = v;
    regions[connector] = rect;
    const names = Object.keys(regions);
    for (const c of names.slice(0, Math.max(0, names.length - MAX_SAVED_REGIONS))) delete regions[c];
    return { ...settings, region: { connector, ...rect }, regions };
}

/**
 * The saved region Region mode starts with, `{ connector, x, y, w, h }`, or null: the
 * last one used if its screen is here and it still fits there, else the saved one of
 * another screen here that fits, in the order of `screens`. `screens` are
 * `{ connector, size, box }`, `size` being `{ w, h }` in logical pixels or null and
 * `box` the desktop around that screen (restoreRegion), or null.
 */
export function pickSavedRegion(settings, screens) {
    const last = settings?.region?.connector ?? null;
    const ordered = [
        ...screens.filter((s) => s.connector && s.connector === last),
        ...screens.filter((s) => s.connector && s.connector !== last),
    ];
    const fits = (saved, s) => {
        const r = saved ? restoreRegion({ ...saved, connector: s.connector }, s.connector, s.size, s.box) : null;
        return r ? { connector: s.connector, ...r } : null;
    };
    for (const s of ordered) {
        const r = (s.connector === last ? fits(settings.region, s) : null) ?? fits(settings?.regions?.[s.connector], s);
        if (r) return r;
    }
    return null;
}

/**
 * The tool's remembered settings, from the text of its state file: the pointer
 * toggle, the recording's sound (`audio`, see audio.js), the last region with its
 * screen (`region`) and each screen's last region (`regions`, by connector).
 * Anything that does not parse gives the defaults: the pointer hidden, no audio, no
 * regions.
 */
export function parseSettings(text) {
    const out = { pointer: false, audio: 'none', region: null, regions: {} };
    let v;
    try {
        v = JSON.parse(text);
    } catch (e) {
        return out;
    }
    if (!v || typeof v !== 'object' || Array.isArray(v)) return out;
    if (typeof v.pointer === 'boolean') out.pointer = v.pointer;
    out.audio = cleanAudio(v.audio);
    if (v.regions && typeof v.regions === 'object' && !Array.isArray(v.regions)) {
        for (const [c, r] of Object.entries(v.regions).slice(-MAX_SAVED_REGIONS)) {
            const rect = cleanRegion(r);
            if (c && rect) out.regions[c] = rect;
        }
    }
    const r = v.region;
    const rect = cleanRegion(r);
    if (rect && typeof r.connector === 'string' && r.connector) {
        const across = r.across === true;
        out.region = { connector: r.connector, ...rect, ...(across ? { across } : {}) };
        // A file from before per-screen regions has only this one.
        if (!across && !out.regions[r.connector]) out.regions[r.connector] = rect;
    }
    return out;
}
