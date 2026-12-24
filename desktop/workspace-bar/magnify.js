// Dock magnification for the dock-like extensions (pinned-dock, taskbar): the
// icon under the pointer grows and its direct neighbours grow a little.
//
// Cost model. JS runs only when the pointer crosses into or out of an icon
// (EventControllerMotion enter/leave, never motion), and then only swaps CSS
// classes on the dock's own icons. GTK animates -gtk-icon-transform itself in
// C on the frame clock for the length of the transition, so a dock nobody
// points at does no work, and a hovered one does none per frame in JS. The
// transform is a render-time scale: it changes no allocation, so the bar
// surface never resizes or relayouts while icons grow.
//
// The grown icon must fit inside the bar surface (the surface clips its
// children), so an icon on a magnifying dock is drawn smaller than on a plain
// one, and a thin bar lifts it less or not at all. See magnifyFit.
//
// Shared source (imported cross-component like indicators.js), not a process.

export const MAGNIFY_SCALE = 1.35;
const NEIGHBOUR_SCALE = 1.15;
// The most a grown icon moves away from the bar's screen edge, in px.
export const MAX_LIFT = 4;
// The icon-theme floor.
const MIN_ICON = 16;

const EDGES = ['top', 'bottom', 'left', 'right'];

// Icon pixel size and lift for a magnifying dock whose buttons are `side` px
// square, or null when the bar is too thin for a 16 px icon to grow inside it.
// The hovered icon is centred in the square, so it fits while
// MAGNIFY_SCALE * size / 2 + lift <= side / 2. The neighbours grow and lift
// less, so they fit whenever the hovered icon does.
export function magnifyFit(side) {
    if (!(side > 0)) return null;
    const full = Math.floor((side - 2 * MAX_LIFT) / MAGNIFY_SCALE);
    if (full >= MIN_ICON) return { size: full, lift: MAX_LIFT };
    const lift = Math.floor((side - MAGNIFY_SCALE * MIN_ICON) / 2);
    return lift >= 0 ? { size: MIN_ICON, lift } : null;
}

// Icon pixel size on a dock: the magnified size when `magnify` fits `side`,
// otherwise the plain one.
export function dockIconSize(side, magnify) {
    const fit = magnify ? magnifyFit(side) : null;
    return fit ? fit.size : Math.max(MIN_ICON, side - 6);
}

// The translate that lifts an icon off the bar's edge (toward the screen).
function lift(edge, px) {
    if (edge === 'top') return `translateY(${px}px)`;
    if (edge === 'left') return `translateX(${px}px)`;
    if (edge === 'right') return `translateX(${-px}px)`;
    return `translateY(${-px}px)`;
}

export function magnifyCss() {
    let css = '.dock-magnify image { transition: -gtk-icon-transform 140ms ease-out; }';
    for (const edge of EDGES) {
        for (let n = 0; n <= MAX_LIFT; n++) {
            const row = `.dock-magnify-${edge}.dock-lift-${n}`;
            css += `${row} image.dock-mag-1 { -gtk-icon-transform: ${lift(edge, n)} scale(${MAGNIFY_SCALE}); }`;
            css += `${row} image.dock-mag-2 { -gtk-icon-transform: ${lift(edge, n / 2)} scale(${NEIGHBOUR_SCALE}); }`;
        }
    }
    return css;
}

// One provider per display, shared by every magnifying dock. Guarded on the
// display object: a hot reload imports a fresh module, and module state would
// add one provider per reload. The text loads again on every call, so a
// reloaded module's rules replace the old ones.
export function installMagnifyCss({ Gtk, Gdk }) {
    const display = Gdk.Display.get_default();
    if (!display) return;
    let css = display._workspaceMagnifyCss;
    if (!css) {
        css = new Gtk.CssProvider();
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        display._workspaceMagnifyCss = css;
    }
    css.load_from_string(magnifyCss());
}

// Which magnify class each icon of a row gets, given the hovered index (-1 for
// none). Pure, so it is testable without GTK.
export function magnifyPlan(count, hovered) {
    const out = [];
    for (let i = 0; i < count; i++) {
        const d = hovered < 0 ? Infinity : Math.abs(i - hovered);
        out.push(d === 0 ? 'dock-mag-1' : d === 1 ? 'dock-mag-2' : null);
    }
    return out;
}

// Mark `box` as a magnifying row for a bar on `edge` with buttons `side` px
// square. Call again when the edge or the side changes. Returns false, and
// leaves the row plain, when the side is too thin to magnify.
export function setMagnifyEdge(box, edge, side) {
    for (const e of EDGES) box.remove_css_class(`dock-magnify-${e}`);
    for (let n = 0; n <= MAX_LIFT; n++) box.remove_css_class(`dock-lift-${n}`);
    const fit = magnifyFit(side);
    if (!fit) {
        box.remove_css_class('dock-magnify');
        return false;
    }
    box.add_css_class('dock-magnify');
    box.add_css_class(`dock-magnify-${EDGES.includes(edge) ? edge : 'bottom'}`);
    box.add_css_class(`dock-lift-${fit.lift}`);
    return true;
}

function applyPlan(box) {
    const kids = [];
    let hovered = -1;
    for (let c = box.get_first_child(); c; c = c.get_next_sibling()) {
        if (c === box._magHover) hovered = kids.length;
        kids.push(c);
    }
    const plan = magnifyPlan(kids.length, hovered);
    for (let i = 0; i < kids.length; i++) {
        const img = kids[i]._magImage;
        if (!img) continue;
        for (const cls of ['dock-mag-1', 'dock-mag-2']) {
            if (cls === plan[i]) img.add_css_class(cls);
            else img.remove_css_class(cls);
        }
    }
}

// Re-apply the row after icons were added or removed without a full rebuild. A
// hovered icon that left the row takes its grow classes with it.
export function refreshMagnify(box) {
    if (box._magHover && box._magHover.get_parent() !== box) box._magHover = null;
    applyPlan(box);
}

// The motion handlers reach the button through their controller and the row
// through the button's parent. A closure over either would keep every removed
// dock button alive: the controller holds the closure and the button holds the
// controller, and GJS cannot collect through that loop.
function onMagnifyEnter(motion) {
    const btn = motion.get_widget();
    const box = btn?.get_parent();
    if (!box) return;
    box._magHover = btn;
    applyPlan(box);
}

// A button already out of the row has nothing to update: refreshMagnify, or the
// dock's rebuild, drops a hover that left the row.
function onMagnifyLeave(motion) {
    const btn = motion.get_widget();
    const box = btn?.get_parent();
    if (!box || box._magHover !== btn) return;
    box._magHover = null;
    applyPlan(box);
}

// Make `btn` (a direct child of `box`, appended before or after this call)
// magnify `img` on hover. The whole row is recomputed from one "hovered"
// pointer per box, so a leave that arrives after the next icon's enter cannot
// strip the new icon's classes. `box` is not kept: the handlers find it as the
// button's parent.
export function attachMagnify(Gtk, _box, btn, img) {
    btn._magImage = img;
    const motion = new Gtk.EventControllerMotion();
    motion.connect('enter', onMagnifyEnter);
    motion.connect('leave', onMagnifyLeave);
    btn.add_controller(motion);
}
