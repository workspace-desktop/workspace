// Draws the tour's pictures. A picture is a list of shapes with SVG path data;
// colours are palette keys ('f1') or '#rrggbb'.

import Gdk from 'gi://Gdk?version=4.0';
import Graphene from 'gi://Graphene';
import Gsk from 'gi://Gsk?version=4.0';
import Pango from 'gi://Pango';

const paths = new Map();
const colours = new Map();
// The small films draw new shapes on every frame, and those are not worth keeping.
const KEEP = 4000;
const keep = (map, key, value) => {
    if (map.size >= KEEP) map.clear();
    map.set(key, value);
    return value;
};

/** Path data parsed once. */
export function path(d) {
    return paths.get(d) ?? keep(paths, d, Gsk.Path.parse(d));
}

export function rgba(hex, alpha = 1) {
    const id = `${hex}${alpha}`;
    let c = colours.get(id);
    if (!c) {
        c = new Gdk.RGBA();
        c.parse(hex);
        c.alpha = alpha;
        keep(colours, id, c);
    }
    return c;
}

export const rect = (x, y, w, h) => new Graphene.Rect().init(x, y, w, h);
export const point = (x, y) => new Graphene.Point().init(x, y);

// --- shapes ----------------------------------------------------------------------

export const P = (d, f = null, o = {}) => ({ d, f, ...o });
export const R = (x, y, w, h, r = 0, f = null, o = {}) => {
    const q = Math.min(r, w / 2, h / 2);
    const d = q <= 0 ? `M${x} ${y}h${w}v${h}h${-w}z`
        : `M${x + q} ${y}h${w - 2 * q}a${q} ${q} 0 0 1 ${q} ${q}v${h - 2 * q}a${q} ${q} 0 0 1 ${-q} ${q}`
            + `h${-(w - 2 * q)}a${q} ${q} 0 0 1 ${-q} ${-q}v${-(h - 2 * q)}a${q} ${q} 0 0 1 ${q} ${-q}z`;
    return { d, f, ...o };
};
export const C = (x, y, r, f = null, o = {}) =>
    ({ d: `M${x - r} ${y}a${r} ${r} 0 1 0 ${2 * r} 0a${r} ${r} 0 1 0 ${-2 * r} 0z`, f, ...o });
export const T = (x, y, text, o = {}) => ({ x, y, text, ...o });
/** A group: `at` moves it, `k` scales it, `move` is [x, y, degrees, aroundX, aroundY] at full hover. */
export const G = (g, o = {}) => ({ g, ...o });

/**
 * Draw `shapes`. `pal` gives the colours, `line` the stroke for shapes without
 * their own (null for none), `hover` 0 to 1 moves the groups with `move`.
 */
export function draw(snapshot, shapes, pal, { line = null, width = 2.6, hover = 0, widget = null } = {}) {
    const col = (c, a = 1) => rgba(pal[c] ?? c, a);
    for (const s of shapes) {
        if (s.g) {
            snapshot.save();
            if (s.at) snapshot.translate(point(...s.at));
            if (s.k) snapshot.scale(s.k, s.k);
            if (s.move && hover > 0) {
                const [x, y, deg = 0, ax = 0, ay = 0] = s.move;
                snapshot.translate(point(x * hover + ax, y * hover + ay));
                if (deg) snapshot.rotate(deg * hover);
                snapshot.translate(point(-ax, -ay));
            }
            if (s.op !== undefined) snapshot.push_opacity(s.op);
            draw(snapshot, s.g, pal, { line: s.line === undefined ? line : s.line, width, hover, widget });
            if (s.op !== undefined) snapshot.pop();
            snapshot.restore();
            continue;
        }
        if (s.text !== undefined) {
            text(snapshot, widget, s.text, {
                x: s.x, y: s.y, size: s.size ?? 13, align: s.align ?? 0.5, weight: s.weight ?? 600,
                serif: s.serif, italic: s.italic, colour: col(s.f ?? line ?? 'ink'),
            });
            continue;
        }
        const p = path(s.d);
        if (s.f) snapshot.append_fill(p, Gsk.FillRule.WINDING, col(s.f, s.a ?? 1));
        const stroke = s.s === undefined ? line : s.s;
        if (stroke) {
            const st = new Gsk.Stroke(s.w ?? width);
            st.set_line_cap(s.butt ? Gsk.LineCap.BUTT : Gsk.LineCap.ROUND);
            st.set_line_join(Gsk.LineJoin.ROUND);
            if (s.dash) st.set_dash(s.dash);
            snapshot.append_stroke(p, st, col(stroke, s.sa ?? 1));
        }
    }
}

export const SERIF = 'Libre Caslon Condensed, Libre Caslon Text, serif';
const sans = { family: null };

/** The person's interface font, used for everything that is not a headline. */
export const setSans = (family) => { sans.family = family; };

export function font(size, { serif = false, italic = false, weight = 500 } = {}) {
    const d = new Pango.FontDescription();
    d.set_family(serif ? SERIF : (sans.family ?? 'sans-serif'));
    d.set_absolute_size(size * Pango.SCALE);
    d.set_weight(weight);
    if (italic) d.set_style(Pango.Style.ITALIC);
    return d;
}

export function layout(widget, string, size, o = {}) {
    const l = widget.create_pango_layout(string);
    l.set_font_description(font(size, o));
    if (o.width) l.set_width(o.width * Pango.SCALE);
    if (o.centre) l.set_alignment(Pango.Alignment.CENTER);
    if (o.lines) {
        l.set_height(-o.lines);
        l.set_ellipsize(Pango.EllipsizeMode.END);
    }
    if (o.leading) l.set_line_spacing(o.leading);
    return l;
}

function text(snapshot, widget, string, { x, y, size, align, colour, ...o }) {
    if (!widget) return;
    const l = layout(widget, string, size, o);
    const [w, h] = l.get_pixel_size();
    snapshot.save();
    snapshot.translate(point(x - w * align, y - h / 2));
    snapshot.append_layout(l, colour);
    snapshot.restore();
}
