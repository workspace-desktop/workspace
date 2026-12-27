// Widgets for the bar's edit mode that GTK's own boxes cannot do: children at
// any place and size (Stage), and things in the bar that grow and shrink (Gap,
// Room). `Motion` moves them on the frame clock and stops when all of them rest.

import Cairo from 'cairo';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import Graphene from 'gi://Graphene';
import Gsk from 'gi://Gsk?version=4.0';
import Gtk from 'gi://Gtk?version=4.0';

import { animationScale } from './intro-wait.js';
import { Spring } from './motion.js';

/** Runs `step(seconds)` functions once per frame until each returns false. */
export class Motion {
    constructor(widget, still) {
        this.widget = widget;
        this.still = still; // no animations: every spring is at its end at once
        this.steps = new Set();
        this.tick = 0;
        this.last = 0;
    }

    run(step) {
        this.steps.add(step);
        if (this.tick) return;
        this.last = 0;
        this.tick = this.widget.add_tick_callback((_w, clock) => {
            const now = clock.get_frame_time() / 1e6;
            const dt = this.last ? Math.min(0.1, now - this.last) / animationScale() : 0;
            this.last = now;
            for (const s of [...this.steps]) {
                let more = false;
                try {
                    more = s(this.still ? 60 : dt);
                } catch (e) {
                    logError(e, 'workspace-bar: edit mode animation');
                }
                if (!more) this.steps.delete(s);
            }
            if (this.steps.size) return GLib.SOURCE_CONTINUE;
            this.tick = 0;
            return GLib.SOURCE_REMOVE;
        });
    }

    /** Moves `spring` and hands its value to `show` in every frame. */
    spring(spring, show) {
        if (this.still) spring.jump(spring.to);
        show(spring.value);
        spring.show = show;
        if (spring.resting) return;
        spring.run ??= (dt) => {
            const more = spring.step(dt);
            spring.show(spring.value);
            return more;
        };
        this.run(spring.run);
    }

    /** `show(seconds)` in every frame for `length` seconds, then `done()`. */
    timed(length, show, done = () => {}) {
        let t = 0;
        show(this.still ? length : 0);
        this.run((dt) => {
            t += dt;
            show(Math.min(t, length));
            if (t < length) return true;
            done();
            return false;
        });
    }

    stop() {
        if (this.tick) this.widget.remove_tick_callback(this.tick);
        this.tick = 0;
        this.steps.clear();
    }
}

const { HORIZONTAL, VERTICAL } = Gtk.Orientation;

export const Stage = GObject.registerClass({ GTypeName: 'WorkspaceBarStage' }, class extends Gtk.Widget {
    _init(width = 0, height = 0) {
        super._init({ overflow: Gtk.Overflow.VISIBLE });
        this._size = [width, height];
        this._places = new Map();
    }

    /** Puts `child` at `{ x, y, scale, width, height }`; x and y are its middle. */
    put(child, place) {
        const old = this._places.get(child);
        if (!old) child.set_parent(this);
        this._places.set(child, { scale: 1, ...old, ...place });
        this.queue_allocate();
        return child;
    }

    take(child) {
        if (this._places.delete(child)) child.unparent();
    }

    /** GTK wants a widget to be empty before it goes. */
    clear() {
        for (const child of [...this._places.keys()]) this.take(child);
    }

    vfunc_measure(orientation) {
        // GTK warns about a child that is allocated without being measured.
        for (const child of this._places.keys()) child.measure(orientation, -1);
        const size = this._size[orientation === HORIZONTAL ? 0 : 1];
        return [size, size, -1, -1];
    }

    vfunc_size_allocate() {
        for (const [child, p] of this._places) {
            if (!child.get_visible()) continue;
            const w = Math.max(p.width ?? child.measure(HORIZONTAL, -1)[1], child.measure(HORIZONTAL, -1)[0]);
            const h = Math.max(p.height ?? child.measure(VERTICAL, w)[1], child.measure(VERTICAL, w)[0]);
            const s = Math.max(0.001, p.scale);
            const at = new Graphene.Point({ x: p.x - w * s / 2, y: p.y - h * s / 2 });
            child.allocate(w, h, -1, new Gsk.Transform().translate(at).scale(s, s));
        }
        // A menu on it follows its content, which GTK leaves to the parent.
        for (let c = this.get_first_child(); c; c = c.get_next_sibling()) {
            if (c instanceof Gtk.Popover && c.get_visible()) c.present();
        }
    }
});

// The tray takes the look of the bar's menus from every theme: themes style
// `popover.workspace-menu > contents`, so these two carry those node names.
export const TrayStage = GObject.registerClass(
    { GTypeName: 'WorkspaceBarTrayStage', CssName: 'popover' }, class extends Stage {});
export const TrayCard = GObject.registerClass(
    { GTypeName: 'WorkspaceBarTrayCard', CssName: 'contents' }, class extends Gtk.Box {});

const FADE = { top: 26, bottom: 50 }; // px in which the scrolled content goes
const SHADE = 16; // px of shadow at an edge with more behind it

// Holds a scrolled window. Where it has more to show, the content fades out
// instead of ending in a hard cut, and a small shadow lies on that edge.
export const ScrollFade = GObject.registerClass({ GTypeName: 'WorkspaceBarScrollFade' }, class extends Gtk.Widget {
    _init(scroll) {
        super._init({ layout_manager: new Gtk.BinLayout(), vexpand: true });
        this._scroll = scroll;
        scroll.set_parent(this);
        this._at = scroll.get_vadjustment();
        for (const change of ['changed', 'value-changed']) this._at.connect(change, () => this.queue_draw());
    }

    /** GTK wants a widget to be empty before it goes. */
    clear() {
        this._scroll?.unparent();
        this._scroll = null;
    }

    vfunc_snapshot(snapshot) {
        if (!this._scroll) return;
        const [w, h] = [this.get_width(), this.get_height()];
        const { value, upper, page_size: page } = this._at;
        // How much of each effect: all of it once a third of a row is hidden.
        const [above, below] = [value, upper - page - value].map((v) => Math.min(1, Math.max(0, v / 30)));
        if (above <= 0 && below <= 0) return this.snapshot_child(this._scroll, snapshot);
        const area = new Graphene.Rect();
        area.init(0, 0, w, h);
        const paint = (stops) => {
            const cr = snapshot.append_cairo(area);
            const fill = new Cairo.LinearGradient(0, 0, 0, h);
            for (const [at, alpha] of stops) fill.addColorStopRGBA(at / h, 0, 0, 0, alpha);
            cr.setSource(fill);
            cr.paint();
            cr.$dispose();
        };
        snapshot.push_mask(Gsk.MaskMode.ALPHA);
        paint([[0, 1 - above], [FADE.top, 1], [h - FADE.bottom, 1], [h - 7, 1 - below]]);
        snapshot.pop();
        this.snapshot_child(this._scroll, snapshot);
        snapshot.pop();
        paint([[0, 0.11 * above], [SHADE, 0], [h - SHADE, 0], [h, 0.13 * below]]);
    }
});

// Something in a slot whose length along the bar is set from outside. Its one
// child sits in the middle at its own size and may be larger than the length.
const Length = GObject.registerClass({ GTypeName: 'WorkspaceBarLength' }, class extends Gtk.Widget {
    _init(horizontal, child = null) {
        super._init({ overflow: Gtk.Overflow.VISIBLE });
        this._along = horizontal ? HORIZONTAL : VERTICAL;
        this._length = 0;
        this._child = child;
        child?.set_parent(this);
    }

    get child() {
        return this._child;
    }

    get length() {
        return this._length;
    }

    set length(v) {
        const n = Math.max(0, Math.round(v));
        if (n === this._length) return;
        this._length = n;
        this.queue_resize();
    }

    /** GTK wants a widget to be empty before it goes. */
    clear() {
        this._child?.unparent();
        this._child = null;
    }

    vfunc_measure(orientation) {
        this._child?.measure(orientation, -1);
        const size = orientation === this._along ? this._length : 0;
        return [size, size, -1, -1];
    }

    vfunc_size_allocate(width, height) {
        if (!this._child) return;
        const w = this._child.measure(HORIZONTAL, -1)[1];
        const h = this._child.measure(VERTICAL, w)[1];
        const at = new Graphene.Point({ x: Math.round((width - w) / 2), y: Math.round((height - h) / 2) });
        this._child.allocate(w, h, -1, new Gsk.Transform().translate(at));
    }
});

/** The room a part gets in the bar before it is there. */
export const Room = GObject.registerClass({ GTypeName: 'WorkspaceBarRoom' }, class extends Length {
    _init(horizontal, child = null) {
        super._init(horizontal, child);
        this.spring = new Spring(0);
    }
});

// The plus sign is small, the place to click it is not. It takes half of the
// space to the parts next to it, and the whole thickness of the bar.
const Plus = GObject.registerClass({ GTypeName: 'WorkspaceBarPlus' }, class extends Gtk.Button {
    vfunc_contains(x, y) {
        const [w, h] = [this.get_width(), this.get_height()];
        const [dx, dy] = this.across ? [5, 24] : [24, 5];
        return x >= -dx && y >= -dy && x < w + dx && y < h + dy;
    }
});

/** A plus sign between two parts, with the space it takes. */
export const Gap = GObject.registerClass({ GTypeName: 'WorkspaceBarGap' }, class extends Length {
    _init(horizontal, onClick) {
        const image = new Gtk.Image({ icon_name: 'list-add-symbolic' });
        const button = new Plus({ child: image, focusable: false });
        button.across = horizontal;
        button.add_css_class('bar-insert-point');
        super._init(horizontal, button);
        this.button = button;
        this.image = image;
        this._isInsertPoint = true; // the bar's right-click router looks for this
        this.spring = new Spring(0); // the length
        this.disc = new Spring(0); // the plus sign's size
        button.connect('clicked', () => onClick(this));
        this.size = 0;
    }

    get size() {
        return this._disc;
    }

    set size(v) {
        const n = Math.max(0, Math.round(v));
        if (n === this._disc) return;
        this._disc = n;
        this.button.set_visible(n >= 4);
        this.button.set_size_request(n, n);
        this.image.set_pixel_size(Math.max(1, Math.round(n * 0.56)));
        this.queue_allocate();
    }
});
