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

let _gcMod = null;
let _gcLoading = null;
let _gcIdle = 0;

function queuePopoverGc([GLib, System]) {
    if (!GLib || !System || _gcIdle) return;
    _gcIdle = GLib.idle_add(GLib.PRIORITY_LOW, () => {
        _gcIdle = 0;
        System.gc();
        return GLib.SOURCE_REMOVE;
    });
}

/**
 * Collect detached GTK widget wrappers on a low-priority idle after a popover
 * closes. SpiderMonkey sees only the small JS wrapper, not the C widget tree
 * behind it, so repeated menu opens otherwise grow glibc's main heap before GC
 * runs and leave freed holes pinned below the break.
 */
export function schedulePopoverGc() {
    if (_gcIdle) return;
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
 * A menu of the bar. It has no arrow, because it does not touch the bar.
 * `gap` returns the space to the bar, for the one menu that sits on it.
 */
export function barPopover(Gtk, { gap = () => MENU_GAP, ...options } = {}) {
    const pop = new Gtk.Popover({ ...options, has_arrow: false });
    const place = () => {
        const [x, y] = gapOffset(Gtk, pop, gap());
        const [oldX, oldY] = pop.get_offset();
        if (x !== oldX || y !== oldY) pop.set_offset(x, y);
    };
    // Before GTK places it for the first time, and again whenever the bar, the
    // button or the side changed since the last time. The bar's editor changes
    // the side while it is open.
    for (const signal of ['realize', 'show', 'notify::position', 'notify::pointing-to']) pop.connect(signal, place);
    pop.connect('closed', schedulePopoverGc);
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
