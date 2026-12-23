// Renders every sound of the tour from the notes below. No recordings, no samples:
// each instrument is a few oscillators and some noise.
//
//   node render-music.js <folder>     writes the .opus files (needs opusenc)
//
// home.opus holds the same eight bars sixteen times in a row. Each time one more
// instrument plays, so the tour can loop the part that fits the rooms seen so far.

import { execFileSync } from 'node:child_process';
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

const SR = 48000;
const NAMES = { C: 0, D: 2, E: 4, F: 5, G: 7, A: 9, B: 11 };
const hz = (n) => {
    const m = /^([A-G])([#b]?)(\d)$/.exec(n);
    const midi = NAMES[m[1]] + (m[2] === '#' ? 1 : m[2] === 'b' ? -1 : 0) + 12 * (Number(m[3]) + 1);
    return 440 * 2 ** ((midi - 69) / 12);
};

// The same noise every run, so the files come out the same.
let seed = 1;
const noise = () => {
    seed = (seed * 1664525 + 1013904223) >>> 0;
    return seed / 2 ** 31 - 1;
};
const TAU = Math.PI * 2;
const saw = (p) => 2 * (p - Math.floor(p + 0.5));
const tri = (p) => 2 * Math.abs(saw(p)) - 1;

/** A stereo track with its own reverb send. */
class Track {
    constructor(seconds) {
        this.n = Math.ceil(seconds * SR);
        this.dry = [new Float32Array(this.n), new Float32Array(this.n)];
        this.wet = [new Float32Array(this.n), new Float32Array(this.n)];
    }

    /** Adds `fn(t)` (t in seconds from the start of the note) for `length` seconds. */
    add(at, length, pan, send, fn) {
        const from = Math.round(at * SR);
        const l = Math.cos((pan + 1) * Math.PI / 4), r = Math.sin((pan + 1) * Math.PI / 4);
        const end = Math.min(this.n - from, Math.ceil(length * SR));
        for (let i = 0; i < end; i++) {
            const v = fn(i / SR);
            this.dry[0][from + i] += v * l;
            this.dry[1][from + i] += v * r;
            this.wet[0][from + i] += v * l * send;
            this.wet[1][from + i] += v * r * send;
        }
    }
}

const env = (t, attack, decay) => (t < attack ? t / attack : Math.exp(-(t - attack) * 5 / decay));
/** Held at 1 from the attack to `hold`, then released. */
const gate = (t, attack, hold, release) =>
    (t < attack ? t / attack : t < hold ? 1 : Math.exp(-(t - hold) * 5 / release));
const lowpass = () => {
    let a = 0, b = 0;
    return (x, f) => {
        const k = 1 - Math.exp(-TAU * Math.min(f, SR * 0.45) / SR);
        a += (x - a) * k;
        b += (a - b) * k;
        return b;
    };
};
const bandpass = () => {
    let low = 0, band = 0;
    return (x, f, q) => {
        const k = 2 * Math.sin(Math.PI * Math.min(f, SR / 6) / SR);
        low += k * band;
        const high = x - low - band / q;
        band += k * high;
        return band;
    };
};

// (track, seconds, hertz, seconds held, loudness, pan)
const PLAY = {
    nylon(k, at, f, d, v, p) {
        const lp = lowpass(), len = Math.max(0.5, d * 1.5);
        k.add(at, len + 0.3, p, 0.35, (t) => lp(tri(f * t) + 0.35 * saw(f * t) * Math.exp(-t * 40), 700 + 2700 * Math.exp(-t * 9)) * env(t, 0.003, len) * v * 0.5);
    },
    bass(k, at, f, d, v, p) {
        const lp = lowpass(), len = Math.max(0.3, d * 1.3);
        k.add(at, len + 0.2, p, 0.06, (t) => lp(tri(f * t) + 0.7 * Math.sin(TAU * f * t), 260 + 900 * Math.exp(-t * 10)) * env(t, 0.008, len) * v * 0.55);
    },
    vibes(k, at, f, d, v, p) {
        k.add(at, 1.9, p, 0.5, (t) => (Math.sin(TAU * f * t) * (1 + 0.12 * Math.sin(TAU * 5 * t)) * env(t, 0.004, 1.6) + 0.35 * Math.sin(TAU * f * 4 * t) * env(t, 0.002, 0.25)) * v * 0.32);
    },
    glock(k, at, f, d, v, p) {
        k.add(at, 1.5, p, 0.6, (t) => (Math.sin(TAU * f * t) * env(t, 0.002, 1.2) + 0.35 * Math.sin(TAU * f * 2.756 * t) * env(t, 0.002, 0.35) + 0.12 * Math.sin(TAU * f * 5.404 * t) * env(t, 0.001, 0.12)) * v * 0.25);
    },
    marimba(k, at, f, d, v, p) {
        k.add(at, 0.8, p, 0.3, (t) => (Math.sin(TAU * f * t) * env(t, 0.003, 0.55) + 0.4 * Math.sin(TAU * f * 3.93 * t) * env(t, 0.001, 0.1)) * v * 0.45);
    },
    epiano(k, at, f, d, v, p) {
        const len = Math.max(0.6, d * 1.6);
        k.add(at, len + 0.2, p, 0.3, (t) => Math.sin(TAU * f * t + (1.6 * v * Math.exp(-t * 5) + 0.1) * Math.sin(TAU * f * t)) * env(t, 0.004, len) * v * 0.3);
    },
    flute(k, at, f, d, v, p) {
        const bp = bandpass();
        let phase = 0;
        k.add(at, d + 0.35, p, 0.5, (t) => {
            const vib = t > 0.25 ? 0.008 * Math.sin(TAU * 5.1 * t) * Math.min(1, (t - 0.25) * 3) : 0;
            phase += f * (1 + vib - 0.015 * Math.exp(-t * 30)) / SR;
            return (Math.sin(TAU * phase) + 0.18 * tri(phase) + 0.35 * bp(noise(), Math.min(6500, f * 3), 1.2) * 0.2) * gate(t, 0.055, d, 0.2) * v * 0.3;
        });
    },
    strings(k, at, f, d, v, p) {
        const lp = lowpass();
        k.add(at, d + 0.7, p, 0.6, (t) => lp(saw(f * 0.995 * t) + saw(f * t + 0.3) + saw(f * 1.005 * t + 0.6), 1500) * gate(t, 0.3, d, 0.7) * v * 0.09);
    },
    horn(k, at, f, d, v, p) {
        const lp = lowpass();
        k.add(at, d + 0.3, p, 0.35, (t) => lp(saw(f * 0.997 * t) + saw(f * 1.003 * t + 0.2), f * (1.5 + 4 * v * Math.min(1, t * 18)) * (0.75 + 0.25 * Math.exp(-t * 6))) * gate(t, 0.03, d, 0.14) * v * 0.2);
    },
    wah(k, at, f, d, v, p) {
        const bp = bandpass();
        k.add(at, d + 0.15, p, 0.3, (t) => bp(saw(f * (1 - 0.06 * Math.exp(-t * 14)) * t), 500 + 1000 * Math.sin(Math.PI * Math.min(1, t / d)), 3) * gate(t, 0.02, d, 0.1) * v * 0.16);
    },
    rim(k, at, f, d, v, p) {
        const bp = bandpass();
        k.add(at, 0.07, p, 0.25, (t) => (tri(1680 * t) * env(t, 0.001, 0.035) + bp(noise(), 2400, 2) * env(t, 0.001, 0.03)) * v * 0.35);
    },
    shaker(k, at, f, d, v, p) {
        const bp = bandpass();
        k.add(at, 0.11, p, 0.12, (t) => bp(noise(), 7200, 1.1) * env(t, 0.018, 0.06) * v * 0.55);
    },
    kick(k, at, f, d, v, p) {
        let phase = 0;
        k.add(at, 0.35, p, 0.04, (t) => {
            phase += (46 + 90 * Math.exp(-t * 28)) / SR;
            return Math.sin(TAU * phase) * env(t, 0.002, 0.3) * v * 0.6;
        });
    },
    conga(k, at, f, d, v, p) {
        let phase = 0;
        k.add(at, 0.35, p, 0.3, (t) => {
            phase += f * (1 + 0.4 * Math.exp(-t * 45)) / SR;
            return Math.sin(TAU * phase) * env(t, 0.002, 0.28) * v * 0.45;
        });
    },
    clap(k, at, f, d, v, p) {
        const bp = bandpass();
        k.add(at, 0.25, p, 0.5, (t) => bp(noise(), 1500, 1.3) * (t < 0.024 ? (t % 0.012 < 0.006 ? 1 : 0.3) : env(t - 0.024, 0.001, 0.16)) * v * 0.3);
    },
    ride(k, at, f, d, v, p) {
        const bp = bandpass();
        k.add(at, 0.6, p, 0.2, (t) => bp(noise(), 7800, 3) * env(t, 0.001, 0.5) * v * 0.2);
    },
    bell(k, at, f, d, v, p) {
        k.add(at, 2.4, p, 0.55, (t) => (Math.sin(TAU * f * t) * env(t, 0.002, 2.2) + 0.3 * Math.sin(TAU * f * 2.01 * t) * env(t, 0.002, 1.2) + 0.2 * Math.sin(TAU * f * 2.76 * t) * env(t, 0.002, 0.7) + 0.1 * Math.sin(TAU * f * 5.4 * t) * env(t, 0.002, 0.3)) * v * 0.4);
    },
    creak(k, at, f, d, v, p) {
        const bp = bandpass();
        let phase = 0;
        k.add(at, d + 0.1, p, 0.5, (t) => {
            phase += (42 + 54 * Math.sin(Math.PI * Math.min(1, t / d))) / SR;
            return bp(saw(phase), 620 + 880 * t / d, 7) * gate(t, 0.08, d, 0.1) * v * 0.05;
        });
    },
    whoosh(k, at, f, d, v, p) {
        const bp = bandpass();
        k.add(at, d, p, 0.4, (t) => bp(noise(), 260 + (f - 260) * Math.sin(Math.PI * t / d) ** 2, 1.1) * Math.sin(Math.PI * t / d) ** 2 * v * 0.3);
    },
    thud(k, at, f, d, v, p) {
        const lp = lowpass();
        let phase = 0;
        k.add(at, 0.4, p, 0.3, (t) => {
            phase += (38 + 60 * Math.exp(-t * 18)) / SR;
            return (Math.sin(TAU * phase) * env(t, 0.002, 0.32) + lp(noise(), 900) * env(t, 0.001, 0.09)) * v * 0.6;
        });
    },
    clank(k, at, f, d, v, p) {
        k.add(at, 1, p, 0.4, (t) => [[1, 0.2, 0.9], [2.32, 0.14, 0.6], [3.87, 0.1, 0.4], [6.1, 0.06, 0.2]].reduce((s, [m, g, x]) => s + Math.sin(TAU * f * m * t) * g * env(t, 0.001, x), 0) * v);
    },
    jingle(k, at, f, d, v, p) {
        for (let i = 0; i < 9; i++) {
            const x = (noise() + 1) * 0.2, q = 2600 + (noise() + 1) * 1900;
            k.add(at + x, 0.3, p + noise() * 0.3, 0.4, (t) => (Math.sin(TAU * q * t) * env(t, 0.001, 0.2) + 0.5 * Math.sin(TAU * q * 1.52 * t) * env(t, 0.001, 0.1)) * v * 0.1);
        }
    },
    applause(k, at, f, d, v) {
        for (let i = 0; i < d * 90; i++) {
            const x = (noise() + 1) / 2 * d, q = 1650 + noise() * 750, bp = bandpass();
            const a = Math.min(1, x / 0.35) * Math.min(1, (d - x) / (d * 0.6));
            k.add(at + x, 0.06, noise() * 0.8, 0.3, (t) => bp(noise(), q, 1.1) * env(t, 0.001, 0.04) * v * a * 0.3);
        }
    },
};

/** Freeverb: eight combs and four allpasses per side. `loops` keeps the tail of a loop. */
function reverb(track, loops) {
    const combs = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617], passes = [556, 441, 341, 225];
    const out = [];
    for (let c = 0; c < 2; c++) {
        const input = track.wet[c], y = new Float32Array(track.n);
        const C = combs.map((n) => ({ b: new Float32Array(Math.round((n + c * 23) * SR / 44100)), i: 0, s: 0 }));
        const A = passes.map((n) => ({ b: new Float32Array(Math.round((n + c * 23) * SR / 44100)), i: 0 }));
        for (let pass = 0; pass < (loops ? 2 : 1); pass++) {
            for (let i = 0; i < track.n; i++) {
                let s = 0;
                for (const k of C) {
                    const o = k.b[k.i];
                    k.s = o * 0.7 + k.s * 0.3;
                    k.b[k.i] = input[i] * 0.03 + k.s * 0.8;
                    k.i = (k.i + 1) % k.b.length;
                    s += o;
                }
                for (const k of A) {
                    const o = k.b[k.i];
                    k.b[k.i] = s + o * 0.5;
                    k.i = (k.i + 1) % k.b.length;
                    s = o - s;
                }
                y[i] = s;
            }
        }
        out.push(y);
    }
    return out;
}

/** Renders `notes` ([beat, instrument, note or hertz, beats, loudness, pan]). */
function render(notes, bpm, beats, { loop = false, tail = 3 } = {}) {
    const spb = 60 / bpm, seconds = beats * spb;
    const k = new Track(seconds + tail);
    for (const [beat, name, n, d = 0.25, v = 0.7, p = 0] of notes)
        PLAY[name](k, beat * spb, typeof n === 'string' ? hz(n) : n, d * spb, v, p);
    if (loop) {
        // What rings past the last bar belongs on top of the first one.
        const n = Math.round(seconds * SR);
        for (const side of [...k.dry, ...k.wet]) for (let i = n; i < k.n; i++) side[i - n] += side[i];
        k.dry = k.dry.map((s) => s.slice(0, n));
        k.wet = k.wet.map((s) => s.slice(0, n));
        k.n = n;
    }
    const wet = reverb(k, loop);
    return k.dry.map((s, c) => s.map((x, i) => x + wet[c][i]));
}

const loudness = (sides) => {
    let sum = 0;
    for (const s of sides) for (const x of s) sum += x * x;
    return Math.sqrt(sum / (sides[0].length * 2));
};
/** One gain for the whole track, then a soft limit on the few peaks above it. */
function level(sides, rms) {
    const g = rms / loudness(sides);
    return sides.map((s) => s.map((x) => {
        const y = x * g, a = Math.abs(y);
        return a < 0.7 ? y : Math.sign(y) * (0.7 + 0.28 * Math.tanh((a - 0.7) / 0.28));
    }));
}

// --- the notes ---------------------------------------------------------------

const CHORDS = {
    D: ['F#3', 'A3', 'C#4', 'E4'], B7: ['D#3', 'A3', 'B3', 'F#4'], Em: ['G3', 'B3', 'D4', 'F#4'],
    A7: ['G3', 'B3', 'C#4', 'F#4'], Fm: ['A3', 'C#4', 'E4', 'G#4'], Gm: ['G3', 'Bb3', 'D4', 'E4'],
};
const ROOTS = { D: ['D2', 'A2'], B7: ['B2', 'F#2'], Em: ['E2', 'B2'], A7: ['A2', 'E2'], Fm: ['F#2', 'C#3'], Gm: ['G2', 'D3'] };
const HOME = ['D', 'Gm', 'D', 'B7', 'Em', 'A7', 'Fm', 'B7'];

const guitar = (bars, from = 0, v = 1) => bars.flatMap((c, i) => (i % 2 ? [0.5, 2, 3.5] : [0, 1.5, 3]).flatMap((x) =>
    CHORDS[c].map((n, k) => [from + i * 4 + x + k * 0.014, 'nylon', n, 0.6, 0.42 * v, -0.28 + k * 0.07])));
const bass = (bars, from = 0, v = 1) => bars.flatMap((c, i) => {
    const b = from + i * 4, [root, fifth] = ROOTS[c];
    return [[b, 'bass', root, 1.4, 0.85 * v], [b + 1.5, 'bass', fifth, 0.4, 0.6 * v],
        [b + 2, 'bass', fifth, 1.4, 0.75 * v], [b + 3.5, 'bass', root, 0.4, 0.55 * v]];
});
const shaker = (bars, from = 0, v = 1) => Array.from({ length: bars * 8 }, (_, k) =>
    [from + k / 2, 'shaker', 0, 0, (k % 2 ? 0.42 : 0.26) * v, 0.4]);
const rim = (bars, from = 0, v = 1) => Array.from({ length: bars }, (_, i) =>
    (i % 2 ? [1, 2.5] : [0, 1.5, 3]).map((x) => [from + i * 4 + x, 'rim', 0, 0, 0.36 * v, 0.25])).flat();
const line = (name, v, pan, notes, from = 0) => notes.map(([b, n, d]) => [from + b, name, n, d, v, pan]);
const every = (fn) => HOME.flatMap((c, i) => fn(CHORDS[c], i * 4, i));
const up = (n, by) => n.replace(/\d$/, (o) => Number(o) + by);

// One entry per room seen, in the order they join.
const LAYERS = [
    guitar(HOME),
    bass(HOME),
    shaker(8),
    line('vibes', 0.5, 0.3, [[1, 'F#5', 1], [2.5, 'A5', 1], [5, 'Bb5', 1], [6.5, 'G5', 1], [9, 'A5', 1], [10.5, 'E5', 1],
        [13, 'F#5', 0.5], [13.5, 'D#5', 1], [17, 'G5', 1], [18, 'B5', 1], [21, 'C#6', 1], [22.5, 'B5', 1],
        [25, 'A5', 1], [26.5, 'G#5', 1], [29, 'F#5', 1], [30, 'A5', 1]]),
    rim(8),
    every((c, b) => [1, 2.5].flatMap((x) => c.slice(1).map((n, k) => [b + x, 'epiano', n, 0.5, 0.36, 0.32 - k * 0.06]))),
    every((c, b) => [[b, 'kick', 0, 0, 0.6], [b + 1.5, 'kick', 0, 0, 0.35], [b + 2, 'kick', 0, 0, 0.55], [b + 3.5, 'kick', 0, 0, 0.3]]),
    line('flute', 0.42, -0.25, [[3, 'E5', 0.5], [3.5, 'F#5', 2], [7.5, 'D5', 1.5], [11.5, 'C#5', 0.5], [12, 'D#5', 1.4],
        [15, 'A5', 0.5], [15.5, 'B5', 2.5], [19.5, 'A5', 0.5], [20, 'G5', 1.5], [23.5, 'E5', 0.5], [24, 'C#5', 1.5], [27.5, 'B4', 0.5], [28, 'D#5', 2]]),
    every((c, b) => c.slice(0, 3).map((n, k) => [b, 'strings', up(n, 1), 3.8, 0.5, -0.5 + k * 0.5])),
    every((c, b) => [0, 1, 2, 3, 2, 1, 3, 2].map((k, i) => [b + i / 2, 'marimba', up(c[k], 1), 0.2, i % 2 ? 0.2 : 0.3, -0.45])),
    every((c, b, i) => (i % 2 ? [[b + 2, 3], [b + 2.5, 2], [b + 3, 1]] : [[b + 3.5, 3]]).map(([at, k]) => [at, 'glock', up(c[k], 2), 0.5, 0.3, 0.5])),
    every((c, b) => [[b + 1, 'clap', 0, 0, 0.3, -0.1], [b + 3, 'clap', 0, 0, 0.36, 0.1]]),
    line('wah', 0.62, 0.15, [[7, 'D4', 0.35], [7.5, 'Bb3', 0.45], [15, 'F#4', 0.3], [15.33, 'D#4', 0.3], [15.66, 'B3', 0.4],
        [23, 'C#4', 0.35], [23.5, 'A3', 0.45], [31, 'A3', 0.3], [31.33, 'B3', 0.3], [31.66, 'D#4', 0.3]]),
    every((c, b) => [[0.5, 210], [1, 210], [1.75, 160], [2.5, 210], [3, 160], [3.5, 250]].map(([x, f], i) => [b + x, 'conga', f, 0, 0.26 + (i % 3) * 0.06, -0.35])),
    every((c, b, i) => (i % 4 === 3 ? [0, 0.5, 1.5] : i % 2 ? [2.5] : []).flatMap((x) => c.slice(1).map((n, k) => [b + x, 'horn', up(n, 1), 0.35, 0.36, -0.3 + k * 0.3]))),
    [...Array.from({ length: 32 }, (_, k) => [k, 'ride', 0, 0, k % 2 ? 0.5 : 0.3, 0.3]), [30, 'bell', 'F#5', 1, 0.3], [31, 'bell', 'D5', 1, 0.3]],
];
const HOME_BPM = 112, HOME_BEATS = 32;

// 100 beats a minute: one bar is 2.4 s, and every shot of the opening is one bar.
// The bell rings in the first bar, the last chord lands on the floor plan.
const TUNE = [[4, 'A5', 1.4], [5.5, 'F#5', 0.45], [6, 'E5', 0.45], [6.5, 'F#5', 1.2], [8, 'B5', 0.95], [9, 'A5', 0.45], [9.5, 'F#5', 0.9], [10.5, 'D#5', 1.2],
    [12, 'G5', 0.95], [13, 'B5', 0.45], [13.5, 'D6', 1.1], [15, 'C#6', 0.9], [16, 'B5', 0.95], [17, 'G5', 0.45], [17.5, 'A5', 0.45], [18, 'C#6', 0.9], [19, 'E6', 0.9]];
const OPENING = [
    [0, 'bell', 'F#5', 1, 0.8], [0.75, 'bell', 'D5', 1, 0.8], [1.9, 'creak', 0, 1.4, 1], [2.4, 'whoosh', 3000, 1.5, 0.7],
    ...guitar(['D', 'B7', 'Em', 'A7'], 4), ...bass(['D', 'B7', 'Em', 'A7'], 4), ...shaker(4, 4), ...rim(4, 4),
    ...line('flute', 0.85, -0.1, TUNE), ...line('vibes', 0.42, 0.35, TUNE.filter((_, i) => i % 3 === 0)),
    ...[7.4, 11.4, 15.4].map((b) => [b, 'whoosh', 2600, 1, 0.5]),
    ...[12.5, 13, 13.5].map((b, i) => [b, 'thud', 0, 0, 0.3 + i * 0.05]), [14.5, 'clank', 420, 0.3, 0.25],
    ...CHORDS.D.map((n, k) => [20 + k * 0.05, 'nylon', n, 3, 0.7, -0.2 + k * 0.1]), [20, 'bass', 'D2', 3, 0.9],
    ...['D5', 'F#5', 'A5', 'C#6', 'E6'].map((n, k) => [20 + k * 0.2, 'vibes', n, 1, 0.6, 0.3 - k * 0.1]),
    ...['D6', 'A5', 'F#5'].map((n, k) => [20 + k * 0.02, 'flute', n, 2, 0.45, k * 0.2 - 0.2]),
];
const SOLD = [
    ...guitar(['D', 'B7', 'Em', 'A7'], 0), ...bass(['D', 'B7', 'Em', 'A7'], 0), ...shaker(4), ...rim(4),
    ...line('flute', 0.85, -0.1, TUNE.map(([b, n, d]) => [b - 4, n, d])), ...line('horn', 0.4, 0.2, TUNE.filter((_, i) => i % 2 === 0).map(([b, n, d]) => [b - 4, up(n, -1), d])),
    ...CHORDS.D.map((n, k) => [16 + k * 0.05, 'nylon', n, 3, 0.7]), [16, 'bass', 'D2', 3, 0.9],
    ...['D5', 'F#5', 'A5', 'D6'].map((n, k) => [16 + k * 0.25, 'vibes', n, 1, 0.6]), [0, 'applause', 0, 9, 0.5],
];
const EFFECTS = {
    step: [[0, 'vibes', 'A5', 0.3, 0.7]],
    done: [[0, 'vibes', 'A5', 0.4, 0.7], [0.15, 'vibes', 'D6', 0.5, 0.7], [0.1, 'jingle', 0, 0.4, 0.8]],
    stamp: [[0, 'thud', 0, 0, 1], [0.01, 'clank', 260, 0.3, 0.4]],
    door: [[0, 'creak', 0, 0.6, 0.9], [0.1, 'whoosh', 2200, 0.7, 0.6]],
    keys: [[0, 'jingle', 0, 0.4, 1], [0.35, 'jingle', 0, 0.4, 0.6]],
};

// --- files -------------------------------------------------------------------

function wav(sides) {
    const n = sides[0].length, data = Buffer.alloc(44 + n * 4);
    data.write('RIFF', 0); data.writeUInt32LE(36 + n * 4, 4); data.write('WAVEfmt ', 8);
    data.writeUInt32LE(16, 16); data.writeUInt16LE(1, 20); data.writeUInt16LE(2, 22); data.writeUInt32LE(SR, 24);
    data.writeUInt32LE(SR * 4, 28); data.writeUInt16LE(4, 32); data.writeUInt16LE(16, 34);
    data.write('data', 36); data.writeUInt32LE(n * 4, 40);
    for (let i = 0; i < n; i++) for (let c = 0; c < 2; c++)
        data.writeInt16LE(Math.round(Math.max(-1, Math.min(1, sides[c][i])) * 32767), 44 + i * 4 + c * 2);
    return data;
}

const out = process.argv[2] ?? fileURLToPath(new URL('../sounds', import.meta.url));
const scratch = mkdtempSync(join(tmpdir(), 'tour-music-'));
// The files in there take 60 MB. This also runs after an error.
process.on('exit', () => rmSync(scratch, { recursive: true, force: true }));
function save(name, sides, kbit) {
    const file = join(scratch, `${name}.wav`);
    writeFileSync(file, wav(sides));
    // A fixed serial number keeps the file the same from run to run.
    execFileSync('opusenc', ['--quiet', '--bitrate', `${kbit}`, '--serial', '1', '--discard-comments', '--discard-pictures', file, join(out, `${name}.opus`)]);
    console.log(`${name}: ${(sides[0].length / SR).toFixed(2)} s, loudness ${(20 * Math.log10(loudness(sides))).toFixed(1)} dB`);
}

const parts = LAYERS.map((layer) => render(layer, HOME_BPM, HOME_BEATS, { loop: true }));
const n = parts[0][0].length;
const home = [new Float32Array(n * parts.length), new Float32Array(n * parts.length)];
for (let k = 0; k < parts.length; k++) {
    const mix = [0, 1].map((c) => Float32Array.from({ length: n }, (_, i) => parts.slice(0, k + 1).reduce((s, p) => s + p[c][i], 0)));
    level(mix, 0.075 + 0.0017 * k).forEach((s, c) => home[c].set(s, k * n));
}
save('home', home, 56);
save('opening', level(render(OPENING, 100, 20, { tail: 3.4 }), 0.1), 72);
save('sold', level(render(SOLD, 126, 16, { tail: 4 }), 0.1), 64);
for (const [name, notes] of Object.entries(EFFECTS)) save(name, render(notes, 60, 0.5, { tail: 2 }), 48);
