#!/usr/bin/env -S gjs -m
//
// workspace-intro: the session intro animations, and a way to watch them without logging out.
//
// The compositor plays the intro at login (desktop/workspace-core/src/intro.rs). That code is a
// port of the time functions in this file, with the same numbers, so this preview
// shows what a login shows. Change one and change the other. The Settings
// Appearance page starts this preview for the style it has selected.
//
// Preview:
//   gjs -m intro.js                  cycle all four
//   gjs -m intro.js --style sweep    one of: wordmark, letters, switcher, sweep
//   gjs -m intro.js --loop           keep repeating
//
// Space replays, Left and Right change style, Escape quits.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';
import PangoCairo from 'gi://PangoCairo';
import cairo from 'cairo';

const WORD = 'Workspace';
export const STYLES = ['wordmark', 'letters', 'switcher', 'sweep'];
const STYLE_MS = { wordmark: 1600, letters: 2000, switcher: 2400, sweep: 3000 };
const durationFor = (name) => STYLE_MS[name];

// The compositor's cover colour, which is also its clear colour (intro.rs COVER).
export const BG = [0.1, 0.1, 0.1];
const FG = [214 / 255, 212 / 255, 224 / 255];
const ACCENT = [0.36, 0.55, 0.98];

const clamp01 = (x) => Math.max(0, Math.min(1, x));
const easeOut = (x) => 1 - Math.pow(1 - clamp01(x), 3);
const easeInOut = (x) => {
    const c = clamp01(x);
    return c < 0.5 ? 4 * c * c * c : 1 - Math.pow(-2 * c + 2, 3) / 2;
};
// Ease-out with a small overshoot, for the switcher square's arrival.
const easeOutBack = (x, k = 0.9) => {
    const c = clamp01(x) - 1;
    return 1 + (k + 1) * c * c * c + k * c * c;
};
const stagger = (t, i, n, overlap = 0.55) => {
    const span = 1 / (n - (n - 1) * overlap);
    const start = i * span * (1 - overlap);
    return clamp01((t - start) / span);
};
// The shared exit: every style fades out over its last `ms` milliseconds.
const exitAlpha = (msNow, total, ms) => 1 - easeInOut((msNow - (total - ms)) / ms);

// Glyph positions stay fractional, like the compositor's textures. Rounded
// positions snap each glyph to whole pixels, which reads as jitter when text
// moves slowly.
const _layouts = new Map();
function layoutFor(cr, desc, text) {
    const key = `${desc.to_string()}|${text}`;
    let l = _layouts.get(key);
    if (!l) {
        l = PangoCairo.create_layout(cr);
        l.get_context().set_round_glyph_positions(false);
        l.context_changed();
        l.set_font_description(desc);
        l.set_text(text, -1);
        _layouts.set(key, l);
    }
    return l;
}

export function glyphs(cr, width, height, style) {
    // The wordmark stays a quiet label; the longer styles are the event.
    const size = style === 'wordmark'
        ? Math.round(height * 0.06)
        : Math.round(Math.min(width * 0.085, height * 0.18));
    const desc = Pango.FontDescription.from_string(`Cantarell Light ${size}px`);
    const layout = layoutFor(cr, desc, WORD);
    const [, logical] = layout.get_pixel_extents();
    const originX = (width - logical.width) / 2;
    const originY = (height - logical.height) / 2;
    const cells = [];
    const iter = layout.get_iter();
    let i = 0;
    do {
        const r = iter.get_char_extents();
        cells.push({ ch: WORD[i], x: originX + r.x / Pango.SCALE, y: originY + r.y / Pango.SCALE,
            w: r.width / Pango.SCALE, h: r.height / Pango.SCALE });
        i++;
    } while (iter.next_char() && i < WORD.length);
    return { layout, desc, size, originX, originY, box: logical, cells, W: width, H: height };
}

export function setColour(cr, [r, g, b], a = 1) {
    cr.setSourceRGBA(r, g, b, a);
}

function roundRect(cr, x, y, w, h, r) {
    const rr = Math.min(r, w / 2, h / 2);
    cr.newSubPath();
    cr.arc(x + w - rr, y + rr, rr, -Math.PI / 2, 0);
    cr.arc(x + w - rr, y + h - rr, rr, 0, Math.PI / 2);
    cr.arc(x + rr, y + h - rr, rr, Math.PI / 2, Math.PI);
    cr.arc(x + rr, y + rr, rr, Math.PI, 1.5 * Math.PI);
    cr.closePath();
}

function word(cr, g, alpha) {
    setColour(cr, FG, alpha);
    cr.moveTo(g.originX, g.originY);
    PangoCairo.show_layout(cr, g.layout);
}

/** wordmark: eased fade in, a short rest, eased fade out. */
function drawWordmark(cr, g, t) {
    const total = STYLE_MS.wordmark;
    const ms = t * total;
    const a = easeOut(ms / 450) * exitAlpha(ms, total, 450);
    if (a > 0) word(cr, g, a);
}

/** letters: each glyph rises a little and fades in, left to right; then the word fades. */
function drawLetters(cr, g, t) {
    const total = STYLE_MS.letters;
    const ms = t * total;
    const n = g.cells.length;
    const out = exitAlpha(ms, total, 450);
    // The stagger runs over the first 1300 ms; the word then rests until the exit.
    const st = ms / 1300;
    for (let i = 0; i < n; i++) {
        const p = easeOut(stagger(st, i, n));
        if (p <= 0) continue;
        const c = g.cells[i];
        const rise = (1 - p) * g.size * 0.12;
        setColour(cr, FG, p * out);
        cr.moveTo(c.x, c.y + rise);
        PangoCairo.show_layout(cr, layoutFor(cr, g.desc, c.ch));
    }
}

/** switcher: a rounded square travels along the word, lighting each letter it passes. */
function drawSwitcher(cr, g, t) {
    const total = STYLE_MS.switcher;
    const ms = t * total;
    const n = g.cells.length;
    const TRAVEL = 1500;
    // Ease in, then arrive with a slight overshoot that settles on the last letter.
    const u = clamp01(ms / TRAVEL);
    const travel = u < 0.5 ? easeInOut(u) : 0.5 + 0.5 * easeOutBack((u - 0.5) * 2, 0.6);
    const head = travel * n;
    const out = exitAlpha(ms, total, 400);

    for (let i = 0; i < n; i++) {
        const lit = clamp01(head - i + 0.85);
        if (lit <= 0) continue;
        const c = g.cells[i];
        setColour(cr, FG, easeOut(lit) * out);
        cr.moveTo(c.x, c.y);
        PangoCairo.show_layout(cr, layoutFor(cr, g.desc, c.ch));
    }

    // One fixed-size square whose centre follows the letter centres. A width
    // that followed each glyph made it pulse between the wide W and the narrow r.
    const fade = 1 - easeInOut((ms - TRAVEL) / 350);
    if (fade > 0) {
        // Centre of letter 0 at the start, of the last letter at rest; the
        // overshoot carries it a little past and back.
        const pos = Math.max(0, travel * (n - 1));
        const idx = Math.min(n - 2, Math.floor(pos));
        const frac = pos - idx;
        const a = g.cells[idx];
        const b = g.cells[idx + 1];
        const cx = a.x + a.w / 2 + (b.x + b.w / 2 - (a.x + a.w / 2)) * frac;
        const pad = g.size * 0.16;
        const h = g.box.height + pad;
        // Wide enough for the widest letter (the W), so no glyph pokes out.
        const w = Math.max(...g.cells.map((c) => c.w)) + pad * 2;
        const y = g.originY - pad / 2;
        roundRect(cr, cx - w / 2, y, w, h, g.size * 0.2);
        setColour(cr, ACCENT, 0.24 * fade);
        cr.fillPreserve();
        setColour(cr, ACCENT, 0.8 * fade);
        cr.setLineWidth(Math.max(1.5, g.size * 0.03));
        cr.stroke();
    }
}

// sweep beats in ms, now inside 3 s. The band enters at once instead of
// spending 700 ms off screen.
const SWEEP = { travelEnd: 1400, settleFrom: 1000, settleTo: 1900, lightOut: 1750, holdTo: 2400 };

/** sweep: a band of light crosses the dim word, the word settles, rests, then opens out and fades. */
function drawSweep(cr, g, t) {
    const total = STYLE_MS.sweep;
    const ms = t * total;
    const width = g.box.width;
    const band = width * 0.5;
    const pos = easeInOut(ms / SWEEP.travelEnd);
    const centre = g.originX - band / 2 + pos * (width + band);
    const settle = easeOut((ms - SWEEP.settleFrom) / (SWEEP.settleTo - SWEEP.settleFrom));
    const exit = easeInOut((ms - SWEEP.holdTo) / (total - SWEEP.holdTo));
    const alpha = 1 - exit;
    // The dim word fades up over 250 ms instead of being there on frame one.
    const base = easeOut(ms / 250);

    cr.save();
    if (exit > 0) {
        const s = 1 + 0.15 * exit;
        const cx = g.originX + g.box.width / 2;
        const cy = g.originY + g.box.height / 2;
        cr.translate(cx, cy);
        cr.scale(s, s);
        cr.translate(-cx, -cy);
    }
    word(cr, g, (0.12 + 0.88 * settle) * alpha * base);
    if (ms < SWEEP.lightOut) {
        const fade = 1 - settle * 0.85;
        const grad = new cairo.LinearGradient(centre - band / 2, 0, centre + band / 2, 0);
        grad.addColorStopRGBA(0.0, 1, 1, 1, 0);
        grad.addColorStopRGBA(0.35, ACCENT[0] + 0.35, ACCENT[1] + 0.3, 1, 0.55 * fade);
        grad.addColorStopRGBA(0.5, 1, 1, 1, 0.95 * fade);
        grad.addColorStopRGBA(0.65, ACCENT[0] + 0.35, ACCENT[1] + 0.3, 1, 0.55 * fade);
        grad.addColorStopRGBA(1.0, 1, 1, 1, 0);
        cr.moveTo(g.originX, g.originY);
        cr.setSource(grad);
        PangoCairo.show_layout(cr, g.layout);
    }
    cr.restore();
}

const argv = ARGV;
const argOf = (name, dflt) => {
    const i = argv.indexOf(name);
    return i >= 0 && argv[i + 1] !== undefined ? argv[i + 1] : dflt;
};
const LOOP = argv.includes('--loop');
let style = argOf('--style', null);
let cycling = style === null;
let styleIndex = Math.max(0, STYLES.indexOf(style || STYLES[0]));

export const DRAW = { wordmark: drawWordmark, letters: drawLetters, switcher: drawSwitcher, sweep: drawSweep };

const app = new Gtk.Application({
    application_id: 'org.workspacedesktop.IntroPreview',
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
        const g = glyphs(cr, width, height, name);
        DRAW[name](cr, g, t);
        // Say what the last frame IS. Every style ends by fading out, so watching one
        // leaves an empty screen, which looks like a crash unless something says so.
        // In a real session the wallpaper arrives here.
        label.set_label(`${name}   ${Math.round(t * total)}ms / ${total}ms` +
            `   ${cycling ? 'cycling all four' : 'single style'}` +
            `${ended ? '   ended (the wallpaper appears here)   space replays' : ''}`);
    });

    // Redraw with each frame of the screen, only while something is moving and the
    // window shows. A finished, static frame was being repainted 60 times a second
    // forever.
    let ticking = true;
    let ended = false;
    let tickId = 0;
    const tick = () => {
        tickId ||= area.add_tick_callback(() => {
            if (ticking) {
                area.queue_draw();
                return GLib.SOURCE_CONTINUE;
            }
            tickId = 0;
            return GLib.SOURCE_REMOVE;
        });
    };
    const restart = () => {
        startedAt = GLib.get_monotonic_time();
        ended = false;
        ticking = true;
        tick();
    };
    tick();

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

if (!GLib.getenv('WORKSPACE_INTRO_IMPORT')) app.run([]);
