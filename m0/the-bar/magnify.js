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
// one: see magnifiedPixelSize.
//
// Shared source (imported cross-component like indicators.js), not a process.

export const MAGNIFY_SCALE = 1.35;
const NEIGHBOUR_SCALE = 1.15;
// How far a grown icon moves away from the bar's screen edge, in px.
const LIFT = 4;

const EDGES = ['top', 'bottom', 'left', 'right'];

// Icon pixel size on a magnifying dock: the plain size shrunk so the hovered
// icon at MAGNIFY_SCALE still fits the button square. 16 is the icon-theme floor.
export function magnifiedPixelSize(side) {
    return Math.max(16, Math.round((side - 6) / MAGNIFY_SCALE));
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
        css += `.dock-magnify-${edge} image.dock-mag-1 { -gtk-icon-transform: ${lift(edge, LIFT)} scale(${MAGNIFY_SCALE}); }`;
        css += `.dock-magnify-${edge} image.dock-mag-2 { -gtk-icon-transform: ${lift(edge, LIFT / 2)} scale(${NEIGHBOUR_SCALE}); }`;
    }
    return css;
}

// One provider per display, shared by every magnifying dock. Guarded on the
// display object: a hot reload imports a fresh module, and module state would
// add one provider per reload.
export function installMagnifyCss({ Gtk, Gdk }) {
    const display = Gdk.Display.get_default();
    if (!display || display._theshellMagnifyCss) return;
    const css = new Gtk.CssProvider();
    css.load_from_string(magnifyCss());
    Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    display._theshellMagnifyCss = css;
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

// Mark `box` as a magnifying row for a bar on `edge`. Call again when the edge
// changes.
export function setMagnifyEdge(box, edge) {
    box.add_css_class('dock-magnify');
    for (const e of EDGES) box.remove_css_class(`dock-magnify-${e}`);
    box.add_css_class(`dock-magnify-${EDGES.includes(edge) ? edge : 'bottom'}`);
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

// Make `btn` (a direct child of `box`) magnify `img` on hover. The whole row is
// recomputed from one "hovered" pointer per box, so a leave that arrives after
// the next icon's enter cannot strip the new icon's classes.
export function attachMagnify(Gtk, box, btn, img) {
    btn._magImage = img;
    const motion = new Gtk.EventControllerMotion();
    motion.connect('enter', () => {
        box._magHover = btn;
        applyPlan(box);
    });
    motion.connect('leave', () => {
        if (box._magHover !== btn) return;
        box._magHover = null;
        applyPlan(box);
    });
    btn.add_controller(motion);
}
