// How large each picture of a card is decoded, and the memory sum of the widgets
// unit. Plain values and functions, so the tests can run them without a display.

const MB = 1024 * 1024;

// Decoded pictures cost 4 bytes a pixel in the host. One card gets at most twice
// its own area in pixels, and never more than CARD_PIXELS. All cards together
// keep under HOST_BYTES.
export const CARD_PIXELS = 5.5e6;
export const HOST_BYTES = 64 * MB;

// Data each sandbox may hold (prlimit --data). gjs takes about 50 MB of a run's
// limit itself, so widget code gets about 30 MB. A picture needs more, since GTK
// holds the file, the picture as stored and the picture as RGBA, and
// sandbox/picture.js refuses one that would not fit.
export const RUN_MEMORY = 80 * MB;
export const PICTURE_MEMORY = 160 * MB;
// What a sandbox may hold outside its data: the main stack (prlimit --stack),
// bwrap itself, the code files it gets and the kernel's page tables.
export const STACK = 8 * MB;
const OUTSIDE_DATA = STACK + 4 * MB;

// The worst case of the widgets unit, in memory of its own (anonymous memory, not
// the shared program files). desktop/session/systemd/workspace-widgets.service holds it
// clearly under MemoryHigh. lib/turns.js runs at most three sandboxes: a click, a
// refresh and a picture.
//   - A run is its sandbox and its web.js. web.js has no hard limit, but it gets at
//     most 4 MB of answers a run and fetches two at a time, so WEB_PEAK is measured
//     with ten requests of 2 MB, rounded up.
//   - A picture's web.js ends before its sandbox starts.
//   - HOST_PEAK is the host itself (21 MB), HOST_BYTES of pictures, one more
//     picture coming in (32 MB until its copy is collected) and the answers of
//     two runs on their way (20 MB each), measured and rounded up. Three runs
//     and no picture come to less.
// Commands are the user's own programs and are not in it. They, web.js and the
// sandboxes all go before the host when memory runs out (sandbox.js firstToGo).
// REPORT.md, round 5, has the measurements.
const WEB_PEAK = 48 * MB;
const HOST_PEAK = 160 * MB;
export const WORST_CASE = 2 * (RUN_MEMORY + OUTSIDE_DATA + WEB_PEAK) + (PICTURE_MEMORY + OUTSIDE_DATA) + HOST_PEAK;
export const UNIT_MEMORY_HIGH = 704 * MB;

/**
 * `asked` is [{ src, width, height, cover }] in card pixels, `card` is
 * { width, height, scale }, `others` the bytes all other cards hold. Returns
 * { wanted: Map(key -> { src, w, h, cover, asked: [indexes] }), bytes, tooMuch }.
 */
export function planPictures(asked, { width, height, scale }, others = 0) {
    const plan = asked.map((a) => {
        // At the size it is drawn, never larger than the card, in screen pixels.
        const fit = Math.min(1, (width || a.width) / a.width, (height || a.height) / a.height);
        return { w: a.width * fit * scale, h: a.height * fit * scale };
    });
    const sizes = new Map(plan.map((p, i) => [`${asked[i].src} ${p.w} ${p.h} ${asked[i].cover}`, p.w * p.h]));
    const pixels = [...sizes.values()].reduce((x, y) => x + y, 0);
    const budget = Math.min(CARD_PIXELS, 2 * (width || 300) * (height || 300) * scale * scale);
    const k = pixels > budget ? Math.sqrt(budget / pixels) : 1;
    const wanted = new Map();
    plan.forEach((p, i) => {
        const w = Math.max(1, Math.floor(p.w * k));
        const h = Math.max(1, Math.floor(p.h * k));
        const key = `${asked[i].src} ${w} ${h} ${asked[i].cover}`;
        if (!wanted.has(key)) wanted.set(key, { src: asked[i].src, w, h, cover: asked[i].cover, asked: [] });
        wanted.get(key).asked.push(i);
    });
    const bytes = [...wanted.values()].reduce((x, p) => x + p.w * p.h * 4, 0);
    return { wanted, bytes, tooMuch: bytes > 0 && others + bytes > HOST_BYTES };
}

/** Is what the picture sandbox says it sends no larger than the box it was asked for? */
export const fitsBox = ({ width: w, height: h, stride }, boxW, boxH) => [w, h, stride].every(Number.isInteger)
    && w > 0 && h > 0 && w <= boxW + 1 && h <= boxH + 1 && stride >= w * 4 && stride <= w * 4 + 64;
