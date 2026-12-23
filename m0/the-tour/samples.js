// The tour's own windows: Notes, Postcard and Music. Nobody else's windows are
// ever touched, so there has to be something to push around.

import Gdk from 'gi://Gdk?version=4.0';
import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';

import { drawCard } from './scenes.js';
import { box, label, onKey, say } from './widgets.js';

const Card = GObject.registerClass(class TourCard extends Gtk.Widget {
    _init(name, w, h, props = {}) {
        super._init({ overflow: Gtk.Overflow.HIDDEN, accessible_role: Gtk.AccessibleRole.IMG, ...props });
        Object.assign(this, { card: name, want: [w, h] });
    }

    vfunc_measure(o) {
        const n = this.want[o === Gtk.Orientation.HORIZONTAL ? 0 : 1];
        return [Math.min(n, 120), n, -1, -1];
    }

    vfunc_snapshot(s) { drawCard(s, this.card, this.get_width(), this.get_height()); }
});

const BODY = {
    Notes: (u) => [box(true, 0.6 * u, [
        label('Saturday', 's-head'), label('Buy bread', 's-line'), label('Call Ines about the boat', 's-line'),
        label('Water the tall plant', 's-line'), label('Not the small one. It knows why.', 's-line s-dim'),
    ], 's-notes'), 20, 17],
    Postcard: (u) => {
        const c = new Card('lighthouse', 28 * u, 18.7 * u, { hexpand: true, vexpand: true });
        say(c, 'A lighthouse at sunset');
        return [c, 28, 19];
    },
    Music: (u) => {
        const cover = new Card('duck', 8 * u, 8 * u, { valign: Gtk.Align.CENTER, halign: Gtk.Align.START, css_classes: ['s-cover'] });
        say(cover, 'A rubber duck at sea');
        const bar = new Gtk.ProgressBar({ fraction: 0.4, hexpand: true, css_classes: ['s-bar'] });
        say(bar, 'Two minutes of five played');
        return [box(false, 1.3 * u, [cover, box(true, 0.3 * u, [
            label('Harbour Song', 's-head'), label('The Rubber Orchestra', 's-line s-dim'), bar,
        ], '', { valign: Gtk.Align.CENTER, hexpand: true })], 's-music'), 25, 12];
    },
};

export class Samples {
    constructor(app, ui, toCard) {
        Object.assign(this, { app, ui, toCard, open: new Map(), keep: false });
    }

    /** Open the windows `names`. One the person closes comes back while the lesson needs it. */
    show(names) {
        this.keep = true;
        for (const name of names) this.one(name);
    }

    one(name) {
        if (this.open.has(name)) return;
        const { u } = this.ui;
        const [child, w, h] = BODY[name](u);
        const win = new Gtk.Window({ application: this.app, title: name, default_width: Math.round(w * u), default_height: Math.round(h * u), css_classes: ['tour-sample'] });
        child.add_css_class('s-root');
        win.set_child(child);
        onKey(win, (val) => {
            if (val !== Gdk[`KEY_${this.ui.cardKey}`]) return false;
            this.toCard();
            return true;
        });
        win.connect('close-request', () => {
            this.open.delete(name);
            if (this.keep) this.onClosed?.(name);
            return false;
        });
        this.open.set(name, win);
        win.present();
    }

    close() {
        this.keep = false;
        for (const w of this.open.values()) w.destroy();
        this.open.clear();
    }
}
