// The opening: one 12 second flight, one bar of music per shot. Every picture is
// drawn once into a texture; a frame only moves textures, so it stays cheap.

import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Graphene from 'gi://Graphene';
import Gsk from 'gi://Gsk?version=4.0';
import Gtk from 'gi://Gtk?version=4.0';

import { SHOTS } from './copy.js';
import { mix } from './palette.js';
import { P, R, C, T, G, draw, rgba, rect, point, layout } from './paint.js';
import { logo } from './rooms.js';
import { drawDesktop, drawWallpaper, drawWindow, toTexture, workArea } from './scenes.js';

export const LENGTH = 12;
const BAR = 2.4;
const FLAT = { s: null };

const clamp = (v, a = 0, b = 1) => Math.min(b, Math.max(a, v));
const lerp = (a, b, p) => a + (b - a) * p;
const span = (t, a, b) => clamp((t - a) / (b - a));
const out = (p) => 1 - (1 - p) ** 4;
const inn = (p) => p ** 3;
const inOut = (p) => (p < 0.5 ? 4 * p ** 3 : 1 - (2 - 2 * p) ** 3 / 2);
const back = (p) => 1 + 2.4 * (p - 1) ** 3 + 1.4 * (p - 1) ** 2;
const axis = (x, y, z) => new Graphene.Vec3().init(x, y, z);
const stop = (offset, color) => new Gsk.ColorStop({ offset, color });

// The windows of shot three: app, tile, where it stands before it lines up, its beat.
const WINDOWS = [
    ['browser', [0, 0, 0.5, 1], [0.03, 0.05, 0.84], 7.5],
    ['photos', [0.5, 0, 0.5, 0.52], [0.43, 0.12, 0.92], 7.8],
    ['music', [0.5, 0.52, 0.5, 0.48], [0.36, 0.46, 0.9], 8.1],
];
const NEIGHBOURS = [
    ['mail', 'Work'], ['music', 'Music'], ['balloons', 'Holiday'], ['chat', 'Friends'], ['terminal', 'The other work'],
    ['calendar', 'Plans'], ['notes', 'Shopping'], null, ['ducks', 'Ducks'], ['browser', 'Reading'],
    ['chat', 'Family'], ['notes', 'Do not ask'], ['photos', 'Lighthouses'], ['mail', 'Taxes'], ['calendar', 'Boat'],
];

export const Film = GObject.registerClass(class TourFilm extends Gtk.Widget {
    _init(ui) {
        super._init({ hexpand: true, vexpand: true, overflow: Gtk.Overflow.HIDDEN, accessible_role: Gtk.AccessibleRole.IMG });
        this.ui = { pal: ui.pal, widget: this };
        this.t = 0;
        this.tex = {};
        this.house = ui;
        this.size = [0, 0];
    }

    get still() { return this.house.reduced; }

    vfunc_measure() { return [0, 0, -1, -1]; }

    /** Forget the pictures. A frame that still comes draws nothing. */
    clear() {
        this.onEnd = null;
        this.stop();
        this.tex = {};
        this.over = true;
    }

    /** Draw the front of the house again in new colours, and forget every other texture. */
    recolour(pal) {
        this.ui.pal = pal;
        this.tex = {};
        this.queue_draw();
    }

    /** Draw the next missing texture. Returns false when all are there. */
    prepare() {
        const [w, h] = [this.get_width(), this.get_height()];
        if (!w || !h || this.over || !this.get_mapped()) return false;
        if (this.size[0] !== w || this.size[1] !== h) {
            this.size = [w, h];
            this.tex = {};
        }
        const next = this.recipes().find(([id]) => !this.tex[id]);
        if (!next) return false;
        const [id, tw, th, fn, share = 1] = next;
        // At most 2560 device pixels wide: more costs memory and shows nothing in motion.
        const native = this.get_native();
        const scale = Math.min(native.get_surface().get_scale(), 2560 / w) * share;
        this.tex[id] = { t: toTexture(native.get_renderer(), tw, th, scale, fn), w: tw, h: th };
        return true;
    }

    need(id) {
        while (!this.tex[id] && this.prepare());
        return this.tex[id];
    }

    porch(w, h) {
        const ph = Math.min(h * 0.7, w * 0.52);
        return { ph, pw: ph / 2, x: w - 0.14 * w - ph / 2, y: h * 0.87 - ph, u: ph / 100 };
    }

    recipes() {
        const [w, h] = this.size;
        const { ui } = this;
        const d = this.porch(w, h);
        const e = w / 92;
        const area = workArea(w, h, e);
        const g = 0.6 * e;
        const star = (n, r, k) => `M${Array.from({ length: n * 2 }, (_, i) => {
            const a = i * Math.PI / n;
            const q = i % 2 ? r * k : r;
            return `${(r + Math.sin(a) * q).toFixed(1)} ${(r - Math.cos(a) * q).toFixed(1)}`;
        }).join('L')}Z`;
        const sticker = (text) => (s) => {
            draw(s, [P(star(16, 100, 0.82), ui.pal.pop, FLAT)], ui.pal);
            const l = layout(this, text, 46, { serif: true, italic: true, weight: 700, width: 150, centre: true, leading: 0.85 });
            const [, lh] = l.get_pixel_size();
            s.translate(point(25, 98 - lh / 2));
            s.append_layout(l, rgba(ui.pal.popInk));
        };
        return [
            ['street', w, h, (s) => this.drawStreet(s, w, h, d)],
            ['leaf', d.pw - 6 * d.u, d.ph - 3 * d.u, (s) => this.drawLeaf(s, d), 1.4],
            ['sky', w, h, (s) => drawWallpaper(s, w, h, ui, 'sky')],
            ['far', w, h, (s) => drawWallpaper(s, w, h, ui, 'far')],
            ['near', w, h, (s) => drawWallpaper(s, w, h, ui, 'near')],
            ['pendulum', 0.2 * h, 0.56 * h, (s) => {
                const q = 0.1 * h;
                draw(s, [P(`M${q} 0v${0.4 * h}`, null, { s: '#e9c46a', w: 0.012 * h }), C(q, 0.44 * h, 0.085 * h, '#e9c46a', FLAT),
                    C(q, 0.44 * h, 0.066 * h, '#f6dc94', FLAT), G(logo('#a87a22', '#a87a22'), { at: [q - 0.04 * h, 0.4 * h], k: 0.08 * h / 64 })], ui.pal);
            }],
            ['ticks', 200, 200, sticker('It\nticks!'), Math.max(1, 0.32 * h / 200)],
            ['stairs', 200, 200, sticker('No\nstairs!'), Math.max(1, 0.32 * h / 200)],
            ['star', 400, 400, (s) => draw(s, [P(star(5, 200, 0.46), ui.pal.acc, FLAT)], ui.pal)],
            ['desk', w, h, (s) => drawDesktop(s, w, h, ui, [], { e, clock: this.clock() })],
            ...WINDOWS.map(([app, [, , tw, th]]) => {
                const [ww, wh] = [tw * area.w - g, th * area.h - g];
                const m = 3 * e; // room for the shadow
                return [`win-${app}`, ww + 2 * m, wh + 2 * m, (s) => {
                    s.translate(point(m, m));
                    drawWindow(s, app, ww, wh, e, ui);
                }];
            }),
            ...NEIGHBOURS.map((n, i) => n && [`room-${i}`, w, h, (s) => drawDesktop(s, w, h, ui,
                [[n[0], 0.08 + (i % 3) * 0.05, 0.1 + (i % 2) * 0.06, 0.68, 0.74]], { e: e * 1.6, chrome: false }), 0.34]).filter(Boolean),
        ];
    }

    clock() {
        return GLib.DateTime.new_now_local().format('%a %-d %b  %H:%M') ?? '';
    }

    drawStreet(s, w, h, d) {
        const { pal } = this.ui;
        const { u, x, y, pw, ph } = d;
        s.append_linear_gradient(rect(0, 0, w, h), point(0, 0), point(0, h), [stop(0, rgba(pal.siding)), stop(1, rgba(pal.siding2))]);
        const plank = Math.max(24, h / 17);
        for (let q = plank; q < h * 0.87; q += plank) {
            s.append_color(rgba('#000000', 0.11), rect(0, q, w, plank * 0.045));
            s.append_color(rgba('#ffffff', 0.13), rect(0, q + plank * 0.045, w, plank * 0.045));
        }
        // The lamp lights the wall behind the door.
        const lamp = [x + pw + 10 * u, y + 13 * u];
        s.append_radial_gradient(rect(lamp[0] - 34 * u, lamp[1] - 34 * u, 68 * u, 68 * u), point(...lamp), 34 * u, 34 * u, 0, 1,
            [stop(0, rgba('#ffd98a', pal.dark ? 0.75 : 0.5)), stop(1, rgba('#ffd98a', 0))]);
        const ground = h * 0.87;
        s.append_linear_gradient(rect(0, ground, w, h - ground), point(0, ground), point(0, h),
            [stop(0, rgba(mix(pal.siding2, '#8a90a3', 0.7))), stop(1, rgba(mix(pal.siding2, '#6a7086', 0.5)))]);
        s.append_color(rgba(pal.trim), rect(0, ground - u, w, u * 1.2));
        const box = new Gsk.RoundedRect().init_from_rect(rect(x, y, pw, ph), 0);
        s.append_outset_shadow(box, rgba('#000000', 0.3), 0, 2 * u, 0, 6 * u);
        draw(s, [R(x, y, pw, ph, 0, pal.trim, FLAT)], pal);
        const inside = rect(x + 3 * u, y + 3 * u, pw - 6 * u, ph - 3 * u);
        s.append_radial_gradient(inside, point(x + pw / 2, y + ph * 0.45), ph * 0.6, ph * 0.6, 0, 1,
            [stop(0, rgba('#ffffff')), stop(0.45, rgba('#ffe7b8')), stop(1, rgba('#ffc56e'))]);
        const pot = (px, leaves) => G([...leaves, P('M-7 -14h14l-2 14h-10z', pal.pop, FLAT), R(-8.2, -15.4, 16.4, 3, 0.4, pal.pop, FLAT)], { at: [px, ground + 1.6 * u], k: u * 1.15 });
        const leaf = '#3a7d55';
        draw(s, [
            pot(x - 13 * u, [P('M0 -14C-1 -24 -6 -30 -11 -33 -12 -24 -8 -17 0 -14zM0 -14C1 -24 6 -30 11 -33 12 -24 8 -17 0 -14zM0 -14C-5 -24 -3 -34 0 -39 3 -34 5 -24 0 -14z', leaf, FLAT)]),
            pot(x + pw + 13 * u, [P('M0 -14v-9', null, { s: '#5b4330', w: 1.4 }), C(0, -30, 9.5, leaf, FLAT)]),
            // The doormat, in perspective.
            P(`M${x + 1 * u} ${ground + 0.4 * u}h${pw - 2 * u}l${4 * u} ${6.4 * u}h${-(pw + 6 * u)}z`, '#7a5233', FLAT),
            T(x + pw / 2, ground + 3.7 * u, 'Come in', { size: 4.6 * u, serif: true, italic: true, f: '#f4dfc3' }),
            // Lamp and house number.
            P(`M${lamp[0] - 3.4 * u} ${lamp[1] - 5 * u}h${6.8 * u}l${-1.2 * u} ${9 * u}h${-4.4 * u}z`, '#ffe2a0', { s: pal.ink, w: 0.9 * u }),
            P(`M${lamp[0] - 4 * u} ${lamp[1] - 5 * u}h${8 * u}M${lamp[0]} ${lamp[1] - 5 * u}v${-2.6 * u}`, null, { s: pal.ink, w: 1.5 * u }),
            T(lamp[0], lamp[1] + 17 * u, '1', { size: 11 * u, serif: true, f: pal.ink }),
        ], pal, { widget: this });
    }

    drawLeaf(s, { pw, ph, u }) {
        const { pal } = this.ui;
        const [w, h] = [pw - 6 * u, ph - 3 * u];
        const metal = [stop(0, rgba('#fff0bf')), stop(0.4, rgba('#e9c46a')), stop(1, rgba('#a87a22'))];
        s.append_linear_gradient(rect(0, 0, w, h), point(0, 0), point(w, h * 0.3), [stop(0, rgba(pal.accLight)), stop(0.45, rgba(pal.acc)), stop(1, rgba(pal.accDeep))]);
        for (const [px, py, qh] of [[0, 5, 50], [1, 5, 50], [0, 63, 28], [1, 63, 28]]) {
            const q = (w - 13 * u) / 2;
            const r = rect(5 * u + px * (q + 3 * u), py * u, q, qh * u);
            const b = new Gsk.RoundedRect().init_from_rect(r, 0.6 * u);
            s.append_inset_shadow(b, rgba('#000000', 0.42), 0.5 * u, 0.5 * u, 0, 0.8 * u);
            s.append_inset_shadow(b, rgba('#ffffff', 0.34), -0.4 * u, -0.4 * u, 0, 0.7 * u);
        }
        const brass = (r, round) => {
            const b = new Gsk.RoundedRect().init_from_rect(r, round);
            s.append_outset_shadow(b, rgba('#000000', 0.45), 0, 0.5 * u, 0, u);
            s.push_rounded_clip(b);
            s.append_linear_gradient(r, r.get_top_left(), r.get_bottom_left(), metal);
            s.pop();
        };
        brass(rect(w * 0.26, h * 0.59, w * 0.48, 3 * u), 0.6 * u);
        brass(rect(w - 7 * u, h * 0.5, 4.4 * u, 4.4 * u), 2.2 * u);
        draw(s, [G([...logo('#00000055', '#00000055')], { at: [w / 2 - 6.5 * u, h * 0.22 + 0.6 * u], k: 13 * u / 64 })], { '#00000055': '#5c3b10' });
        draw(s, [G(logo('#e9c46a', '#f6dc94'), { at: [w / 2 - 6.5 * u, h * 0.22], k: 13 * u / 64 })], pal);
    }

    /** Start from the bell. `onEnd` runs once, at the last chord or after skip(). */
    play(onEnd) {
        this.onEnd = onEnd;
        this.need('street');
        this.start = 0;
        this.gaps = [];
        this.tick = this.add_tick_callback((_w, clock) => {
            const now = clock.get_frame_time();
            this.start ||= now;
            if (this.last) this.gaps.push((now - this.last) / 1000);
            this.last = now;
            this.t = (now - this.start) / 1e6;
            this.queue_draw();
            if (this.t < LENGTH) return GLib.SOURCE_CONTINUE;
            this.tick = 0;
            this.finish();
            return GLib.SOURCE_REMOVE;
        });
    }

    finish() {
        const end = this.onEnd;
        this.onEnd = null;
        end?.();
    }

    stop() {
        if (this.tick) this.remove_tick_callback(this.tick);
        this.tick = 0;
        this.finish();
    }

    put(s, id, x, y, w, h) {
        const q = this.need(id);
        if (q?.t) s.append_texture(q.t, rect(x, y, w ?? q.w, h ?? q.h));
    }

    /** Turn the picture about (cx, cy). Without 3D (the software renderer) it only tilts. */
    tilt(s, cx, cy, rx, ry, rz) {
        const flat = this.flat ??= /Cairo/.test(this.get_native().get_renderer().constructor.name);
        s.translate(point(cx, cy));
        if (!flat) {
            s.perspective(Math.max(...this.size) * 1.05);
            if (rx) s.rotate_3d(rx, axis(1, 0, 0));
            if (ry) s.rotate_3d(ry, axis(0, 1, 0));
        }
        if (rz) s.rotate(rz);
    }

    vfunc_snapshot(s) {
        const [w, h] = [this.get_width(), this.get_height()];
        if (!w || !h || this.over) return;
        let t = this.t;
        // Reduced motion: one still picture per bar.
        if (this.still && t > 0) t = [0, 4.3, 6.5, 9.2, 11.1][Math.min(4, Math.floor(t / BAR))];
        if (t < BAR) this.street(s, t, w, h);
        else if (t < 2 * BAR) this.view(s, t, w, h);
        else if (t < 3 * BAR) this.clockShot(s, t, w, h);
        else if (t < 4 * BAR) this.windows(s, t, w, h);
        else this.spacious(s, t, w, h);
        if (t >= BAR) {
            s.append_linear_gradient(rect(0, 0, w, h), point(0, h * 0.4), point(0, h * 0.94), [stop(0, rgba('#060813', 0)), stop(0.5, rgba('#060813', 0.7)), stop(1, rgba('#060813', 0.94))]);
            this.caption(s, t, w, h);
        }
        if (!this.still) this.wipes(s, t, w, h);
    }

    street(s, t, w, h) {
        const d = this.porch(w, h);
        const { u } = d;
        const p = inn(span(t, 1.15, BAR));
        const z = 1 + p * 8;
        const [cx, cy] = [d.x + d.pw / 2, d.y + d.ph * 0.5];
        s.save();
        // The camera walks to the door and through it.
        s.translate(point(lerp(cx, w / 2, Math.min(1, p * 2)), lerp(cy, h / 2, Math.min(1, p * 2))));
        s.scale(z, z);
        s.translate(point(-cx, -cy));
        this.put(s, 'street', 0, 0);
        const open = inOut(span(t, 1.05, 2.05)) * 104;
        s.translate(point(d.x + 3 * u, d.y + 3 * u));
        const leaf = this.need('leaf');
        // The bell shakes the door a little.
        const shake = t > 0 && t < 1 ? Math.sin(t * 70) * 0.25 * u * Math.exp(-((t % 0.45) * 9)) : 0;
        if (open > 0.5) this.tilt(s, 0, leaf.h / 2, 0, this.flat ? 0 : -open, 0);
        else s.translate(point(shake, leaf.h / 2));
        if (open < 88) this.put(s, 'leaf', 0, -leaf.h / 2, leaf.w * (this.flat ? Math.cos(open * Math.PI / 180) : 1), leaf.h);
        s.restore();
        const glow = inn(span(t, 1.9, BAR));
        if (glow > 0) s.append_color(rgba('#ffe7b8', Math.round(glow * 40) / 40), rect(0, 0, w, h));
    }

    view(s, t, w, h) {
        const q = span(t, BAR, 2 * BAR + 0.3);
        const p = out(span(t, BAR, BAR + 2.2));
        // Near hills move more than far ones.
        for (const [id, depth] of [['sky', 0.1], ['far', 0.22], ['near', 0.5]]) {
            const z = 1.02 + depth * (1 - q) * 0.5;
            s.save();
            s.translate(point(w / 2 + (1 - q) * depth * 0.12 * w, h * 0.6));
            s.scale(z, z);
            this.put(s, id, -w / 2, -h * 0.6);
            s.restore();
        }
        // The window frame, passing the camera.
        const z = 1 + p * p * 2.4;
        const { pal } = this.ui;
        const wall = rgba(mix(pal.acc, '#0b1022', 0.3));
        const [fw, fh] = [w * 0.66 * z, h * 0.74 * z];
        const [x, y] = [(w - fw) / 2, h * 0.46 - fh * 0.5];
        const b = 0.022 * h * z;
        if (z < 2.6) {
            s.append_color(wall, rect(0, 0, w, Math.max(0, y)));
            s.append_color(wall, rect(0, y + fh, w, Math.max(0, h - y - fh)));
            s.append_color(wall, rect(0, y, Math.max(0, x), fh));
            s.append_color(wall, rect(x + fw, y, Math.max(0, w - x - fw), fh));
            const trim = rgba(pal.trim);
            for (const r of [[x - b, y - b, fw + 2 * b, b], [x - b, y, b, fh], [x + fw, y, b, fh], [x - 3 * b, y + fh, fw + 6 * b, 1.6 * b],
                [x + fw / 2 - b / 2, y, b, fh], [x, y + fh * 0.42, fw, b]]) s.append_color(trim, rect(...r));
        }
        const flash = 1 - span(t, BAR, BAR + 0.45);
        if (flash > 0 && !this.still) s.append_color(rgba('#ffe7b8', Math.round(flash * 40) / 40), rect(0, 0, w, h));
    }

    clockShot(s, t, w, h) {
        const { pal } = this.ui;
        const p = out(span(t, 2 * BAR, 2 * BAR + 1.3));
        const drift = span(t, 2 * BAR, 3 * BAR);
        s.append_radial_gradient(rect(0, 0, w, h), point(w * 0.6, h * 0.3), w * 0.8, w * 0.8, 0, 1, [stop(0, rgba(pal.sky)), stop(0.75, rgba(pal.night)), stop(1, rgba(pal.night))]);
        s.save();
        this.tilt(s, w * 0.5, h * 0.24, 6, lerp(34, -15, p) - drift * 7, -3);
        const bh = 0.27 * h;
        // The clock swings on the beat, 0.6 seconds each way.
        s.save();
        const cx = lerp(-w * 0.9, w * 0.02, p);
        s.translate(point(cx, bh * 0.45));
        s.rotate(Math.sin((t - 2 * BAR) * Math.PI / 0.6) * 13);
        this.put(s, 'pendulum', -0.1 * h, 0);
        s.restore();
        s.append_color(rgba(pal.dark ? '#1a2032' : '#f5f6fa'), rect(-w * 4, -bh / 2, w * 5.4, bh));
        s.append_color(rgba(pal.acc), rect(-w * 4, bh / 2 - 0.012 * h, w * 5.4, 0.012 * h));
        const l = layout(this, this.clock(), bh * 0.5, { weight: 600 });
        const [lw, lh] = l.get_pixel_size();
        s.translate(point(cx - lw / 2, -lh / 2));
        s.append_layout(l, rgba(pal.dark ? '#f2f4fb' : '#1c2033'));
        s.restore();
        this.sticker(s, 'ticks', t, 6, 3 * BAR, w, h);
    }

    sticker(s, id, t, from, to, w, h) {
        if (t < from || t > to) return;
        const k = back(span(t, from, from + 0.4)) * 0.32 * h / 200;
        s.save();
        s.translate(point(w * 0.86, h * 0.32));
        s.rotate(-12 + (this.still ? 0 : Math.sin((t - from) * 5) * 5));
        s.scale(k, k);
        this.put(s, id, -100, -100);
        s.restore();
    }

    camera(s, t, w, h) {
        const { pal } = this.ui;
        s.append_radial_gradient(rect(0, 0, w, h), point(w * 0.6, h * 0.3), w * 0.8, w * 0.8, 0, 1, [stop(0, rgba(pal.sky)), stop(0.75, rgba(pal.night)), stop(1, rgba(pal.night))]);
        const a = out(span(t, 3 * BAR, 3 * BAR + 1.5));
        const flat = inOut(span(t, 3 * BAR + 1.3, 4 * BAR));
        const wide = inOut(span(t, 4 * BAR - 0.1, 4 * BAR + 1.5));
        const end = inOut(span(t, LENGTH - 0.55, LENGTH));
        this.tilt(s, w / 2, lerp(h / 2, h * 0.4, wide * (1 - end)),
            lerp(lerp(12, 5, a) * (1 - flat), 34, wide) * (1 - end), lerp(26, -10, a) * (1 - flat), lerp(0, -11, wide) * (1 - end));
        const z = lerp(Math.exp(lerp(Math.log(lerp(1.5, 1.04, a)), 0, flat)), lerp(0.36, 0.2, span(t, 4 * BAR + 1.5, LENGTH)), wide);
        s.scale(z, z);
        s.translate(point(-w / 2, -h / 2));
    }

    desktop(s, t, w, h) {
        this.put(s, 'desk', 0, 0);
        const e = w / 92;
        const area = workArea(w, h, e);
        const m = 3 * e;
        const line = inOut(span(t, 8.55, 9.1));
        for (const [app, [tx, ty], [fx, fy, k], beat] of WINDOWS) {
            const p = span(t, beat - 0.08, beat + 0.28);
            if (!p) continue;
            const q = this.need(`win-${app}`);
            const z = lerp(k, 1, line) * (0.7 + 0.3 * back(p));
            s.save();
            s.translate(point(area.x + lerp(fx, tx, line) * area.w + q.w / 2 - m + 0.3 * e, area.y + lerp(fy, ty, line) * area.h + q.h / 2 - m + 0.3 * e));
            s.scale(z, z);
            s.push_opacity(Math.min(1, p * 3));
            this.put(s, `win-${app}`, -q.w / 2, -q.h / 2);
            s.pop();
            s.restore();
        }
    }

    windows(s, t, w, h) {
        s.save();
        this.camera(s, t, w, h);
        this.desktop(s, t, w, h);
        s.restore();
    }

    spacious(s, t, w, h) {
        const { pal } = this.ui;
        s.save();
        this.camera(s, t, w, h);
        NEIGHBOURS.forEach((n, i) => {
            const [gx, gy] = [(i % 5) - 2, Math.floor(i / 5) - 1];
            s.save();
            s.translate(point(gx * w * 1.07, gy * h * 1.17));
            s.push_rounded_clip(new Gsk.RoundedRect().init_from_rect(rect(0, 0, w, h), n ? 0.02 * w : 0));
            if (n) this.put(s, `room-${i}`, 0, 0, w, h);
            else this.desktop(s, t, w, h);
            s.pop();
            const l = layout(this, n ? n[1] : 'This one is yours', 0.085 * h, { serif: true, weight: 600 });
            s.translate(point(0.01 * w, h * 1.015));
            s.append_layout(l, rgba(n ? '#ffffff' : mix(pal.pop, '#ffffff', 0.45)));
            s.restore();
        });
        s.restore();
        this.sticker(s, 'stairs', t, 10.6, LENGTH - 0.4, w, h);
    }

    caption(s, t, w, h) {
        const i = Math.floor(t / BAR) - 1;
        if (!SHOTS[i]) return;
        const q = t - (i + 1) * BAR;
        const size = clamp(w * 0.078, 40, h * 0.16);
        const fade = this.still ? 1 : 1 - span(q, 2.02, 2.28);
        if (fade <= 0) return;
        s.push_opacity(fade);
        const small = clamp(size * 0.21, 15, 40);
        const l2 = layout(this, SHOTS[i][1], small, { weight: 600 });
        const [w2, h2] = l2.get_pixel_size();
        const y2 = h * 0.93 - h2;
        // Word by word, each rising out of its own line.
        const words = SHOTS[i][0].split(' ');
        const gap = size * 0.2;
        const boxes = words.map((v) => layout(this, v, size, { serif: true, weight: 600 }));
        const sizes = boxes.map((b) => b.get_pixel_size());
        const rows = [[]];
        let x = 0;
        sizes.forEach(([ww], k) => {
            if (x + ww > w * 0.9) { rows.push([]); x = 0; }
            rows.at(-1).push([k, x]);
            x += ww + gap;
        });
        const lh = sizes[0][1] * 0.84;
        rows.forEach((row, r) => row.forEach(([k, wx]) => {
            const p = this.still ? 1 : out(span(q, 0.1 + k * 0.07, 0.62 + k * 0.07));
            if (p <= 0) return;
            const y = y2 - small * 1.5 - (rows.length - r) * lh;
            s.save();
            s.translate(point(w * 0.05 + wx, y - lh * 0.08));
            s.push_clip(rect(-size * 0.1, 0, sizes[k][0] + size * 0.3, sizes[k][1]));
            s.translate(point(0, (1 - p) * sizes[k][1]));
            s.append_layout(boxes[k], rgba('#ffffff'));
            s.pop();
            s.restore();
        }));
        const p2 = this.still ? 1 : span(q, 0.55, 0.9);
        s.push_opacity(p2);
        s.append_color(rgba('#ffffff', 0.7), rect(w * 0.05, y2 - small * 0.55, w2, Math.max(1.5, small * 0.09)));
        s.translate(point(w * 0.05 - (1 - p2) * small, y2));
        s.append_layout(l2, rgba('#ffffff'));
        s.pop();
        s.pop();
    }

    // A star and four window panes cover the cuts. Plain textures and rectangles.
    wipes(s, t, w, h) {
        const a = span(t, 2 * BAR - 0.4, 2 * BAR);
        const reach = Math.hypot(w, h);
        if (a > 0 && a < 1) {
            s.save();
            s.translate(point(w / 2, h / 2));
            s.rotate(a * 80);
            const k = inn(a) * reach * 3 / 400;
            s.scale(k, k);
            this.put(s, 'star', -200, -200);
            s.restore();
        }
        const c = rgba(this.ui.pal.acc);
        const from = t >= 2 * BAR ? span(t, 2 * BAR, 2 * BAR + 0.3) : 1;
        if (from < 1) {
            const q = out(from) * w;
            s.append_color(c, rect(q, 0, w - q, h));
        }
        const pane = t < 3 * BAR ? inn(span(t, 3 * BAR - 0.36, 3 * BAR)) : 1 - out(span(t, 3 * BAR, 3 * BAR + 0.36));
        if (pane > 0) {
            const [pw, ph] = [w / 2 * pane, h / 2 * pane];
            for (const [x, y] of [[0.25, 0.25], [0.75, 0.25], [0.25, 0.75], [0.75, 0.75]])
                s.append_color(c, rect(w * x - pw / 2, h * y - ph / 2, pw + 1, ph + 1));
        }
    }
});
