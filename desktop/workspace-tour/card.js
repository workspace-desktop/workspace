// The lesson card: a small layer surface beside the real desktop. It shows the
// steps, ticks them off and never covers the middle of the screen.

import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import Layer from 'gi://Gtk4LayerShell?version=1.0';

import { ROOM } from './copy.js';
import { DEMOS } from './demos.js';
import { R } from './paint.js';
import { ROOMS_AT } from './plan.js';
import { glyph } from './rooms.js';
import { Art, ESC, animate, announce, box, button, icon, label, onKey, say } from './widgets.js';

const PAD = 2;

/** The house as a small map, this room in the second colour. */
function miniMap(ui, id, done) {
    const g = [];
    for (const [room, [x, y, w, h]] of Object.entries(ROOMS_AT)) {
        const f = room === id ? 'f1' : done.has(room) ? 'f3' : 'floor';
        g.push(R(x * 8 + PAD, y * 8 + PAD, w * 8, h * 8, 0, f, { s: 'ink', w: 1.6 }));
    }
    return new Art(96 + 2 * PAD, 48 + 2 * PAD, g, ui.pal, { width: 5.6 * ui.u, height: 2.9 * ui.u, valign: Gtk.Align.CENTER });
}

export class Card {
    /** `on` has the handlers: plan, next, show, skip, again, mute, seen, keep, open, sample. */
    constructor(app, ui, on) {
        Object.assign(this, { app, ui, on, right: false, rows: [] });
        const win = this.win = new Gtk.Window({ application: app, title: 'Workspace tour', css_classes: ['tour'], decorated: false, resizable: false });
        Layer.init_for_window(win);
        Layer.set_namespace(win, 'workspace-tour-card');
        Layer.set_layer(win, Layer.Layer.OVERLAY);
        this.place();
        // Take the keyboard once, then share it, so Tab works at once and the
        // sample windows can still be typed into.
        Layer.set_keyboard_mode(win, Layer.KeyboardMode.EXCLUSIVE);
        win.connect('realize', () => win.get_surface().connect('event', (_s, event) => {
            if (event.get_event_type() !== Gdk.EventType.FOCUS_CHANGE) return false;
            this.has = event.get_in();
            if (this.has && !this.away) Layer.set_keyboard_mode(win, Layer.KeyboardMode.ON_DEMAND);
            return false;
        }));
        win.connect('close-request', () => { on.plan(); return true; });
        onKey(win, (val) => {
            if (val === Gdk[`KEY_${ui.cardKey}`] && this.def?.samples.length) {
                on.sample();
                return true;
            }
            if (val !== ESC) return false;
            on.plan();
            return true;
        });
    }

    place() {
        const { win, right } = this;
        Layer.set_anchor(win, Layer.Edge.TOP, true);
        Layer.set_anchor(win, Layer.Edge.LEFT, !right);
        Layer.set_anchor(win, Layer.Edge.RIGHT, right);
    }

    /** Stand at the right edge of the screen, or at the left one. */
    side(right) {
        if (this.right === right) return;
        this.right = right;
        this.mover.child.set(glyph(right ? 'left' : 'right', 'ink'));
        this.place();
    }

    /** The overview and the panels read the keyboard themselves, so the card lets go of it. */
    release(away) {
        if (this.away === away || !this.win) return;
        this.away = away;
        if (away) Layer.set_keyboard_mode(this.win, Layer.KeyboardMode.NONE);
        // Without sample windows the card is all there is to type in, so it takes the keyboard back.
        else if (!this.def?.samples.length) this.grab();
        else Layer.set_keyboard_mode(this.win, Layer.KeyboardMode.ON_DEMAND);
    }

    /** Give the card the keyboard back (F6 in a sample window, see `cardKey`). */
    grab() {
        if (this.win && !this.has) Layer.set_keyboard_mode(this.win, Layer.KeyboardMode.EXCLUSIVE);
    }

    /** Fill the card for room `id`. `def` is its lesson, `done` the viewed rooms. */
    open(id, def, done, muted) {
        const { ui, on } = this;
        const { u, pal } = ui;
        Object.assign(this, { id, def });
        const c = ROOM[id];
        this.sound = button(icon(muted ? 'mute' : 'sound', 'ink', pal, 1.3 * u), 'tool', () => on.mute(), { tooltip_text: 'Music' });
        this.setMuted(muted);
        const tools = box(false, 0.35 * u, [
            this.sound,
            (this.mover = button(icon(this.right ? 'left' : 'right', 'ink', pal, 1.3 * u), 'tool', () => { this.moved = true; this.side(!this.right); }, { name: 'Move this card to the other side', tooltip_text: 'Move to the other side' })),
            button(icon('close', 'ink', pal, 1.3 * u), 'tool', () => on.plan(), { name: 'Back to the floor plan', tooltip_text: 'Back to the floor plan' }),
        ], '', { halign: Gtk.Align.END });
        this.title = label(c.name, 'h3');
        this.line = label(c.pitch, 'say', { max_width_chars: 30 });
        const head = box(true, 0.3 * u, [label(c.plain, 'kicker'), this.title, this.line]);
        this.stampAt = box(false, 0, [], '', { hexpand: true, halign: Gtk.Align.CENTER });
        this.list = box(true, 0, [], '');
        this.extra = box(true, 0.6 * u);
        this.foot = box(true, 0.6 * u, [], 'inset');
        // The steps scroll when large text makes them taller than the screen. The buttons stay in view.
        const scroll = this.scroll = new Gtk.ScrolledWindow({
            child: box(true, 0.85 * u, [head, this.list, this.extra], 'inset', { margin_top: 0.2 * u, margin_bottom: 0.2 * u }), hscrollbar_policy: Gtk.PolicyType.NEVER,
            propagate_natural_height: true, propagate_natural_width: true, max_content_height: Math.round(ui.height - 14.5 * u),
        });
        this.win.set_child(box(true, 0.65 * u, [box(false, 0.6 * u, [miniMap(ui, id, done), this.stampAt, tools], 'inset'), scroll, this.foot], 'card', {
            width_request: Math.round(23.5 * u),
        }));
        this.rows = def.steps.map((s) => this.row(s));
        this.rows.forEach((r) => this.list.append(r.box));
        if (def.off) this.offRoom();
        else this.at(0);
        this.win.present();
        announce(this.win, `${c.name}. ${c.plain}. ${c.pitch}`);
    }

    row(step) {
        const { u, pal } = this.ui;
        const tick = box(false, 0, [], 'tick', { valign: Gtk.Align.START, margin_top: 2 });
        const text = label(step.text, 'text', { max_width_chars: 32 });
        const how = step.how ? label(step.how, 'how', { max_width_chars: 34 }) : null;
        const b = box(false, 0.7 * u, [tick, box(true, 0.15 * u, [text, how], '', { hexpand: true })], 'step later');
        return { box: b, tick, step, mark: () => tick.append(icon('check', '#ffffff', pal, 1.25 * u)) };
    }

    /** Step `i` is the current one. */
    at(i) {
        const { u } = this.ui;
        const { def, on } = this;
        this.rows.forEach((r, k) => {
            r.box.remove_css_class('now');
            if (k <= i) r.box.remove_css_class('later');
        });
        const step = def.steps[i];
        if (!step) return;
        this.rows[i].box.add_css_class('now');
        say(this.rows[i].box, `Step ${i + 1} of ${def.steps.length}: ${step.text} ${step.how ?? ''}`);
        announce(this.win, `${step.text} ${step.how ?? ''}`);
        this.showDemo(null);
        // Once the new row has its size, bring it into view.
        if (i) GLib.idle_add(GLib.PRIORITY_LOW, () => {
            if (this.rows[i]?.box.get_mapped()) this.scroll.child.scroll_to?.(this.rows[i].box, null);
            return GLib.SOURCE_REMOVE;
        });
        const main = step.button ?? 'Show me';
        this.setFoot([
            button(main, step.button ? 'main' : '', () => (step.show ? on.show(step) : this.showDemo(step.demo))),
            button('Skip', '', () => on.skip(), { name: 'Skip this step' }),
            button('Floor plan', 'link', () => on.plan(), { margin_start: Math.round(0.3 * u) }),
        ]);
        if (def.samples.length) this.foot.append(label(`No mouse? ${this.ui.cardKey} goes between windows and card.`, 'small soft', { max_width_chars: 36 }));
    }

    /** A step is over: tick it and go on. */
    done(i, how) {
        const r = this.rows[i];
        r.box.remove_css_class('now');
        if (how === 'done') {
            r.box.add_css_class('done');
            r.mark();
        } else {
            r.box.add_css_class('later');
        }
        this.at(i + 1);
    }

    showDemo(id) {
        this.stopDemo?.();
        this.stopDemo = null;
        this.demo?.unparent();
        this.demo = null;
        if (!id) return;
        const { ui } = this;
        const art = this.demo = new Art(240, 130, DEMOS[id](1), ui.pal, { width: 21 * ui.u, height: 11.4 * ui.u, line: 'ink', stroke: 2 });
        this.extra.prepend(art);
        const loop = (n) => {
            this.stopDemo = animate(art, 2600, ui.reduced, (p) => art.set(DEMOS[id](Math.min(1, Math.sin(p * Math.PI) * 1.25))), () => n > 0 && !ui.reduced && loop(n - 1));
        };
        loop(4);
        announce(this.win, 'The card shows a small picture of the movement.');
    }

    setFoot(buttons) {
        let c;
        while ((c = this.foot.get_first_child())) c.unparent();
        this.foot.append(box(false, 0.5 * this.ui.u, buttons));
        // The old buttons had the focus, and Tab should go on from here.
        buttons[0].grab_focus();
    }

    /** A line under the steps, such as "No free workspace". */
    note(text, action = null) {
        this.noteBox?.unparent();
        this.noteBox = null;
        if (!text) return;
        const { u } = this.ui;
        this.noteBox = box(true, 0.5 * u, [label(text, '', { max_width_chars: 34 }), action && button(action[0], '', action[1], { halign: Gtk.Align.START })], 'note');
        this.extra.append(this.noteBox);
        announce(this.win, text);
    }

    /** "Keep what I changed", off until the person says so. */
    keepSwitch(active) {
        if (this.keeper) return;
        this.keeper = new Gtk.CheckButton({ label: 'Keep what I changed', active });
        this.keeper.connect('toggled', () => this.on.keep(this.keeper.active));
        this.extra.append(box(true, 0.2 * this.ui.u, [this.keeper, label('Otherwise it goes back when you leave this room.', 'small soft', { max_width_chars: 36 })]));
    }

    offRoom() {
        const { def, on, id } = this;
        this.note(def.off);
        this.setFoot([
            button('Open its settings', '', () => on.open(def.page)),
            button('Good to know', 'main', () => on.seen()),
        ]);
    }

    finish(id, count, total, next) {
        const { on, ui } = this;
        const { u, pal } = ui;
        const c = ROOM[id];
        this.showDemo(null);
        this.line.set_label(c.sold);
        const stamp = new Art(120, 56, [R(4, 4, 112, 48, 8, null, { s: 'tick', w: 4 }), { x: 60, y: 28, text: 'Viewed', size: 27, serif: true, italic: true, weight: 700, f: 'tick' }],
            { ...pal, tick: pal.dark ? '#57c785' : pal.tick }, { width: 5.8 * u, height: 2.7 * u, valign: Gtk.Align.CENTER });
        this.stampAt.append(stamp);
        animate(stamp, 240, ui.reduced, (p) => {
            stamp.zoom = 1.8 - 0.8 * p * p;
            stamp.opacity = p;
            stamp.queue_draw();
        });
        if (this.def.tip) this.note(this.def.tip);
        const where = c.where ? ` Later you find it in Settings, under ${c.where}.` : '';
        this.extra.append(label(`${count} of ${total} rooms viewed.${where}`, 'small soft', { max_width_chars: 36 }));
        const first = next ? button(`Next: ${ROOM[next].name}`, 'main', () => on.next(next)) : button('Get the keys', 'main', () => on.deed());
        this.setFoot([first, button('Floor plan', '', () => on.plan()), button('Again', 'link', () => on.again(id))]);
        announce(this.win, `Room viewed. ${c.sold} ${count} of ${total}.`);
    }

    setMuted(muted) {
        this.sound.child.set(glyph(muted ? 'mute' : 'sound', 'ink'));
        say(this.sound, muted ? 'Turn the music on' : 'Turn the music off');
    }

    close() {
        this.stopDemo?.();
        this.win?.destroy();
        this.win = null;
    }
}
