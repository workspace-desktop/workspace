// Springs for the bar's edit mode. Pure JS, so tests/motion.test.js can run it.

/**
 * A value that moves to `to` like a weight on a spring. `hz` is how fast it
 * swings and `damping` how much of the swing is lost: below 1 it goes past the
 * target once and comes back. A new target in the middle of a move keeps the
 * speed, so nothing jumps.
 */
export class Spring {
    constructor(value, { hz = 2.2, damping = 0.68 } = {}) {
        this.value = value;
        this.to = value;
        this.speed = 0;
        this.omega = 2 * Math.PI * hz;
        this.damping = Math.min(0.999, damping);
        this.wait = 0;
    }

    /** Moves to `to`, after `wait` seconds. */
    go(to, wait = 0) {
        this.to = to;
        this.wait = wait;
        return this;
    }

    jump(to) {
        this.value = this.to = to;
        this.speed = this.wait = 0;
        return this;
    }

    get resting() {
        return this.value === this.to && this.speed === 0;
    }

    /** `dt` seconds later. Returns whether it still moves. */
    step(dt) {
        if (this.resting) return false;
        if (this.wait > 0) {
            this.wait -= dt;
            if (this.wait > 0) return true;
            dt = -this.wait;
            this.wait = 0;
        }
        // The exact solution, so a slow frame cannot make it overshoot more.
        const { omega: w, damping: z } = this;
        const d = w * Math.sqrt(1 - z * z);
        const x = this.value - this.to;
        const b = (this.speed + z * w * x) / d;
        const fall = Math.exp(-z * w * dt);
        const [c, s] = [Math.cos(d * dt), Math.sin(d * dt)];
        const next = fall * (x * c + b * s);
        this.speed = fall * ((b * d - z * w * x) * c - (x * d + z * w * b) * s);
        this.value = this.to + next;
        if (Math.abs(next) < 0.004 * Math.max(1, Math.abs(this.to)) && Math.abs(this.speed) < 0.05 * Math.max(1, Math.abs(this.to)))
            this.jump(this.to);
        return !this.resting;
    }
}

const clamp = (v) => Math.min(1, Math.max(0, v));
export const easeOut = (v) => 1 - (1 - clamp(v)) ** 3;
export const easeInOut = (v) => {
    const u = clamp(v);
    return u < 0.5 ? 4 * u ** 3 : 1 - (2 - 2 * u) ** 3 / 2;
};

/** How long a part is in the air, and how far apart several icons start. */
export const FLY = 0.31;
export const FLY_APART = 0.033;

/**
 * Where a flying part is after `t` seconds: `along` the bar it speeds up and
 * slows down, `across` it leaves fast and lands softly, and it is a little
 * larger halfway. All three are fractions or factors.
 */
export function flight(t) {
    const v = clamp(t / FLY);
    return { along: easeInOut(v), across: easeOut(v), grow: 1 + 0.22 * Math.sin(Math.PI * v), done: v >= 1 };
}
