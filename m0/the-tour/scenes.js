// The pictures inside the pictures: postcards, little app windows and the
// desktop the opening flies through. Drawn for this tour.

import Gsk from 'gi://Gsk?version=4.0';
import Gtk from 'gi://Gtk?version=4.0';

import { P, R, C, G, draw, rgba, rect, point, layout } from './paint.js';
import { logo } from './rooms.js';
import { mix } from './palette.js';

const FLAT = { s: null };

/** Postcards, 300 by 200. */
export const CARDS = {
    lighthouse: [
        R(0, 0, 300, 200, 0, '#f6b98a', FLAT), C(212, 104, 30, '#fff1cf', FLAT), P('M0 118h300v82H0z', '#3d7f9b', FLAT),
        P('M0 134c40-7 70 7 110 0s70 7 110 0 60 5 80 0v66H0z', '#2c647f', FLAT), P('M0 200v-46l38-20 46 6 30 60z', '#4b3a47', FLAT),
        P('M50 138l5-72h18l5 72z', '#fff6ea', FLAT), P('M53 98h22l1.4 18H51.600z', '#d8473a', FLAT),
        P('M52 66h24v-5H52zM56 61V48h16v13zM54 48l10-9 10 9z', '#2b2430', FLAT), P('M60 50h8v10h-8z', '#ffe07a', FLAT),
        P('M70 54l120-26v40z', '#fff6c9', { s: null, a: 0.4 }),
    ],
    hills: [
        R(0, 0, 300, 200, 0, '#bfe0ea', FLAT), P('M0 120l70-62 52 44 48-58 130 90v66H0z', '#6b8fb3', FLAT),
        P('M0 150l90-42 80 32 60-24 70 30v54H0z', '#3f7f6c', FLAT), P('M0 176c80-22 180-18 300-4v28H0z', '#2b5c4b', FLAT),
        C(62, 40, 16, '#fff8dd', FLAT),
    ],
    balloon: [
        R(0, 0, 300, 200, 0, '#8fb6e8', FLAT), P('M0 170c70-22 200-22 300 0v30H0z', '#547a5c', FLAT),
        P('M150 34c31 0 46 24 46 46 0 27-24 41-34 54h-24c-10-13-34-27-34-54 0-22 15-46 46-46z', '#ed5b00', FLAT),
        P('M150 34c12 0 18 24 18 46 0 27-9 41-12 54h-12c-3-13-12-27-12-54 0-22 6-46 18-46z', '#ffd9a8', FLAT),
        P('M141 142h18v12h-18z', '#6a4326', FLAT),
    ],
    duck: [
        R(0, 0, 300, 200, 0, '#74c1c9', FLAT), P('M0 128c50-9 100 9 150 0s100 9 150 0v72H0z', '#3f93a6', FLAT),
        P('M86 128c0 26 26 36 62 36s62-12 66-46c-18 12-40 6-50-4-6-8-2-16-2-26 0-20-14-32-32-32s-32 14-32 30c0 8 2 12 4 18-10 4-16 12-16 24z', '#ffd23f', FLAT),
        C(122, 84, 5, '#26272f', FLAT), P('M101 92c-14-2-22 2-24 8 8 6 18 6 27 2z', '#ed5b00', FLAT),
    ],
};

/** A postcard that covers w by h, cropped like a photo. */
export function drawCard(snapshot, name, w, h) {
    const k = Math.max(w / 300, h / 200);
    snapshot.push_clip(rect(0, 0, w, h));
    snapshot.save();
    snapshot.translate(point((w - 300 * k) / 2, (h - 200 * k) / 2));
    snapshot.scale(k, k);
    draw(snapshot, CARDS[name], {});
    snapshot.restore();
    snapshot.pop();
}

function line(snapshot, widget, string, x, y, size, colour, o = {}) {
    const l = layout(widget, string, size, o);
    snapshot.save();
    snapshot.translate(point(x, y));
    snapshot.append_layout(l, rgba(colour, o.alpha ?? 1));
    snapshot.restore();
    return l.get_pixel_size()[1];
}

// --- app windows, drawn in units of e -------------------------------------------

const APPS = {
    photos: ['Photos', (s, w, h) => drawCard(s, 'lighthouse', w, h)],
    balloons: ['Photos', (s, w, h) => drawCard(s, 'balloon', w, h)],
    ducks: ['Paint', (s, w, h) => drawCard(s, 'duck', w, h)],
    music: ['Music', (s, w, h, e, ui) => {
        const q = Math.min(h * 0.62, w * 0.34);
        const y = (h - q) / 2;
        s.save();
        s.translate(point(1.4 * e, y));
        s.push_rounded_clip(new Gsk.RoundedRect().init_from_rect(rect(0, 0, q, q), 0.5 * e));
        drawCard(s, 'duck', q, q);
        s.pop();
        s.restore();
        const x = 2.6 * e + q;
        line(s, ui.widget, 'Harbour Song', x, y + q * 0.12, 1.15 * e, '#26272f', { weight: 700 });
        line(s, ui.widget, 'The Rubber Orchestra', x, y + q * 0.12 + 1.7 * e, 0.95 * e, '#5a5d6b');
        const bar = w - x - 1.6 * e;
        draw(s, [R(x, y + q * 0.66, bar, 0.26 * e, e, '#d5d7e0', FLAT), R(x, y + q * 0.66, bar * 0.4, 0.26 * e, e, ui.pal.acc, FLAT)], ui.pal);
    }],
    notes: ['Notes', (s, w, h, e, ui) => {
        s.append_color(rgba('#fdf0b8'), rect(0, 0, w, h));
        let y = 1.1 * e;
        ['Saturday', 'Buy bread', 'Call Ines about the boat', 'Water the tall plant', 'Not the small one. It knows why.'].forEach((t, i) => {
            y += line(s, ui.widget, t, 1.3 * e, y, 1.05 * e, i === 4 ? '#8a7b45' : '#3c3410', { weight: i ? 500 : 700 }) + 0.55 * e;
        });
    }],
    browser: ['Browser', (s, w, h, e, ui) => {
        draw(s, [R(0.9 * e, 0.6 * e, w - 1.8 * e, 1.9 * e, 0.95 * e, '#ebecf1', FLAT)], ui.pal);
        line(s, ui.widget, 'tidepool.example', 1.9 * e, 0.95 * e, 0.85 * e, '#5a5d6b');
        line(s, ui.widget, 'How a lighthouse keeps time', 1.5 * e, 3.6 * e, 1.5 * e, '#26272f', { weight: 700 });
        line(s, ui.widget, 'Each light blinks to its own rhythm, so a ship at night can tell which rock it is about to miss.',
            1.5 * e, 6.2 * e, 0.95 * e, '#4b4e5c', { width: w * 0.42, leading: 1.25 });
        s.save();
        s.translate(point(w * 0.52, 6.2 * e));
        drawCard(s, 'hills', w * 0.44, Math.min(h - 7.4 * e, w * 0.32));
        s.restore();
    }],
    mail: ['Mail', (s, w, h, e, ui) => {
        [['Ines', 'The boat floats'], ['Post office', 'Your parcel is early'], ['Dentist', 'We miss you'], ['Uncle Bo', 'Fwd: Fwd: goose video']]
            .forEach(([a, b], i) => {
                const y = (0.8 + i * 3.5) * e;
                if (!i) draw(s, [R(0.6 * e, y - 0.2 * e, w - 1.2 * e, 3.3 * e, 0.5 * e, ui.pal.acc, { s: null, a: 0.16 })], ui.pal);
                line(s, ui.widget, a, 1.3 * e, y + 0.2 * e, 0.95 * e, '#26272f', { weight: 700 });
                line(s, ui.widget, b, 1.3 * e, y + 1.6 * e, 0.9 * e, '#5a5d6b');
            });
    }],
    chat: ['Chat', (s, w, h, e, ui) => {
        [['Are you coming on Saturday?', 0], ['Is there cake', 1], ['There is cake.', 0], ['Then yes', 1]].forEach(([t, me], i) => {
            const bw = (t.length * 0.52 + 1.6) * e;
            const x = me ? w - bw - 1.2 * e : 1.2 * e;
            const y = (1 + i * 2.8) * e;
            draw(s, [R(x, y, bw, 2.2 * e, 1.1 * e, me ? ui.pal.acc : '#e6e8ef', FLAT)], ui.pal);
            line(s, ui.widget, t, x + 0.8 * e, y + 0.5 * e, 0.92 * e, me ? ui.pal.accInk : '#26272f');
        });
    }],
    terminal: ['Terminal', (s, w, h, e, ui) => {
        s.append_color(rgba('#191b24'), rect(0, 0, w, h));
        [['~ uptime', 1], ['up 12 days, nobody is counting', 0], ['~ cowsay moo', 1], ['command not found. We are sorry too.', 0], ['~', 1]]
            .forEach(([t, c], i) => line(s, ui.widget, t, 1.2 * e, (1 + i * 1.8) * e, 0.95 * e, c ? '#7be3a0' : '#d5d8e6'));
    }],
    calendar: ['Calendar', (s, w, h, e, ui) => {
        line(s, ui.widget, 'December', 1.4 * e, 0.9 * e, 1.25 * e, '#26272f', { weight: 700 });
        const cw = (w - 2.4 * e) / 7;
        for (let i = 0; i < 31; i++) {
            const x = 1.2 * e + ((i + 1) % 7) * cw;
            const y = 3.4 * e + Math.floor((i + 1) / 7) * 2 * e;
            if (i === 16) draw(s, [C(x + 0.6 * e, y + 0.62 * e, 0.95 * e, ui.pal.acc, FLAT)], ui.pal);
            line(s, ui.widget, String(i + 1), x, y, 0.9 * e, i === 16 ? ui.pal.accInk : '#4b4e5c', { weight: 600 });
        }
    }],
};

const round = (w, h, r) => new Gsk.RoundedRect().init_from_rect(rect(0, 0, w, h), r);

/** One app window at the origin. */
export function drawWindow(snapshot, app, w, h, e, ui) {
    const [title, body] = APPS[app];
    const bar = 2.3 * e;
    const shape = round(w, h, 0.8 * e);
    snapshot.append_outset_shadow(shape, rgba('#000000', 0.34), 0, 0.7 * e, 0.2 * e, 2.2 * e);
    snapshot.push_rounded_clip(shape);
    snapshot.append_color(rgba('#fbfbfd'), rect(0, 0, w, h));
    snapshot.append_color(rgba('#e7e8ee'), rect(0, 0, w, bar));
    const l = layout(ui.widget, title, 0.95 * e, { weight: 700 });
    const [tw, th] = l.get_pixel_size();
    snapshot.save();
    snapshot.translate(point((w - tw) / 2, (bar - th) / 2));
    snapshot.append_layout(l, rgba('#26272f'));
    snapshot.restore();
    draw(snapshot, [P(`M${w - 5.2 * e} ${bar / 2}h${0.8 * e}`), R(w - 3.5 * e, bar / 2 - 0.4 * e, 0.8 * e, 0.8 * e, 0.1 * e),
        P(`M${w - 1.8 * e} ${bar / 2 - 0.4 * e}l${0.8 * e} ${0.8 * e}m0 ${-0.8 * e}l${-0.8 * e} ${0.8 * e}`)], ui.pal, { line: '#4b4e5c', width: 0.13 * e });
    snapshot.save();
    snapshot.translate(point(0, bar));
    snapshot.push_clip(rect(0, 0, w, h - bar));
    body(snapshot, w, h - bar, e, ui);
    snapshot.pop();
    snapshot.restore();
    snapshot.pop();
}

// --- the wallpaper: the seam of the W, repeated like a range of hills -------------

function ridge(y, k, off) {
    const p = [];
    for (let i = -1; i < 5; i++) {
        const x = off + i * 620 * k;
        p.push([x, y], [x + 70 * k, y + 178 * k], [x + 200 * k, y + 178 * k], [x + 270 * k, y - 110 * k],
            [x + 350 * k, y - 110 * k], [x + 420 * k, y + 178 * k], [x + 550 * k, y + 178 * k]);
    }
    const r = 34 * k;
    const step = (m, q) => {
        const [dx, dy] = [q[0] - m[0], q[1] - m[1]];
        const l = Math.hypot(dx, dy) || 1;
        return [m[0] + dx / l * Math.min(r, l / 2), m[1] + dy / l * Math.min(r, l / 2)];
    };
    const f = (v) => `${v[0].toFixed(0)} ${v[1].toFixed(0)}`;
    let d = '';
    for (let i = 1; i < p.length - 1; i++)
        d += `${d ? 'L' : 'M'}${f(step(p[i], p[i - 1]))}Q${f(p[i])} ${f(step(p[i], p[i + 1]))}`;
    return `${d}L2800 1500L-900 1500Z`;
}

const RIDGES = Array.from({ length: 7 }, (_, i) => ridge(190 + i * 118, 1.14 + i * 0.07, -190 - i * 74));

/** The wallpaper over w by h. `part` 'sky', 'far' or 'near' draws that layer only. */
export function drawWallpaper(snapshot, w, h, ui, part = null) {
    const { pal } = ui;
    const k = Math.max(w / 1600, h / 1000);
    const top = pal.dark ? mix(pal.acc, '#0d1226', 0.34) : mix(pal.acc, '#ffffff', 0.3);
    const low = pal.dark ? mix(pal.acc, '#060914', 0.5) : mix(pal.acc, '#ffffff', 0.94);
    snapshot.push_clip(rect(0, 0, w, h));
    snapshot.save();
    snapshot.translate(point((w - 1600 * k) / 2, (h - 1000 * k) / 2));
    snapshot.scale(k, k);
    if (!part || part === 'sky') {
        snapshot.append_color(rgba(mix(top, pal.dark ? '#0a0f1f' : '#ffffff', 0.6)), rect(-1600, -1000, 4800, 3000));
        draw(snapshot, [C(1180, 230, 120, pal.dark ? '#f6e7c4' : '#fff6e2', FLAT)], pal);
    }
    RIDGES.forEach((d, i) => {
        if (part === 'sky' || (part === 'far' && i > 2) || (part === 'near' && i < 3)) return;
        draw(snapshot, [P(d, mix(low, top, i / 6), FLAT)], pal);
    });
    snapshot.restore();
    snapshot.pop();
}

/** The desktop with its bar and dock, and `windows`: [app, x, y, w, h] as shares of the work area. */
export function drawDesktop(snapshot, w, h, ui, windows, { e = w / 92, clock = '', chrome = true } = {}) {
    drawWallpaper(snapshot, w, h, ui, null);
    const b = workArea(w, h, e);
    if (chrome) {
        snapshot.append_color(rgba(ui.pal.dark ? '#151926' : '#f7f7fa', 0.94), rect(0, 0, w, 2.3 * e));
        const l = layout(ui.widget, clock, 1.05 * e, { weight: 600 });
        const [tw, th] = l.get_pixel_size();
        snapshot.save();
        snapshot.translate(point((w - tw) / 2, (2.3 * e - th) / 2));
        snapshot.append_layout(l, rgba(ui.pal.dark ? '#f2f4fb' : '#26272f'));
        snapshot.restore();
        draw(snapshot, [G(logo(ui.pal.pop, ui.pal.dark ? '#f2f4fb' : '#171c33'), { at: [0.9 * e, 0.45 * e], k: 1.4 * e / 64 }),
            R(3.4 * e, 0.8 * e, 2.2 * e, 0.7 * e, e, ui.pal.acc, FLAT), C(6.8 * e, 1.15 * e, 0.35 * e, '#9aa0b4', FLAT), C(8 * e, 1.15 * e, 0.35 * e, '#9aa0b4', FLAT)], ui.pal);
        const colours = ['#1c5fb8', '#dc8a12', '#4353c4', '#b9264f', '#23806a'];
        const dh = (colours.length * 3.3 + 0.8) * e;
        const y = (h - dh) / 2;
        draw(snapshot, [R(0.6 * e, y, 3.7 * e, dh, 1.1 * e, ui.pal.dark ? '#151926' : '#f7f7fa', { s: null, a: 0.9 }),
            ...colours.map((c, i) => R(1.1 * e, y + (0.7 + i * 3.3) * e, 2.7 * e, 2.7 * e, 0.7 * e, c, FLAT))], ui.pal);
    }
    for (const [app, x, y, ww, wh] of windows) {
        snapshot.save();
        snapshot.translate(point(b.x + x * b.w, b.y + y * b.h));
        drawWindow(snapshot, app, ww * b.w, wh * b.h, e, ui);
        snapshot.restore();
    }
}

export function workArea(w, h, e = w / 92) {
    return { x: 5 * e, y: 3 * e, w: w - 5.8 * e, h: h - 3.8 * e };
}

/** Run `fn(snapshot)` and return the result as a texture, `scale` device pixels per unit. */
export function toTexture(renderer, w, h, scale, fn) {
    const s = new Gtk.Snapshot();
    s.scale(scale, scale);
    fn(s);
    const node = s.to_node();
    return node ? renderer.render_texture(node, rect(0, 0, Math.ceil(w * scale), Math.ceil(h * scale))) : null;
}
