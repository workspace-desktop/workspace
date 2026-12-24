// The motion curves every timed animation shares, picked by `animations.curve`
// in config.json (CONFIG.md, "Animations"). The same code as
// desktop/workspace-core/src/easing.rs; both are checked against tests/easing-fixture.json.
// No gi imports, so node tests can load it.
//
// A curve maps the time fraction of an animation, t in [0, 1], to how far along
// the motion is: 0 at 0, 1 at 1. Springy goes past 1 on the way (up to about
// 1.056), so ease() is for positions, sizes and scales. An opacity or a colour
// mix takes easeUnit(), which stays in [0, 1].

export const CURVES = Object.freeze(['smooth', 'ease-in-out', 'springy', 'linear']);
export const DEFAULT_CURVE = 'smooth';

// omega * duration of the springy curve, the product the compositor's
// workspace switch spring reaches after 250 ms.
export const SPRING_OMEGA_T = 10;

// Damping ratio of the springy curve: the first peak is 5.6 % past the target
// and the dip after it 0.15 %. The same value as SPRING_ZETA in easing.rs.
export const SPRING_ZETA = 0.68;

// How much longer a springy animation runs than one on another curve, as
// Curve::stretch in easing.rs: the spring covers most of the way in half the
// time the other curves take.
export const SPRING_STRETCH = 2;

/** What the length of an animation on curve `name` is multiplied by. */
export const stretch = (name) => (curveName(name) === 'springy' ? SPRING_STRETCH : 1);

/** A CSS cubic-bezier timing function through (x1, y1) and (x2, y2). */
export function cubicBezier(x1, y1, x2, y2) {
    const cx = 3 * x1, bx = 3 * (x2 - x1) - cx, ax = 1 - cx - bx;
    const cy = 3 * y1, by = 3 * (y2 - y1) - cy, ay = 1 - cy - by;
    const x = (s) => ((ax * s + bx) * s + cx) * s;
    const y = (s) => ((ay * s + by) * s + cy) * s;
    const dx = (s) => (3 * ax * s + 2 * bx) * s + cx;
    // Newton's method from s = t, then bisection where the slope is too flat.
    const solveX = (t) => {
        const EPS = 1e-9;
        let s = t;
        for (let i = 0; i < 8; i++) {
            const err = x(s) - t;
            if (Math.abs(err) < EPS) return s;
            const d = dx(s);
            if (Math.abs(d) < 1e-6) break;
            s -= err / d;
        }
        let lo = 0, hi = 1;
        s = t;
        for (let i = 0; i < 64; i++) {
            const v = x(s);
            if (Math.abs(v - t) < EPS) break;
            if (v < t) lo = s;
            else hi = s;
            s = 0.5 * (lo + hi);
        }
        return s;
    };
    return (t) => {
        const u = Math.min(1, Math.max(0, t));
        if (u <= 0) return 0;
        if (u >= 1) return 1;
        return y(solveX(u));
    };
}

const smooth = cubicBezier(0.2, 0, 0, 1);
const easeInOut = cubicBezier(0.4, 0, 0.2, 1);

/** A spring from rest with damping SPRING_ZETA, scaled to end at exactly 1. */
export function spring(t) {
    const u = Number.isNaN(t) ? 1 : Math.min(1, Math.max(0, t));
    const z = SPRING_ZETA;
    const w = SPRING_OMEGA_T;
    const root = Math.sqrt(1 - z * z);
    const d = w * root;
    const k = z / root;
    const raw = (v) => 1 - Math.exp(-z * w * v) * (Math.cos(d * v) + k * Math.sin(d * v));
    return raw(u) / raw(1);
}

const FNS = Object.freeze({
    smooth,
    'ease-in-out': easeInOut,
    springy: spring,
    linear: (t) => t,
});

// For GTK CSS transitions. GTK CSS has no spring, and a transition's length is
// fixed in its style sheet, so springy uses a cubic-bezier with the spring's
// bounce at the pace it has with its longer time. Its y2 of 1.2 makes it pass
// the target by 5 % and come back. GTK 4.24 keeps every colour
// channel and alpha of such a transition in [0, 1] and stops drawing a widget
// whose opacity reaches 0, so fades and colour changes stay valid.
const CSS = Object.freeze({
    smooth: 'cubic-bezier(0.2, 0, 0, 1)',
    'ease-in-out': 'cubic-bezier(0.4, 0, 0.2, 1)',
    springy: 'cubic-bezier(0.5, 0.75, 0.35, 1.2)',
    linear: 'linear',
});

/** The curve name a config value gives: unknown values are 'smooth'. */
export function curveName(value) {
    return typeof value === 'string' && CURVES.includes(value) ? value : DEFAULT_CURVE;
}

/** The curve `animations.curve` picks in a parsed config document. */
export function curveFromConfig(doc) {
    const a = doc && typeof doc === 'object' ? doc.animations : null;
    return curveName(a && typeof a === 'object' && !Array.isArray(a) ? a.curve : undefined);
}

/**
 * How far along the motion is at time fraction `t` on curve `name`. Springy
 * goes past 1, so use this for a position, a size or a scale only.
 */
export function ease(name, t) {
    const u = Number.isNaN(t) ? 1 : Math.min(1, Math.max(0, t));
    return FNS[curveName(name)](u);
}

/** ease() kept in [0, 1], for an opacity or a colour mix. */
export function easeUnit(name, t) {
    return Math.min(1, Math.max(0, ease(name, t)));
}

/** The GTK CSS timing function for curve `name`. */
export function cssTiming(name) {
    return CSS[curveName(name)];
}
