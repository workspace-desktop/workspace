// Small widgets the tour's pages share.

import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';

import { draw, point } from './paint.js';
import { glyph, logo } from './rooms.js';

/** Draws a list of shapes, scaled to fit its box. `zoom` and `turn` (degrees) move it out of it. */
export const Art = GObject.registerClass(class TourArt extends Gtk.Widget {
    _init(w, h, shapes, pal, { width = 0, height = 0, line = null, stroke = 2.6, ...props } = {}) {
        super._init({ accessible_role: Gtk.AccessibleRole.PRESENTATION, ...props });
        Object.assign(this, { w, h, shapes, pal, line, stroke, want: [width || w, height || h] });
    }

    vfunc_measure(orientation) {
        const n = this.want[orientation === Gtk.Orientation.HORIZONTAL ? 0 : 1];
        return [n, n, -1, -1];
    }

    set(shapes) {
        this.shapes = shapes;
        this.queue_draw();
    }

    vfunc_snapshot(s) {
        const k = Math.min(this.get_width() / this.w, this.get_height() / this.h);
        if (!(k > 0)) return;
        s.translate(point(this.get_width() / 2, this.get_height() / 2));
        if (this.turn) s.rotate(this.turn);
        s.scale(k * (this.zoom ?? 1), k * (this.zoom ?? 1));
        s.translate(point(-this.w / 2, -this.h / 2));
        draw(s, this.shapes, this.pal, { line: this.line, width: this.stroke, widget: this });
    }
});

export function icon(name, colour, pal, size) {
    return new Art(24, 24, glyph(name, colour), pal, { width: size, height: size, valign: Gtk.Align.CENTER });
}

export function wMark(pal, size, keel = 'ink') {
    return new Art(64, 64, logo('brand', keel), pal, { width: size, height: size, valign: Gtk.Align.CENTER, halign: Gtk.Align.CENTER });
}

export function label(text, cls, props = {}) {
    const l = new Gtk.Label({ label: text, xalign: 0, wrap: true, ...props });
    for (const c of cls.split(' ').filter(Boolean)) l.add_css_class(c);
    return l;
}

export function box(vertical, spacing, children = [], cls = '', props = {}) {
    const b = new Gtk.Box({ orientation: vertical ? Gtk.Orientation.VERTICAL : Gtk.Orientation.HORIZONTAL, spacing, ...props });
    for (const c of cls.split(' ').filter(Boolean)) b.add_css_class(c);
    for (const c of children.filter(Boolean)) b.append(c);
    return b;
}

/** A button. `child` is text or a widget; `name` is what a screen reader says. */
export function button(child, cls, onClick, { name = null, ...props } = {}) {
    const b = new Gtk.Button({ ...(typeof child === 'string' ? { label: child } : { child }), ...props });
    for (const c of ['t-btn', ...cls.split(' ').filter(Boolean)]) b.add_css_class(c);
    if (name) say(b, name);
    if (onClick) b.connect('clicked', onClick);
    return b;
}

/** Give `widget` its spoken name, and a description if there is one. */
export function say(widget, name, description = null) {
    const p = [Gtk.AccessibleProperty.LABEL];
    const v = [name];
    if (description) {
        p.push(Gtk.AccessibleProperty.DESCRIPTION);
        v.push(description);
    }
    widget.update_property(p, v);
}

/** Read `text` out without moving the focus. */
export function announce(widget, text) {
    widget.announce?.(text, Gtk.AccessibleAnnouncementPriority.MEDIUM);
}

/** Call `fn(0 to 1)` every frame for `ms`. With reduced motion it calls fn(1) once. */
export function animate(widget, ms, reduced, fn, done = null) {
    if (reduced || ms <= 0) {
        fn(1);
        done?.();
        return () => {};
    }
    let start = 0;
    let id = widget.add_tick_callback((_w, clock) => {
        const now = clock.get_frame_time() / 1000;
        start ||= now;
        const p = Math.min(1, (now - start) / ms);
        fn(p);
        if (p < 1) return GLib.SOURCE_CONTINUE;
        id = 0;
        done?.();
        return GLib.SOURCE_REMOVE;
    });
    return () => {
        if (id) widget.remove_tick_callback(id);
        id = 0;
    };
}

/** Run `fn(keyval, state)` for key presses before the widgets see them. True stops the key. */
export function onKey(widget, fn) {
    const c = new Gtk.EventControllerKey({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
    c.connect('key-pressed', (_c, val, _code, state) => fn(val, state & Gtk.accelerator_get_default_mod_mask()) === true);
    widget.add_controller(c);
}

export const ESC = Gdk.KEY_Escape;
