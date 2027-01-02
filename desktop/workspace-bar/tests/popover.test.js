import assert from 'node:assert/strict';
import { acrossBar, barPopover, dropOnClose, gapOffset, MENU_GAP } from '../popover.js';

const Gtk = { PositionType: { LEFT: 'left', RIGHT: 'right', TOP: 'top', BOTTOM: 'bottom' } };
class Widget {
    constructor(parent, bounds, css = []) { Object.assign(this, { parent, bounds, css }); }
    has_css_class(name) { return this.css.includes(name); }
    get_parent() { return this.parent; }
    get_first_child() { return this.child ?? null; }
    get_next_sibling() { return null; }
    get_width() { return this.bounds[2]; }
    get_height() { return this.bounds[3]; }
    // Every position in this test is relative to the bar.
    compute_bounds() {
        const [x, y, w, h] = this.bounds;
        return [true, { get_x: () => x, get_y: () => y, get_width: () => w, get_height: () => h }];
    }
}
Gtk.Popover = class extends Widget {
    constructor(options) {
        super(null, [0, 0, 300, 400]);
        this.options = options;
        this.offset = [0, 0];
        this.signals = {};
        this.calls = [];
        this.side = 'bottom';
        this.pointing = null;
    }
    connect(name, cb) {
        (this.signals[name] ??= []).push(cb);
    }
    emit(name) { for (const cb of this.signals[name] ?? []) cb(this); }
    get_position() { return this.side; }
    get_pointing_to() { return [!!this.pointing, this.pointing]; }
    get_offset() { return this.offset; }
    set_offset(x, y) { this.offset = [x, y]; this.moved = (this.moved ?? 0) + 1; }
    set_child(child) { this.child = child; this.calls.push(['set_child', child]); }
    unparent() { this.parent = null; this.calls.push(['unparent']); }
};

const open = (parent, side, pointing = null) => {
    const pop = barPopover(Gtk, { autohide: false, has_arrow: true });
    Object.assign(pop, { parent, side, pointing });
    pop.emit('realize');
    pop.emit('show');
    pop.emit('notify::position');
    pop.emit('notify::pointing-to');
    assert.equal(pop.moved ?? 0, pop.offset.some(Boolean) ? 1 : 0, 'it moves at most once per opening');
    return pop;
};

const overlay = new Widget(null, [0, 0, 800, 44]);
const top = new Widget(overlay, [0, 0, 800, 44], ['bar-surface']);
overlay.child = top;
// A 36 px button in a 44 px bar, with 4 px of bar on each side of it.
const button = new Widget(top, [600, 4, 100, 36]);
assert.deepEqual(open(button, 'bottom').offset, [0, 4 + MENU_GAP]);
assert.deepEqual(open(button, 'top').offset, [0, -4 - MENU_GAP]);
assert.equal(open(button, 'bottom').options.has_arrow, false);
assert.equal(open(button, 'bottom').options.autohide, false);

// A menu that sits on the bar.
{
    const pop = barPopover(Gtk, { gap: () => 0 });
    Object.assign(pop, { parent: button, side: 'top' });
    pop.emit('realize');
    assert.deepEqual(pop.offset, [0, -4]);
    assert.equal('gap' in pop.options, false, 'GTK does not know this option');
    assert.equal('closed' in pop.signals, false, 'barPopover does not schedule GC for every popover');
}

// One-shot popovers drop their child before unparenting on close.
{
    const pop = barPopover(Gtk);
    pop.parent = button;
    pop.child = new Widget(pop, [0, 0, 10, 10]);
    dropOnClose(pop);
    pop.emit('closed');
    assert.deepEqual(pop.calls, [['set_child', null], ['unparent']]);
    assert.equal(pop.child, null);
    assert.equal(pop.parent, null);
}

const side = new Widget(null, [0, 0, 60, 800], ['bar-surface']);
const icon = new Widget(side, [6, 300, 48, 48]);
assert.deepEqual(open(icon, 'right').offset, [6 + MENU_GAP, 0]);
assert.deepEqual(open(icon, 'left').offset, [-6 - MENU_GAP, 0]);

// A right-click in the middle of the bar also opens the menu past its edge.
assert.deepEqual(open(overlay, 'bottom', { x: 300, y: 20, width: 1, height: 1 }).offset, [0, 23 + MENU_GAP]);
// A menu inside a menu stays where it is, and so does one away from any bar.
const menu = open(button, 'bottom');
assert.deepEqual(open(new Widget(menu, [10, 10, 80, 30]), 'bottom').offset, [0, 0]);
assert.deepEqual(gapOffset(Gtk, Object.assign(new Gtk.Popover({}), { parent: new Widget(null, [0, 0, 9, 9]) })), [0, 0]);

// A menu that another window carries starts at the same place past the bar.
{
    const bar = { x: 100, y: 14, width: 800, height: 52 };
    const rect = acrossBar(bar, { x: 300.4, y: 30 }, true);
    assert.deepEqual(rect, { x: 300, y: 14 - MENU_GAP, width: 1, height: 52 + 2 * MENU_GAP });
    const side = acrossBar({ x: 6, y: 200, width: 44, height: 600 }, { x: 20, y: 333.6 }, false);
    assert.deepEqual(side, { x: 6 - MENU_GAP, y: 334, width: 44 + 2 * MENU_GAP, height: 1 });
}
