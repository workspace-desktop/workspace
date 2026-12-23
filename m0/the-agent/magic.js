// The sheet and the Settings practice area have no access to the compositor.
const clamp = (x, max) => Math.max(0, Math.min(x, max));

// Whether a screen ([x, y, w, h]) shows any of the given rectangles, or the
// handles drawn up to `margin` outside them. Empty entries are skipped.
export function touches([x, y, w, h], rects, margin = 0) {
    return rects.some(r => r && r[0] - margin < x + w && r[0] + r[2] + margin > x &&
        r[1] - margin < y + h && r[1] + r[3] + margin > y);
}

// Which side of the panel faces the selection: the panel comes from there.
export function facing([a, b, w, h], [left, top, width, height]) {
    if (left >= a + w) return 'left';
    if (left + width <= a) return 'right';
    if (top >= b + h) return 'top';
    return top + height <= b ? 'bottom' : null;
}

/**
 * Where the panel goes, and on which side of the selection. It stays on the
 * side `keep` while there is room, so a drag does not send it back and forth.
 */
export function beside([x, y], [w, h], [width, height], target = [x, y, 0, 0], keep = null) {
    const [a, b, dx, dy] = target;
    // The panel starts level with the selection, so the two read as one thing.
    const level = clamp(Math.round(dy ? b : y - height / 3), h - height);
    const across = clamp(Math.round(x - width / 2), w - width);
    const gap = 18;
    const sides = {
        right: [Math.ceil(a + dx + gap), level],
        left: [Math.floor(a - gap - width), level],
        below: [across, Math.ceil(b + dy + gap)],
        above: [across, Math.floor(b - gap - height)],
    };
    const fits = side => {
        const [left, top] = sides[side];
        return left >= 0 && left + width <= w && top >= 0 && top + height <= h;
    };
    const side = sides[keep] && fits(keep) ? keep : Object.keys(sides).find(fits);
    if (side) return { side, at: sides[side] };
    return { side: 'over', at: [x < w / 2 ? Math.max(0, w - width) : 0, level] };
}

/**
 * The way of the panel. `to(goal, carry)` says where it belongs. With `carry`
 * it sticks to the goal, as while a drag pulls the selection along. A new side
 * or a long jump is a spring from where the panel is, so it never snaps.
 * `at(ms)` is the place at that time, and `still` is whether it has arrived.
 */
const STIFF = 15, REACH_AT_ONCE = 48;
export function glide(start, now) {
    let goal = [...start], off = [0, 0], speed = [0, 0], last = now;
    const advance = ms => {
        const t = Math.max(0, ms - last) / 1000;
        last = ms;
        // A spring that does not swing over, solved for any length of time.
        const e = Math.exp(-STIFF * t);
        for (const i of [0, 1]) {
            const c = speed[i] + STIFF * off[i];
            [off[i], speed[i]] = [(off[i] + c * t) * e, (speed[i] - STIFF * c * t) * e];
        }
        if (off.every(v => Math.abs(v) < 0.5)) off = [0, 0], speed = [0, 0];
    };
    return {
        to(next, carry, ms) {
            advance(ms);
            const jump = next.map((v, i) => v - goal[i]);
            if (!carry || Math.hypot(...jump) > REACH_AT_ONCE) off = off.map((v, i) => v - jump[i]);
            goal = [...next];
        },
        rest() { off = [0, 0]; speed = [0, 0]; },
        at(ms) {
            advance(ms);
            return goal.map((v, i) => Math.round(v + off[i]));
        },
        get goal() { return goal; },
        get still() { return off.every(v => v === 0); },
    };
}

// Even a small window needs an explicit choice before sharing all of it.
export function fallbackSize({ pixels: [w, h], scale }) {
    const size = [Math.min(360, w / scale), Math.min(220, h / scale)];
    if (size[0] * size[1] * scale * scale < w * h * 0.8) return size;
    return size.map(v => v * 0.75);
}

export function previewBounds(meta) {
    if (!meta.pixels) return undefined;
    const [[x, width], [y, height]] = area(meta, fallbackSize(meta));
    return [meta.bounds[0] + x / meta.scale, meta.bounds[1] + y / meta.scale,
        width / meta.scale, height / meta.scale];
}

// A circle drawn with the pointer chose the selection: the target Core sent,
// in screen coordinates.
export function circleBounds({ target: [l, t, w, h], bounds, scale }) {
    return [bounds[0] + l / scale, bounds[1] + t / scale, w / scale, h / scale];
}

export function area({ point, bounds, scale, pixels }, size = [360, 220], offset = [0, 0]) {
    return [0, 1].map(i => {
        const extent = Math.min(pixels[i], Math.max(1, Math.round(size[i] * scale)));
        const start = Math.round((point[i] - bounds[i] + offset[i]) * scale - extent / 2);
        return [clamp(start, pixels[i] - extent), extent];
    });
}

const validField = s => typeof s === 'string' && s.length <= 160 && !/[\x00-\x1f\x7f-\x9f\u202a-\u202e\u2066-\u2069]/u.test(s);
export function appointment(event) {
    if (!event || !validField(event.title) || !event.title.trim() || !validField(event.location)) return null;
    const { date, start, end } = event;
    if (typeof date !== 'string' || !/^20\d\d-\d\d-\d\d$/.test(date)) return null;
    const day = new Date(date + 'T00:00:00Z');
    if (!Number.isFinite(+day) || day.toISOString().slice(0, 10) !== date) return null;
    if (![start, end].every(t => typeof t === 'string' && /^([01]\d|2[0-3]):[0-5]\d$/.test(t)) || end <= start) return null;
    return { title: event.title.trim(), date, start, end, location: event.location.trim() };
}

export function appointmentReply(text) {
    const json = text.trim().replace(/^```(?:json)?\s*([\s\S]*?)\s*```$/i, '$1');
    try { return appointment(JSON.parse(json)); } catch { return null; }
}

export function calendar(event, uid, now = new Date()) {
    const valid = appointment(event);
    if (!valid) throw Error('Check the date, times and title.');
    const escape = s => s.replace(/[\\,;]/g, '\\$&');
    const time = t => valid.date.replaceAll('-', '') + 'T' + t.replace(':', '') + '00';
    const stamp = now.toISOString().replace(/[-:]/g, '').slice(0, 15) + 'Z';
    const lines = ['BEGIN:VCALENDAR', 'VERSION:2.0', 'PRODID:-//Workspace//Magic Cursor//EN',
        'BEGIN:VEVENT', 'UID:' + uid + '@workspace', 'DTSTAMP:' + stamp, 'DTSTART:' + time(valid.start),
        'DTEND:' + time(valid.end), 'SUMMARY:' + escape(valid.title), 'LOCATION:' + escape(valid.location),
        'END:VEVENT', 'END:VCALENDAR', ''];
    const encoder = new TextEncoder();
    return lines.map(line => {
        let n = 0, folded = '';
        for (const c of line) {
            const len = encoder.encode(c).length;
            if (n + len > 75) { folded += '\r\n '; n = 1; }
            n += len;
            folded += c;
        }
        return folded;
    }).join('\r\n');
}

export const choices = ['What is this?', 'Explain the error', 'Copy the text', 'Translate', 'Add to calendar'];
export function question(prompt, selection, now = new Date()) {
    const today = [now.getFullYear(), now.getMonth() + 1, now.getDate()].map(n => String(n).padStart(2, '0')).join('-');
    const instruction = prompt === choices[4]
        ? 'Today is ' + today + '. Return only a JSON object with title, date (YYYY-MM-DD), start and end (HH:MM), location (or empty string). Use local time.'
        : prompt === choices[2] ? 'Transcribe the text exactly.' : prompt;
    return instruction + (selection ? '\n\nSelected text:\n' + selection : '');
}

// Keep these distances, turn counts and timing limits in sync with Core's shake.rs.
export function practice(sensitivity) {
    const [n, window, span] = {
        firm: [5, 800, 40], low: [4, 1000, 26], standard: [3, 1900, 14],
        gentle: [3, 2200, 9], high: [3, 2500, 6],
    }[sensitivity];
    let turns = [], tip, probe, last = 0;
    const detect = (x, y, ms) => {
        const p = { x, y, ms };
        const rest = ms - last > 250;
        last = ms;
        if (!tip || rest || ms - tip.ms > 700) {
            turns = [p];
            tip = p;
            probe = undefined;
            detect.progress = 0;
            return false;
        }
        const start = turns.at(-1), dx = tip.x - start.x, dy = tip.y - start.y;
        const u = x - tip.x, v = y - tip.y, dot = dx * u + dy * v;
        const a = dx * dx + dy * dy, b = u * u + v * v;
        if (a < span * span || dot >= 0) {
            tip = p;
            probe = undefined;
            return false;
        }
        if (b >= span * span / 4) probe ??= { u, v };
        if (b < span * span) return false;
        const early = dx * probe.u + dy * probe.v;
        if (tip.ms - start.ms > 700 || a > 760 ** 2 || dot * dot <= 0.45 * a * b || early >= 0 ||
            early * early < 0.45 * a * (probe.u ** 2 + probe.v ** 2)) turns = [];
        probe = undefined;
        turns.push(tip);
        tip = p;
        while (turns.length > n + 1 || (turns.length > 1 && ms - turns[0].ms > window)) turns.shift();
        // Strokes that shrink each time land on a button. A shake keeps its size.
        const lengths = turns.slice(1).map((t, i) => Math.hypot(t.x - turns[i].x, t.y - turns[i].y));
        const ready = turns.length > n && Math.max(...lengths) <= 6 * Math.min(...lengths);
        detect.progress = (ready ? n : Math.min(turns.length - 1, n - 1)) / n;
        return ready;
    };
    detect.progress = 0;
    return detect;
}

// Edges can be grabbed from both sides. A corner reaches further along
// its edges, and the middle of a small selection stays free for moving it.
const REACH = 14, CORNER = 22;
export function grip(rect, point) {
    const near = (i, reach) => {
        const from = point[i] - rect[i], to = rect[i] + rect[i + 2] - point[i];
        const inside = Math.min(reach, rect[i + 2] / 3);
        return from < inside && from <= to ? -1 : to < inside ? 1 : 0;
    };
    if (point.some((v, i) => v < rect[i] - REACH || v > rect[i] + rect[i + 2] + REACH)) return null;
    const edges = [near(0, REACH), near(1, REACH)];
    if (edges[0] || edges[1]) return edges.map((edge, i) => edge || near(i, CORNER));
    return edges;
}

/** The CSS cursor for a grip, or null for the normal one. These are the
 *  shapes Core shows on window edges. Themes draw `all-scroll` as a cross of
 *  four arrows, but `move` as anything from a fist to the plain arrow. */
export function cursorFor(edges) {
    if (!edges) return null;
    const [h, v] = edges;
    if (h && v) return h === v ? 'nwse-resize' : 'nesw-resize';
    return h ? 'ew-resize' : v ? 'ns-resize' : 'all-scroll';
}

// A Wayland drag keeps its starting surface. Deltas can extend beyond
// that surface in either direction, including across a gap in the desktop.
export function beginDrag(rect, point) {
    const edges = grip(rect, point);
    return { rect, point, edges: edges ?? [0, 0], outside: !edges, moved: false, min: [...point], max: [...point] };
}

export function dragBounds(start, delta, bounds) {
    const { point, rect, edges, min, max } = start;
    if (!start.moved && Math.hypot(...delta) < 4) return null;
    start.moved = true;
    const result = [...rect];
    for (const i of [0, 1]) {
        const lo = bounds[i], hi = lo + bounds[i + 2];
        const end = point[i] + delta[i];
        min[i] = Math.min(min[i], end);
        max[i] = Math.max(max[i], end);
        let a = rect[i], b = a + rect[i + 2];
        if (start.outside) {
            // The same envelope works for a straight drag and a drawn loop.
            a = Math.max(lo, Math.min(min[i], hi - 24));
            b = Math.min(hi, Math.max(max[i], a + 24));
        } else if (edges[i] < 0) {
            a = Math.max(lo, Math.min(a + delta[i], b - 24));
        } else if (edges[i] > 0) {
            b = Math.min(hi, Math.max(b + delta[i], a + 24));
        } else if (!edges[0] && !edges[1]) {
            a = Math.max(lo, Math.min(a + delta[i], hi - rect[i + 2]));
            b = a + rect[i + 2];
        }
        result[i] = a;
        result[i + 2] = b - a;
    }
    return result;
}

/** How long the sheet shows "Sent" before it closes by itself. */
export const RECEIPT_MS = 3000;

/** Only a message that arrived closes the sheet by itself. An error stays. */
export function closesAlone(result) {
    return result?.state === 'accepted';
}

/**
 * A countdown that can pause, as while the pointer rests on the panel.
 * `now()` returns milliseconds.
 */
export function countdown(total, now) {
    let left = total, since = now(), paused = false;
    return {
        pause() {
            if (paused) return;
            left = Math.max(0, left - (now() - since));
            paused = true;
        },
        resume() {
            if (!paused) return;
            since = now();
            paused = false;
        },
        get paused() { return paused; },
        /** What is left, from 0 to `total`. */
        left() { return paused ? left : Math.max(0, left - (now() - since)); },
        /** What is left, from 1 down to 0. */
        fraction() { return total > 0 ? this.left() / total : 0; },
    };
}
