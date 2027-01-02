/** Space between the edge of the bar and a menu that opens from it. */
export const MENU_GAP = 8;

/**
 * How far a menu moves away from what it points at, so that it starts
 * `gap` past the edge of the bar. A button can be smaller than the bar it
 * sits in, so the gap counts from the bar and not from the button. A menu that
 * opens from another menu keeps the place GTK gives it.
 */
export function gapOffset(Gtk, pop, gap = MENU_GAP) {
    const parent = pop.get_parent();
    let bar = parent;
    while (bar && !bar.has_css_class('bar-surface')) {
        if (bar instanceof Gtk.Popover) return [0, 0];
        bar = bar.get_parent();
    }
    // The right-click menus belong to the overlay around the bar.
    if (!bar) {
        bar = parent?.get_first_child();
        while (bar && !bar.has_css_class('bar-surface')) bar = bar.get_next_sibling();
    }
    if (!bar) return [0, 0];
    const [ok, bounds] = parent.compute_bounds(bar);
    if (!ok) return [0, 0];
    const [pointing, rect] = pop.get_pointing_to();
    const x = bounds.get_x() + (pointing ? rect.x : 0);
    const y = bounds.get_y() + (pointing ? rect.y : 0);
    const width = pointing ? rect.width : bounds.get_width();
    const height = pointing ? rect.height : bounds.get_height();
    const past = room => Math.round(Math.max(0, room)) + gap;
    const { TOP, LEFT, RIGHT } = Gtk.PositionType;
    switch (pop.get_position()) {
    case TOP: return [0, -past(y)];
    case LEFT: return [-past(x), 0];
    case RIGHT: return [past(bar.get_width() - x - width), 0];
    default: return [0, past(bar.get_height() - y - height)];
    }
}

const GC_DELAY_MS = 500;
let _gcMod = null;
let _gcLoading = null;
let _gcTimer = 0;

function queuePopoverGc([GLib, System]) {
    if (!GLib || !System) return;
    if (_gcTimer) GLib.source_remove(_gcTimer);
    _gcTimer = GLib.timeout_add(GLib.PRIORITY_LOW, GC_DELAY_MS, () => {
        _gcTimer = 0;
        System.gc();
        return GLib.SOURCE_REMOVE;
    });
}

/**
 * Collect detached GTK widget wrappers after a menu that drops its content
 * closes. Waits 500 ms so close animations finish first, and restarts the wait
 * on each new close.
 */
export function schedulePopoverGc() {
    if (_gcMod) {
        queuePopoverGc(_gcMod);
        return;
    }
    _gcLoading ??= Promise.all([
        import('gi://GLib').then((m) => m.default, () => null),
        import('system').then((m) => m.default, () => null),
    ]).then((pair) => {
        _gcMod = pair;
        return pair;
    });
    _gcLoading.then(queuePopoverGc);
}

/**
 * Detach a popover's child tree using official container APIs so nested boxes
 * captured in button click handlers cannot keep buttons rooted as GObjects
 * after the popover closes. It is for boxes, buttons, labels, images and lists
 * without headers. A list with headers, an action bar or a menu attached to a
 * button inside would log warnings.
 */
export function clearPopoverChild(pop) {
    const clearSubtree = (w) => {
        if (!w) return;
        if (typeof w.remove === 'function') {
            for (let c = w.get_first_child(); c;) {
                const next = c.get_next_sibling();
                clearSubtree(c);
                w.remove(c);
                c = next;
            }
        } else if (typeof w.set_child === 'function') {
            const c = w.get_child?.();
            if (c) {
                w.set_child(null);
                clearSubtree(c);
            }
        }
    };
    const child = pop.get_child?.();
    pop.set_child(null);
    clearSubtree(child);
}

/**
 * Clear a one-shot popover's child tree before unparenting it on close.
 * Menu entries refer back to the popover (and their enclosing box) so they
 * can close it; detaching the tree breaks those cycles.
 */
export function dropOnClose(pop) {
    pop.connect('closed', (p) => {
        // The window would keep its focus on a button of the closed menu. GTK 4.18
        // then keeps the whole menu.
        const root = p.get_root?.();
        if (root?.get_focus?.()?.is_ancestor(p)) root.set_focus(null);
        clearPopoverChild(p);
        p.unparent();
    });
}

/**
 * A menu of the bar. It has no arrow, because it does not touch the bar.
 * `gap` returns the space to the bar, for the one menu that sits on it.
 */
export function barPopover(Gtk, { gap = () => MENU_GAP, ...options } = {}) {
    const pop = new Gtk.Popover({ ...options, has_arrow: false });
    // Take the popover from the signal argument instead of closing over `pop`:
    // a signal closure that captures its own widget forms a GObject/JS cycle
    // that keeps one-shot popovers alive after unparent().
    const place = (p) => {
        const [x, y] = gapOffset(Gtk, p, gap());
        const [oldX, oldY] = p.get_offset();
        if (x !== oldX || y !== oldY) p.set_offset(x, y);
    };
    // Before GTK places it for the first time, and again whenever the bar, the
    // button or the side changed since the last time. The bar's editor changes
    // the side while it is open.
    for (const signal of ['realize', 'show', 'notify::position', 'notify::pointing-to']) pop.connect(signal, place);
    return pop;
}

/**
 * What a menu for the point `at` of the bar points at when it belongs to another
 * window: the whole bar at that point and the gap on both sides of it.
 */
export function acrossBar(bar, at, horizontal) {
    const [x, y, width, height] = [horizontal ? at.x : bar.x - MENU_GAP, horizontal ? bar.y - MENU_GAP : at.y,
        horizontal ? 1 : bar.width + 2 * MENU_GAP, horizontal ? bar.height + 2 * MENU_GAP : 1].map(Math.round);
    return { x, y, width, height };
}

/** Popover side facing away from `edge` (top -> bottom, left -> right, ...). */
export function positionAway(Gtk, edge) {
    return ({
        top: Gtk.PositionType.BOTTOM,
        bottom: Gtk.PositionType.TOP,
        left: Gtk.PositionType.RIGHT,
        right: Gtk.PositionType.LEFT,
    })[edge] ?? Gtk.PositionType.BOTTOM;
}
