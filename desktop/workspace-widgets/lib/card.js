// One widget as it stands on the desktop: the pane, its content, and a short note
// when the last refresh failed. The host and the preview both use it.
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import { appIcon, draw } from './draw.js';
import { KEEP_HOURS, loadPicture } from './pictures.js';
import { planPictures } from './budget.js';
import { collectLater } from './collect.js';
import { CSS } from './style.js';

export const CELL = 92;
export const CELL_GAP = 12;

// The bytes of decoded pictures each card holds, to keep all of them under one budget.
const held = new Map();
const heldBytes = () => [...held.values()].reduce((a, b) => a + b, 0);
const TOO_MUCH = 'Its pictures need more memory than widgets may use';

/** The size in pixels of `n` cells at the text size `scale`. */
export const cells = (n, scale = 1) => Math.round((n * CELL + (n - 1) * CELL_GAP) * scale);

let styled = false;
function style() {
    if (styled) return;
    styled = true;
    const provider = new Gtk.CssProvider();
    provider.load_from_string(CSS);
    Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
}

/** What went wrong, short enough for a card. */
export function shortError(error) {
    if (error?.bug) return 'Its code has a mistake';
    const text = String(error?.message ?? '').replace(/\s+/g, ' ').replace(/\.$/, '');
    const [first] = text.split(/(?<=[.!?]) /);
    return first.length > 90 ? `${first.slice(0, 87)}...` : first.replace(/\.$/, '');
}

const timeText = (at) => GLib.DateTime.new_from_unix_local(Math.floor(at / 1000)).format('%H:%M');

export class Card {
    /** `act(action)` runs for a click. Null makes a picture that does nothing. */
    constructor(widget, { act = null, note = () => {}, pictureScale = null, test = false } = {}) {
        style();
        this.act = act;
        this.test = test;
        this.note = note;
        this.drawn = null;
        this.text = null;
        this.widget = widget;
        this.settings = {};
        // No minimum size of its own: a card is as large as its cells, whatever is in it.
        this.root = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, css_classes: ['workspace-widget'], overflow: Gtk.Overflow.HIDDEN });
        this.scroller = new Gtk.ScrolledWindow({ hscrollbar_policy: Gtk.PolicyType.EXTERNAL, vscrollbar_policy: Gtk.PolicyType.AUTOMATIC, vexpand: true, hexpand: true });
        this.holder = new Gtk.Box({ css_classes: ['content'] });
        this.scroller.child = this.holder;
        this.foot = new Gtk.Label({ css_classes: ['note'], xalign: 0, ellipsize: Pango.EllipsizeMode.END, visible: false });
        this.root.append(this.scroller);
        this.root.append(this.foot);
        this.root.update_property([Gtk.AccessibleProperty.LABEL], [widget.manifest?.name ?? widget.id]);
        this.pictures = new Map();
        // The job behind each picture, see loadPicture().
        this.jobs = new Map();
        // Bytes each picture takes: what the plan allows while it loads, then what came.
        this.bytes = new Map();
        // When each picture from the web was loaded. Its address may show a new one by now.
        this.since = new Map();
        this.waiting = new Set();
        this.asked = [];
        this.pictureScale = pictureScale;
        // Did a picture of the shown tree not come? Then the next refresh asks again.
        this.missing = false;
        // On a screen with another scale its pictures need another size.
        this.root.connect('notify::scale-factor', () => {
            if (this.pictureScale === null && this.pictures.size > 0) this.#again();
        });
    }

    /** Give back the memory of its pictures. */
    close() {
        held.delete(this);
        if (this.pictures.size > 0) collectLater();
        for (const key of [...this.pictures.keys()]) this.#drop(key);
    }

    // The shown tree has no use for this picture.
    #drop(key) {
        this.jobs.get(key).gone = true;
        this.#forget(key);
    }

    #forget(key) {
        this.pictures.delete(key);
        this.jobs.delete(key);
        this.bytes.delete(key);
        this.since.delete(key);
    }

    #isOld(key) {
        return Date.now() - this.since.get(key) >= KEEP_HOURS * 3600000;
    }

    #count() {
        const sum = [...this.bytes.values()].reduce((a, b) => a + b, 0);
        if (sum > 0) held.set(this, sum);
        else held.delete(this);
    }

    setSize([columns, rows], scale = 1) {
        const redraw = scale !== (this.scale ?? 1) && this.text !== null;
        this.scale = scale;
        this.width = cells(columns, scale);
        this.height = cells(rows, scale);
        this.root.set_size_request(this.width, this.height);
        if (rows === 1) this.root.add_css_class('small');
        else this.root.remove_css_class('small');
        if (redraw) this.#again();
    }

    /** Redraw the shown tree in place, for example after an accent change. */
    redraw() {
        this.#again();
    }

    /** Draw the shown tree once more. */
    #again() {
        if (this.text === null) return;
        const tree = JSON.parse(this.text);
        this.text = null;
        this.show(tree);
    }

    #fill(w, centered) {
        const old = this.holder.get_first_child();
        if (old) this.holder.remove(old);
        w.hexpand = true;
        w.valign = centered ? Gtk.Align.CENTER : Gtk.Align.FILL;
        this.holder.append(w);
    }

    /** Show a tree. The same tree twice changes nothing, unless a picture is missing or a day old. */
    show(tree) {
        const text = JSON.stringify(tree);
        if (text === this.text && !this.missing && ![...this.since.keys()].some((key) => this.#isOld(key))) return;
        this.text = text;
        const now = draw(tree, {
            act: (a) => this.act?.(a),
            appIcon,
            scale: this.scale ?? 1,
            note: this.note,
            picture: (...a) => this.#ask(...a),
        }, this.drawn);
        this.#loadAsked();
        this.#fill(now.root, false);
        this.drawn = now;
        now.refocus();
    }

    /** A short message in place of content, with one button at most: [label, run]. */
    message(title, body, button = null) {
        this.text = null;
        this.drawn = null;
        this.close();
        const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
        box.append(new Gtk.Label({ label: title, wrap: true, xalign: 0, css_classes: ['bold'] }));
        if (body) box.append(new Gtk.Label({ label: body, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR, xalign: 0, css_classes: ['text-small'] }));
        if (button) {
            const b = new Gtk.Button({ label: button[0], css_classes: ['act', 'accent'], halign: Gtk.Align.START, margin_top: 4 });
            b.connect('clicked', button[1]);
            box.append(b);
        }
        this.#fill(box, true);
    }

    /** Say under the content that it is old, and why. Null takes the note away. */
    stale(error, at) {
        this.foot.visible = error !== null;
        if (error === null) return;
        this.foot.label = at ? `${shortError(error)}. From ${timeText(at)}` : shortError(error);
        this.foot.tooltip_text = error.message;
    }

    // Drawing asks for its pictures first. They load once the whole tree is known,
    // so that they can share the card's budget.
    #ask(src, width, height, cover) {
        return new Promise((resolve, reject) => this.asked.push({ src, width, height, cover, resolve, reject }));
    }

    #loadAsked() {
        const asked = this.asked;
        this.asked = [];
        this.missing = false;
        held.delete(this);
        const scale = this.pictureScale ?? Math.max(1, this.root.get_scale_factor());
        const { wanted, tooMuch } = planPictures(asked, { width: this.width, height: this.height, scale }, heldBytes());
        // Pictures the new tree does not use go now, and so do old ones.
        for (const key of [...this.pictures.keys()]) {
            if (wanted.has(key) && !tooMuch && !this.#isOld(key)) continue;
            this.#drop(key);
            collectLater();
        }
        this.#count();
        if (tooMuch) {
            this.missing = true;
            const e = new Error(TOO_MUCH);
            for (const a of asked) a.reject(e);
            this.note(TOO_MUCH);
            this.stale({ message: TOO_MUCH }, null);
            return;
        }
        for (const [key, p] of wanted) {
            // A refresh draws the same pictures again, so the last ones stay.
            if (!this.pictures.has(key)) {
                this.bytes.set(key, p.w * p.h * 4);
                const job = { gone: false };
                const loading = loadPicture(this.widget, this.settings, p.src, p.w, p.h, p.cover, this.test, job)
                    .then((r) => {
                        if (this.pictures.get(key) === loading) {
                            this.bytes.set(key, r.bytes.length);
                            this.#count();
                        }
                        // GLib.Bytes takes a copy, so the JavaScript one goes at the next collection.
                        collectLater();
                        return Gdk.MemoryTexture.new(r.width, r.height, Gdk.MemoryFormat.R8G8B8A8, new GLib.Bytes(r.bytes), r.stride);
                    });
                this.pictures.set(key, loading);
                this.jobs.set(key, job);
                if (/^https?:/i.test(p.src)) this.since.set(key, Date.now());
                this.waiting.add(loading);
                loading.catch(() => {
                    if (this.pictures.get(key) !== loading) return;
                    this.#forget(key);
                    if (/^https?:/i.test(p.src)) this.missing = true;
                    this.#count();
                }).finally(() => this.waiting.delete(loading));
            }
            const loading = this.pictures.get(key);
            const job = this.jobs.get(key);
            // One that was dropped says nothing, so it leaves no line in the log.
            for (const i of p.asked) loading.then(asked[i].resolve, (e) => { if (!job.gone) asked[i].reject(e); });
        }
        this.#count();
    }

    /** Resolves when every picture is there or has failed. */
    async settled() {
        while (this.waiting.size > 0) await Promise.allSettled([...this.waiting]);
    }

    /** Is the content larger than the card? Only known once the card is on a surface. */
    overflow() {
        const [h, v] = [this.scroller.hadjustment, this.scroller.vadjustment];
        return { x: Math.max(0, Math.round(h.upper - h.page_size)), y: Math.max(0, Math.round(v.upper - v.page_size)) };
    }
}
