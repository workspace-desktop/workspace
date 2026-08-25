#!/usr/bin/env -S gjs -m
//
// the-intro — the session intro animation, and a way to watch it without logging out.
//
// The shipped intro is one rasterised word fading in (the-core/src/overlay.rs, the boot
// splash). These are three longer ones. Each is a pure function of elapsed time, so the
// same description can drive this preview window today and the compositor's own
// renderer later without the timing being reinvented.
//
// Preview:
//   gjs -m intro.js                  cycle all three
//   gjs -m intro.js --style letters  one of: letters, switcher, sweep
//   gjs -m intro.js --loop           keep repeating
//
// Space replays, Left and Right change style, Escape quits.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';
import PangoCairo from 'gi://PangoCairo';

const WORD = 'Workspace';
/** The length a style runs unless it says otherwise. */
export const DURATION_MS = 2600;
export const STYLES = ['letters', 'switcher', 'sweep'];
/**
 * Per-style length. The first two are the same beat and stay comparable; sweep is
 * longer because it does one more thing at the end, and cutting the new beat out of
 * the old budget would have meant hurrying the part that already worked.
 */
export const STYLE_MS = { letters: 2600, switcher: 2600, sweep: 3800 };
export const durationFor = (name) => STYLE_MS[name] || DURATION_MS;

// Colours match the shipped splash: near-black behind a warm off-white wordmark.
export const BG = [0.055, 0.055, 0.07];
const FG = [214 / 255, 212 / 255, 224 / 255];
const ACCENT = [0.36, 0.55, 0.98];

const argv = ARGV;
const argOf = (name, dflt) => {
    const i = argv.indexOf(name);
    return i >= 0 && argv[i + 1] !== undefined ? argv[i + 1] : dflt;
};
const LOOP = argv.includes('--loop');
let style = argOf('--style', null);
let cycling = style === null;
let styleIndex = Math.max(0, STYLES.indexOf(style || STYLES[0]));

/** Ease-out cubic. Fast to start, settles gently, which reads as deliberate. */
const easeOut = (x) => 1 - Math.pow(1 - Math.max(0, Math.min(1, x)), 3);
/** Ease-in-out, for motion that starts and stops in place. */
const easeInOut = (x) => {
    const c = Math.max(0, Math.min(1, x));
    return c < 0.5 ? 4 * c * c * c : 1 - Math.pow(-2 * c + 2, 3) / 2;
};
/** Progress of one slice of the whole, clamped. Slice i of n, with overlap. */
const stagger = (t, i, n, overlap = 0.55) => {
    const span = 1 / (n - (n - 1) * overlap);
    const start = i * span * (1 - overlap);
    return Math.max(0, Math.min(1, (t - start) / span));
};

/**
 * Per-glyph geometry for WORD at this size, measured once per draw.
 * Pango gives the real advance widths, so the square in `switcher` lands on the
 * letters rather than on an even split of the width.
 */
// One layout per (size, text) rather than a fresh one per glyph per frame. At 60fps the
// old shape allocated ten Pango layouts every frame purely to draw nine letters.
const _glyphCache = new Map();
function glyphLayout(cr, fontDesc, ch, size) {
    const key = `${size}:${ch}`;
    let l = _glyphCache.get(key);
    if (!l) {
        l = PangoCairo.create_layout(cr);
        l.set_font_description(fontDesc);
        l.set_text(ch, -1);
        _glyphCache.set(key, l);
    }
    return l;
}

export function glyphs(cr, width, height) {
    const layout = PangoCairo.create_layout(cr);
    const size = Math.round(Math.min(width * 0.085, height * 0.18));
    layout.set_font_description(Pango.FontDescription.from_string(`Cantarell Light ${size}px`));
    layout.set_text(WORD, -1);
    const [, logical] = layout.get_pixel_extents();
    const originX = (width - logical.width) / 2;
    const originY = (height - logical.height) / 2;

    const out = [];
    const iter = layout.get_iter();
    let i = 0;
    do {
        const r = iter.get_char_extents();
        out.push({
            ch: WORD[i],
            x: originX + r.x / Pango.SCALE,
            y: originY + r.y / Pango.SCALE,
            w: r.width / Pango.SCALE,
            h: r.height / Pango.SCALE,
        });
        i++;
    } while (iter.next_char() && i < WORD.length);

    return { layout, size, originX, originY, box: logical, cells: out };
}

export function setColour(cr, [r, g, b], a = 1) {
    cr.setSourceRGBA(r, g, b, a);
}

/** Rounded rectangle path. cairo has no primitive for it. */
function roundRect(cr, x, y, w, h, r) {
    const rr = Math.min(r, w / 2, h / 2);
    cr.newSubPath();
    cr.arc(x + w - rr, y + rr, rr, -Math.PI / 2, 0);
    cr.arc(x + w - rr, y + h - rr, rr, 0, Math.PI / 2);
    cr.arc(x + rr, y + h - rr, rr, Math.PI / 2, Math.PI);
    cr.arc(x + rr, y + rr, rr, Math.PI, 1.5 * Math.PI);
    cr.closePath();
}

/**
 * letters — each glyph rises a little and fades in, left to right.
 * The plainest of the three, and the one most likely to survive being watched
 * every single login.
 */
export function drawLetters(cr, g, t) {
    const n = g.cells.length;
    for (let i = 0; i < n; i++) {
        const p = easeOut(stagger(t, i, n));
        if (p <= 0) continue;
        const c = g.cells[i];
        const rise = (1 - p) * g.size * 0.35;
        cr.save();
        setColour(cr, FG, p);
        cr.moveTo(c.x, c.y + rise);
        PangoCairo.show_layout(cr, glyphLayout(cr, g.layout.get_font_description(), c.ch, g.size));
        cr.restore();
    }
}

/**
 * switcher — a rounded square travels along the word and each letter it passes
 * stays lit behind it, the way the workspace switcher slides between workspaces.
 * The square overshoots slightly at the end and settles, so it reads as motion
 * with weight rather than a marker being teleported.
 */
export function drawSwitcher(cr, g, t) {
    const n = g.cells.length;
    // The square spends the first 80% travelling, then fades out.
    const travel = easeInOut(Math.min(1, t / 0.8));
    const head = travel * n;

    for (let i = 0; i < n; i++) {
        const c = g.cells[i];
        // Lit once the square reaches this letter, then held. The +0.85 means the
        // letter currently under the square is already visible through it: the square
        // reveals as it passes rather than covering the thing it is revealing.
        const lit = Math.max(0, Math.min(1, head - i + 0.85));
        if (lit <= 0) continue;
        cr.save();
        setColour(cr, FG, easeOut(lit));
        cr.moveTo(c.x, c.y);
        PangoCairo.show_layout(cr, glyphLayout(cr, g.layout.get_font_description(), c.ch, g.size));
        cr.restore();
    }

    if (t < 0.95) {
        // Interpolate between letter cells so the square tracks real advances.
        const idx = Math.min(n - 1, Math.floor(head));
        const frac = Math.min(1, head - idx);
        const a = g.cells[idx];
        const b = g.cells[Math.min(n - 1, idx + 1)];
        const pad = g.size * 0.18;
        const x = a.x + (b.x - a.x) * frac - pad;
        const w = a.w + (b.w - a.w) * frac + pad * 2;
        const h = g.box.height + pad;
        const y = g.originY - pad / 2;
        const fade = t < 0.8 ? 1 : 1 - (t - 0.8) / 0.15;
        cr.save();
        setColour(cr, ACCENT, 0.28 * fade);
        roundRect(cr, x, y, w, h, g.size * 0.22);
        cr.fill();
        setColour(cr, ACCENT, 0.85 * fade);
        cr.setLineWidth(Math.max(1.5, g.size * 0.035));
        roundRect(cr, x, y, w, h, g.size * 0.22);
        cr.stroke();
        cr.restore();
    }
}

/**
 * The beats of `sweep`, in milliseconds along its own timeline.
 *
 * Written as times rather than fractions of t because this style is a SEQUENCE —
 * cross, settle, hold, leave — and "hold for half a second" has to survive being read
 * later. As fractions of a total that has already changed once, it would not.
 */
const SWEEP = {
    travelEnd: 1872,   // the band of light has crossed and gone
    settleFrom: 1430,  // the wordmark starts coming up to full
    settleTo: 2600,    // ...and is fully lit
    lightOut: 2392,    // the last of the moving light has faded
    holdTo: 3100,      // it simply rests here, about half a second
    // and from there to the end it swells and fades, which is the handover.
};

/**
 * sweep — a band of light crosses the screen and the word is only visible inside it,
 * the wordmark settles, rests, then grows and fades away.
 *
 * The exit is the point of the last beat: the wordmark does not cut, it opens out and
 * dissolves, so the wallpaper behind arrives THROUGH it rather than after it. Quiet,
 * and it suits the cosmic wallpapers better than either of the others.
 */
export function drawSweep(cr, g, t) {
    const total = STYLE_MS.sweep;
    const ms = t * total;
    const width = g.box.width;
    const band = width * 0.5;
    const pos = easeInOut(Math.min(1, ms / SWEEP.travelEnd));
    const centre = g.originX - band + pos * (width + band * 2);
    // Once the band has gone by, the wordmark rises to full and stays.
    const settle = easeOut((ms - SWEEP.settleFrom) / (SWEEP.settleTo - SWEEP.settleFrom));
    // The exit, after the hold. Both easings clamp, so this is 0 for the whole
    // sweep and the whole hold, and the code above is untouched by it.
    const exit = easeInOut((ms - SWEEP.holdTo) / (total - SWEEP.holdTo));
    const alpha = 1 - exit;

    cr.save();
    if (exit > 0) {
        // Scaled about the CENTRE of the wordmark. Scaling about the origin would
        // walk it down and to the right as it grew, which reads as sliding away
        // rather than as opening out.
        const s = 1 + 0.3 * exit;
        const cx = g.originX + g.box.width / 2;
        const cy = g.originY + g.box.height / 2;
        cr.translate(cx, cy);
        cr.scale(s, s);
        cr.translate(-cx, -cy);
    }

    // Base: the word at rest, dim at first.
    cr.save();
    cr.moveTo(g.originX, g.originY);
    setColour(cr, FG, (0.12 + 0.88 * settle) * alpha);
    PangoCairo.show_layout(cr, g.layout);
    cr.restore();

    // The light itself is painted THROUGH the glyphs: the gradient is the paint source
    // for the text, so only the letters inside the band brighten. Drawing a lit
    // rectangle instead put a grey box on screen with visible edges, which read as a
    // rendering artefact rather than as light.
    if (ms < SWEEP.lightOut) {
        const fade = 1 - settle * 0.85;
        const grad = new imports.cairo.LinearGradient(centre - band / 2, 0, centre + band / 2, 0);
        grad.addColorStopRGBA(0.0, 1, 1, 1, 0);
        grad.addColorStopRGBA(0.35, ACCENT[0] + 0.35, ACCENT[1] + 0.3, 1, 0.55 * fade);
        grad.addColorStopRGBA(0.5, 1, 1, 1, 0.95 * fade);
        grad.addColorStopRGBA(0.65, ACCENT[0] + 0.35, ACCENT[1] + 0.3, 1, 0.55 * fade);
        grad.addColorStopRGBA(1.0, 1, 1, 1, 0);
        cr.save();
        cr.moveTo(g.originX, g.originY);
        cr.setSource(grad);
        PangoCairo.show_layout(cr, g.layout);
        cr.restore();
    }
    cr.restore();
}

export const DRAW = { letters: drawLetters, switcher: drawSwitcher, sweep: drawSweep };

const app = new Gtk.Application({
    application_id: 'org.theshell.IntroPreview',
    flags: Gio.ApplicationFlags.NON_UNIQUE,
});

app.connect('activate', () => {
    const win = new Gtk.ApplicationWindow({
        application: app,
        title: 'Intro preview',
        default_width: 1280,
        default_height: 720,
    });

    let startedAt = GLib.get_monotonic_time();
    const area = new Gtk.DrawingArea({ hexpand: true, vexpand: true });

    const label = new Gtk.Label({ label: '' });
    label.add_css_class('dim-label');

    area.set_draw_func((_a, cr, width, height) => {
        setColour(cr, BG);
        cr.paint();
        if (width < 40 || height < 40) return;

        let name = STYLES[styleIndex];
        let total = durationFor(name);
        const elapsed = (GLib.get_monotonic_time() - startedAt) / 1000;
        let t = elapsed / total;
        if (t >= 1) {
            if (LOOP || cycling) {
                startedAt = GLib.get_monotonic_time();
                if (cycling) {
                    styleIndex = (styleIndex + 1) % STYLES.length;
                    // Re-read both: the style that just came up may run for a different
                    // length, and timing its first frame against the previous style's
                    // total would start it partway in.
                    name = STYLES[styleIndex];
                    total = durationFor(name);
                }
                t = 0;
            } else {
                t = 1;
                ticking = false;   // finished and not looping: stop repainting
                ended = true;
            }
        }
        const g = glyphs(cr, width, height);
        DRAW[name](cr, g, t);
        // Say what the last frame IS. sweep ends by fading out, so watching it once
        // leaves an empty screen — correct, and indistinguishable from a crash unless
        // something says so. In a real session the wallpaper arrives here.
        label.set_label(`${name}   ${Math.round(t * total)}ms / ${total}ms` +
            `   ${cycling ? 'cycling all three' : 'single style'}` +
            `${ended ? '   ended (the wallpaper appears here)   space replays' : ''}`);
    });

    // 60fps while previewing. The compositor drives its own frame clock; this is only
    // so the preview does not stutter.
    // Redraw only while something is moving. A finished, static frame was being
    // repainted 60 times a second forever.
    let ticking = true;
    let ended = false;
    const tick = () => {
        if (!ticking) return GLib.SOURCE_REMOVE;
        area.queue_draw();
        return GLib.SOURCE_CONTINUE;
    };
    const restart = () => {
        startedAt = GLib.get_monotonic_time();
        ended = false;
        if (!ticking) {
            ticking = true;
            GLib.timeout_add(GLib.PRIORITY_DEFAULT, 16, tick);
        }
    };
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 16, tick);

    const keys = new Gtk.EventControllerKey();
    keys.connect('key-pressed', (_c, keyval) => {
        if (keyval === Gdk.KEY_Escape || keyval === Gdk.KEY_q) {
            win.close();
            return true;
        }
        if (keyval === Gdk.KEY_space) {
            restart();
            return true;
        }
        if (keyval === Gdk.KEY_Right || keyval === Gdk.KEY_Left) {
            cycling = false;
            const d = keyval === Gdk.KEY_Right ? 1 : STYLES.length - 1;
            styleIndex = (styleIndex + d) % STYLES.length;
            restart();
            return true;
        }
        return false;
    });
    win.add_controller(keys);

    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    box.append(area);
    const bar = new Gtk.Box({ spacing: 12, margin_top: 6, margin_bottom: 6,
                              margin_start: 12, margin_end: 12 });
    bar.append(label);
    const help = new Gtk.Label({
        label: 'Space replays   Left/Right changes style   Esc quits',
        hexpand: true, halign: Gtk.Align.END,
    });
    help.add_css_class('dim-label');
    bar.append(help);
    box.append(bar);
    win.set_child(box);
    win.present();
});

if (!GLib.getenv('THESHELL_INTRO_IMPORT')) app.run([]);
