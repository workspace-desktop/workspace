// The tour's colours, worked out from the person's accent and light or dark
// style. Pure, so the tests read it under node.

import { DEFAULT_ACCENT, accentForeground } from '../workspace-theme/accent.js';

const POP = '#ed5b00';

/** '#rrggbb' as [r, g, b], 0 to 1. Anything else reads as null. */
export function parseHex(hex) {
    const m = /^#([0-9a-f]{2})([0-9a-f]{2})([0-9a-f]{2})$/i.exec(String(hex).trim());
    return m ? m.slice(1).map((v) => parseInt(v, 16) / 255) : null;
}

const toHex = (rgb) => '#' + rgb.map((v) =>
    Math.round(Math.min(1, Math.max(0, v)) * 255).toString(16).padStart(2, '0')).join('');
const linear = (v) => (v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4);
const gamma = (v) => (v <= 0.0031308 ? v * 12.92 : 1.055 * v ** (1 / 2.4) - 0.055);

function toLab(hex) {
    const [r, g, b] = parseHex(hex).map(linear);
    const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
    const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
    const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
    return [0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s];
}

function fromLab([L, a, b]) {
    const l = (L + 0.3963377774 * a + 0.2158037573 * b) ** 3;
    const m = (L - 0.1055613458 * a - 0.0638541728 * b) ** 3;
    const s = (L - 0.0894841775 * a - 1.291485548 * b) ** 3;
    return toHex([4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s].map((v) => gamma(Math.max(0, v))));
}

/** `share` of colour `a` mixed into `b`, in OKLab. */
export function mix(a, b, share) {
    const [x, y] = [toLab(a), toLab(b)];
    return fromLab(x.map((v, i) => v * share + y[i] * (1 - share)));
}

const luminance = (hex) => {
    const [r, g, b] = parseHex(hex).map(linear);
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
};

/** WCAG contrast between two colours. */
export function contrast(a, b) {
    const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p);
    return (x + 0.05) / (y + 0.05);
}

/** `hex` moved towards `towards` until it reads on `on` (4.5 to 1). */
export function readable(hex, on, towards) {
    for (let k = 0; k < 1; k += 0.08) {
        const c = mix(towards, hex, k);
        if (contrast(c, on) >= 4.5) return c;
    }
    return towards;
}

// The second colour stands against the accent, so an orange accent gets blue.
function popFor(accent) {
    const [, a, b] = toLab(accent);
    const [, pa, pb] = toLab(POP);
    return Math.hypot(a - pa, b - pb) < 0.09 ? '#2f6fe0' : POP;
}

/** Every colour the tour draws with. `accent` is '#rrggbb'. */
export function palette(accent, dark) {
    const acc = parseHex(accent) ? accent.trim().toLowerCase() : DEFAULT_ACCENT;
    const pop = popFor(acc);
    const base = dark ? {
        paper: mix(acc, '#0a0f1f', 0.2), ink: '#f2f4fb', soft: '#c3cadf', wall: '#e9eefb',
        floor: mix(acc, '#0d1326', 0.14), fill: mix(acc, '#10162b', 0.46),
        f0: '#f2f4fb', f1: mix(pop, '#ffffff', 0.86), f2: mix(acc, '#ffffff', 0.34),
        f3: mix(acc, '#ffffff', 0.82), lawn: '#16302a', lawnline: '#4f8a6b', lawnDone: '#255244',
        btn: '#f2f4fb', btnInk: '#12162a', chip: mix('#f2f4fb', mix(acc, '#0a0f1f', 0.2), 0.14),
        siding: mix(acc, '#141a30', 0.22), siding2: mix(acc, '#0c1122', 0.22), trim: '#c9d0e6',
    } : {
        paper: mix(acc, '#f5f6f9', 0.05), ink: '#14182b', soft: '#4c526a', wall: '#171c33',
        floor: mix(acc, '#ffffff', 0.03), fill: mix(acc, '#ffffff', 0.24),
        f0: '#ffffff', f1: pop, f2: mix(acc, '#ffffff', 0.55), f3: acc,
        lawn: '#dcead9', lawnline: '#8fb48b', lawnDone: '#b9d6b5',
        btn: '#14182b', btnInk: '#ffffff', chip: mix('#14182b', mix(acc, '#f5f6f9', 0.05), 0.1),
        siding: mix(acc, '#f0f2f7', 0.16), siding2: mix(acc, '#e2e6ef', 0.24), trim: '#ffffff',
    };
    return {
        ...base, dark, acc, pop, brand: POP,
        popInk: contrast(pop, '#160b04') >= 4.5 ? '#160b04' : '#ffffff',
        accText: readable(acc, base.paper, base.ink),
        accInk: accentForeground(acc), accLight: mix(acc, '#ffffff', 0.72), accDeep: mix(acc, '#000000', 0.74),
        tick: '#12843f', night: '#080b18', sky: mix(acc, '#080b18', 0.42),
        // Furniture lines in a finished room stay dark on its bright colours.
        line: base.ink, lineDone: dark ? '#0b0f1e' : '#14182b',
    };
}
