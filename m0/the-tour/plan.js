// The floor plan: a house of fifteen rooms, each one a button.

import Gdk from 'gi://Gdk?version=4.0';
import GObject from 'gi://GObject';
import Graphene from 'gi://Graphene';
import Gsk from 'gi://Gsk?version=4.0';
import Gtk from 'gi://Gtk?version=4.0';

import { ROOM } from './copy.js';
import { P, C, draw, layout, point, rect, rgba } from './paint.js';
import { ART, glyph } from './rooms.js';
import { animate, say } from './widgets.js';

// column, row, columns, rows on a 12 by 6 grid.
export const ROOMS_AT = {
    look: [0, 0, 3, 2], spaces: [3, 0, 4, 2], magic: [7, 0, 2, 2], bars: [9, 0, 3, 2],
    tiling: [0, 2, 2, 2], apps: [2, 2, 3, 2], quick: [5, 2, 2, 1], voice: [5, 3, 2, 1], notify: [7, 2, 2, 2], keys: [9, 2, 3, 2],
    snap: [0, 4, 2, 2], capture: [2, 4, 2, 2], overview: [4, 4, 3, 2], snapshots: [7, 4, 2, 2], scratch: [10, 4, 2, 2],
};

// Openings in the walls: room, side, where along that side (0 to 1).
const DOORS = [
    ['look', 'r', 0.78], ['spaces', 'r', 0.56], ['magic', 'r', 0.76], ['tiling', 't', 0.84], ['tiling', 'r', 0.22],
    ['apps', 't', 0.6], ['apps', 'r', 0.2], ['quick', 'b', 0.34], ['voice', 'r', 0.02], ['notify', 't', 0.8], ['notify', 'b', 0.8],
    ['snap', 't', 0.61], ['capture', 't', 0.78], ['overview', 't', 0.52], ['overview', 'r', 0.3], ['capture', 'r', 0.3],
];

const Room = GObject.registerClass(class TourRoom extends Gtk.Button {
    _init(id, ui) {
        super._init({ css_classes: ['room'] });
        Object.assign(this, { id, ui, done: false, note: null, fill: 1, hover: 0 });
        const motion = new Gtk.EventControllerMotion();
        motion.connect('enter', () => this.lean(1));
        motion.connect('leave', () => this.lean(this.has_focus ? 1 : 0));
        this.add_controller(motion);
        this.connect('notify::has-focus', () => this.lean(this.has_focus ? 1 : 0));
        this.describe();
    }

    describe() {
        const c = ROOM[this.id];
        const state = this.done ? 'Viewed. ' : '';
        say(this, `${c.name}, ${c.plain}`, `${state}${this.note ? `${this.note}. ` : ''}${c.pitch}`);
    }

    /** `note` is a short line under the name, such as "Switched off". */
    set(done, note, moving) {
        const fresh = done && !this.done && moving;
        this.done = done;
        this.note = note;
        this.describe();
        this.fill = fresh ? 0 : 1;
        if (fresh) animate(this, 700, this.ui.reduced, (p) => { this.fill = p; this.queue_draw(); });
        this.queue_draw();
    }

    lean(to) {
        this.stopLean?.();
        const from = this.hover;
        if (from === to) return;
        this.stopLean = animate(this, 220, this.ui.reduced, (p) => {
            this.hover = from + (to - from) * (1 - (1 - p) ** 3);
            this.queue_draw();
        });
    }

    vfunc_measure() { return [0, 0, -1, -1]; }

    vfunc_snapshot(s) {
        const [w, h] = [this.get_width(), this.get_height()];
        if (!this.done || this.fill < 1) this.face(s, w, h, false);
        if (this.done) {
            // The colour spreads from the check mark.
            const r = Math.hypot(w, h) * (1 - (1 - this.fill) ** 3);
            const [cx, cy] = [w - 1.6 * this.ui.u, 1.6 * this.ui.u];
            s.push_rounded_clip(new Gsk.RoundedRect().init_from_rect(rect(cx - r, cy - r, 2 * r, 2 * r), r));
            this.face(s, w, h, true);
            s.pop();
        }
        if (this.has_focus && this.ui.focusVisible())
            s.append_border(new Gsk.RoundedRect().init_from_rect(rect(0, 0, w, h), 0), Array(4).fill(0.24 * this.ui.u), Array(4).fill(rgba(this.ui.pal.pop)));
    }

    /** The check mark. The house draws it, above the doors. */
    tick(s) {
        const { pal, u } = this.ui;
        const [x, y] = [this.get_width() - 1.6 * u, 1.6 * u];
        const p = Math.min(1, this.fill * 2);
        const k = u / 16 * (1 + (1 - p) * 1.6);
        s.save();
        s.translate(point(x, y));
        s.scale(k, k);
        s.push_opacity(p);
        draw(s, [C(0, 0, 15, pal.tick, { s: 'floor', w: 2.4 })], pal);
        s.translate(point(-10, -10));
        s.scale(20 / 24, 20 / 24);
        draw(s, glyph('check', '#ffffff', 2.8), pal);
        s.pop();
        s.restore();
    }

    face(s, w, h, done) {
        const { pal, u } = this.ui;
        const yard = this.id === 'keys';
        const ground = yard ? (done ? pal.lawnDone : pal.lawn) : (done ? pal.fill : pal.floor);
        s.append_color(rgba(ground), rect(0, 0, w, h));
        if (this.hover > 0) s.append_color(rgba(yard ? pal.lawnline : pal.acc, 0.14 * Math.round(this.hover * 20) / 20), rect(0, 0, w, h));
        const [aw, ah, shapes] = ART[this.id];
        const pad = 0.8 * u;
        const big = this.id === 'look' || this.id === 'spaces';
        const name = layout(this, ROOM[this.id].name, (big ? 1.95 : 1.5) * u, { serif: true, weight: 600 });
        const textW = Math.max(4 * u, (done ? w - 3.2 * u : w - 1.6 * u));
        name.set_width(-1);
        const sub = layout(this, this.note ?? ROOM[this.id].plain, 0.86 * u, { weight: 560, width: Math.min(textW, this.id === 'spaces' ? 8 * u : 12 * u), lines: 2 });
        const nh = name.get_pixel_size()[1];
        const top = pad * 0.8 + nh + sub.get_pixel_size()[1];
        // The drawing stands in the bottom right corner and leaves the name alone.
        const beside = w > h * 1.35;
        const tight = this.ui.compact || this.id === 'bars';
        const free = h - pad - top * (tight ? 1.02 : beside ? 0.4 : 0.86);
        const k = Math.min((w - 2 * pad) / aw, free / ah, 1.75 * u / 16 * (this.id === 'spaces' ? 1.1 : 1));
        s.save();
        s.push_clip(rect(0, 0, w, h));
        s.translate(point(w - pad * 0.8 - aw * k, h - pad * 0.7 - ah * k));
        s.scale(k, k);
        const empty = { ...pal, f0: pal.floor, f1: pal.floor, f2: pal.floor, f3: pal.floor, line: pal.ink };
        const full = { ...pal, line: pal.lineDone, floor: pal.fill };
        draw(s, done ? shapes : shapes.filter((x) => !x.done), done ? full : empty,
            { line: done && !pal.dark ? 'lineDone' : done ? 'ink' : 'ink', width: Math.max(2.2, 2.5 / Math.max(k, 0.6)), hover: this.hover, widget: this });
        s.pop();
        s.restore();
        s.save();
        s.translate(point(pad, pad * 0.62));
        s.append_layout(name, rgba(pal.ink));
        s.translate(point(0, nh * 0.98));
        s.append_layout(sub, rgba(this.note ? pal.accText : pal.soft));
        s.restore();
    }
});

export const House = GObject.registerClass(class TourHouse extends Gtk.Widget {
    _init(ui, onRoom) {
        super._init({ hexpand: true, vexpand: true, focusable: false, accessible_role: Gtk.AccessibleRole.GROUP });
        say(this, 'Floor plan', 'Every room is a button. Use the arrow keys to walk from room to room.');
        this.ui = ui;
        ui.compact = this.compact;
        this.grow = 1;
        this.rooms = {};
        for (const id of Object.keys(ROOMS_AT)) {
            const r = new Room(id, ui);
            r.set_parent(this);
            r.connect('clicked', () => onRoom(id));
            this.rooms[id] = r;
        }
        const keys = new Gtk.EventControllerKey();
        keys.connect('key-pressed', (_c, val) => this.walk(val));
        this.add_controller(keys);
    }

    /** Let the rooms go. The page calls this when it leaves the window. */
    clear() {
        Object.values(this.rooms).forEach((r) => r.unparent());
        this.rooms = {};
    }

    /** Rooms take their state: done (a Set), notes ({id: text}). */
    update(done, notes, moving) {
        for (const [id, r] of Object.entries(this.rooms)) r.set(done.has(id), notes[id] ?? null, moving);
    }

    /** Draw the walls, then let the furniture in. */
    build() {
        this.grow = 0;
        animate(this, 1100, this.ui.reduced, (p) => { this.grow = p; this.queue_draw(); });
    }

    // Arrow keys go to the nearest room in that direction.
    walk(val) {
        const dir = { [Gdk.KEY_Left]: [-1, 0], [Gdk.KEY_Right]: [1, 0], [Gdk.KEY_Up]: [0, -1], [Gdk.KEY_Down]: [0, 1] }[val];
        const from = Object.keys(this.rooms).find((id) => this.rooms[id].has_focus);
        if (!dir || !from) return false;
        const centre = (id) => {
            const r = this.at(id);
            return [r[0] + r[2] / 2, r[1] + r[3] / 2];
        };
        const [x, y] = centre(from);
        let best = null;
        for (const id of Object.keys(this.rooms)) {
            const [cx, cy] = centre(id);
            const along = (cx - x) * dir[0] + (cy - y) * dir[1];
            const aside = Math.abs((cx - x) * dir[1] + (cy - y) * dir[0]);
            if (id === from || along <= 4) continue;
            const cost = along + aside * 2.2;
            if (!best || cost < best[0]) best = [cost, id];
        }
        if (best) this.rooms[best[1]].grab_focus();
        return !!best;
    }

    /** True when the house does not fit and the rooms become a list that scrolls. */
    get compact() {
        const { u } = this.ui;
        return this.ui.width < 62 * u || this.ui.height < 40 * u;
    }

    vfunc_get_request_mode() { return Gtk.SizeRequestMode.CONSTANT_SIZE; }

    vfunc_measure(orientation) {
        if (orientation === Gtk.Orientation.HORIZONTAL || !this.compact) return [0, 0, -1, -1];
        const rows = Math.ceil(Object.keys(this.rooms).length / this.columns());
        const h = Math.ceil(rows * 10.6 * this.ui.u + 0.5 * this.ui.u);
        return [h, h, -1, -1];
    }

    columns() { return this.ui.width < 40 * this.ui.u ? 2 : 3; }

    /** The floor of a room: x, y, w, h. */
    at(id) {
        const g = 0.5 * this.ui.u;
        const [w, h] = [this.get_width(), this.get_height()];
        if (this.compact) {
            const n = this.columns();
            const i = this.ui.order.indexOf(id);
            const cw = (w - g) / n;
            const ch = (h - g) / Math.ceil(this.ui.order.length / n);
            return [g + (i % n) * cw, g + Math.floor(i / n) * ch, cw - g, ch - g];
        }
        const [c, r, cs, rs] = ROOMS_AT[id];
        const [cw, ch] = [(w - g) / 12, (h - g) / 6];
        const q = [g + c * cw, g + r * ch, cs * cw - g, rs * ch - g];
        // The shed stands free in the garden.
        if (id === 'scratch') return [q[0] - 0.4 * u2(cw), q[1] + g, q[2] - g, q[3] - 2 * g];
        if (id === 'keys') return [q[0], q[1], q[2] + g, q[3]];
        return q;
    }

    vfunc_size_allocate() {
        for (const [id, r] of Object.entries(this.rooms)) {
            const [x, y, w, h] = this.at(id).map(Math.round);
            const a = new Gdk.Rectangle();
            Object.assign(a, { x, y, width: Math.max(1, w), height: Math.max(1, h) });
            r.size_allocate(a, -1);
        }
    }

    vfunc_snapshot(s) {
        const { pal, u } = this.ui;
        const [w, h] = [this.get_width(), this.get_height()];
        const g = 0.5 * u;
        const ease = (p) => 1 - (1 - Math.min(1, Math.max(0, p))) ** 3;
        const walls = ease(this.grow * 1.8);
        s.push_clip(rect(0, 0, w * walls, h * Math.min(1, 0.25 + walls)));
        if (this.compact) {
            s.append_color(rgba(pal.wall), rect(0, 0, w, h));
        } else {
            const x = g / 2 + 9 * (w - g) / 12 + g / 2;
            const y = g / 2 + 2 * (h - g) / 6 + g / 2;
            const garden = new Gsk.RoundedRect().init(rect(x - g, y - g, w - x + g, h - y + g), size0, size0, round(1.6 * u), size0);
            s.push_rounded_clip(garden);
            s.append_color(rgba(pal.lawn), rect(x - g, y - g, w - x + g, h - y + g));
            s.pop();
            this.trees(s, x, y, w, h);
            s.append_color(rgba(pal.wall), rect(0, 0, x, h));
            s.append_color(rgba(pal.wall), rect(x - 1, 0, w - x + 1, y));
            const [sx, sy, sw, sh] = this.at('scratch');
            s.append_color(rgba(pal.wall), rect(sx - g, sy - g, sw + 2 * g, sh + 2 * g));
        }
        s.pop();
        Object.keys(this.rooms).forEach((id, i) => {
            const p = ease(this.grow * 2.6 - 0.5 - i * 0.07);
            if (p <= 0) return;
            if (p < 1) s.push_opacity(p);
            this.snapshot_child(this.rooms[id], s);
            if (p < 1) s.pop();
        });
        if (!this.compact && this.grow >= 1) this.doors(s, g);
        for (const [id, r] of Object.entries(this.rooms)) {
            if (!r.done || this.grow < 1) continue;
            const [x, y] = this.at(id).map(Math.round);
            s.save();
            s.translate(point(x, y));
            r.tick(s);
            s.restore();
        }
    }

    trees(s, x, y, w, h) {
        const { pal, u } = this.ui;
        const tree = (cx, cy, r) => [C(cx, cy, r, null, { s: 'lawnline', w: 0.18 * u }), C(cx, cy, r * 0.42, 'lawnline', { s: null, a: 0.5 })];
        const left = this.at('scratch')[0] - x;
        draw(s, [
            ...tree(x + left * 0.42, h - 2.6 * u, Math.min(1.7 * u, left * 0.32)), ...tree(x + left * 0.4, h - 7.6 * u, Math.min(1.1 * u, left * 0.22)),
            ...tree(w - 2.2 * u, y + 2 * u, 1.2 * u),
            P(`M${w - 1.2 * u} ${h - 0.9 * u}l.4 -${0.9 * u}M${w - 2 * u} ${h - 0.8 * u}l-.4 -${0.7 * u}`, null, { s: 'lawnline', w: 0.14 * u }),
        ], pal);
    }

    doors(s, g) {
        const { pal, u } = this.ui;
        const d = 2.1 * u;
        for (const [id, side, at] of DOORS) {
            const [x, y, w, h] = this.at(id).map(Math.round);
            const across = side === 'l' || side === 'r';
            const floor = rgba(this.rooms[id].done ? pal.fill : pal.floor);
            const q = Math.round((across ? h : w) * at);
            const [gx, gy] = side === 'r' ? [x + w, y + q] : side === 'l' ? [x - g, y + q] : side === 'b' ? [x + q, y + h] : [x + q, y - g];
            s.append_color(floor, rect(gx - 0.5, gy - 0.5, across ? g + 1 : d, across ? d : g + 1));
            // The door leaf and the arc it swings along, inside the room.
            const a = side === 'r' ? `M${gx} ${gy}h${-d}a${d} ${d} 0 0 0 ${d} ${d}` : side === 'b'
                ? `M${gx} ${gy}v${-d}a${d} ${d} 0 0 1 ${d} ${d}` : `M${gx} ${gy + g}v${d}a${d} ${d} 0 0 0 ${d} ${-d}`;
            draw(s, [P(a, null, { s: 'ink', w: 1.4, sa: 0.5 })], pal);
        }
        const [x, y, w, h] = this.at('overview');
        s.append_color(rgba(pal.pop), rect(x + w / 2 - 1.8 * u, y + h, 3.6 * u, g));
    }
});

const u2 = (cw) => cw * 0.6;
const round = (r) => new Graphene.Size().init(r, r);
const size0 = round(0);
