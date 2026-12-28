// Turns a checked tree into GTK widgets. Everything here belongs to the host. The
// widget's code never gets near it, and every text is plain text, never markup.
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import PangoCairo from 'gi://PangoCairo';
import { desktopAppIcon } from '../../workspace-theme/accent-icons.js';

const GAP = { none: 0, small: 4, normal: 9, large: 18 };
const ICON = { small: 16, normal: 24, large: 40, huge: 64 };
const RING = { small: 44, normal: 68, large: 104 };
const { VERTICAL, HORIZONTAL } = Gtk.Orientation;
const ALIGN = { start: Gtk.Align.START, center: Gtk.Align.CENTER, end: Gtk.Align.END };

const name = (w, text) => { if (text) w.update_property([Gtk.AccessibleProperty.LABEL], [text]); return w; };

function label(text, classes = [], { lines = 0, wrap = true } = {}) {
    const l = new Gtk.Label({ label: text, xalign: 0, yalign: 0, use_markup: false, css_classes: classes });
    if (wrap && lines !== 1) {
        l.wrap = true;
        l.wrap_mode = Pango.WrapMode.WORD_CHAR;
        l.natural_wrap_mode = Gtk.NaturalWrapMode.WORD;
    }
    if (lines > 0) {
        l.ellipsize = Pango.EllipsizeMode.END;
        if (lines > 1) l.lines = lines;
    }
    return l;
}

// --- time ----------------------------------------------------------------------

const clockText = (node) => {
    const zone = node.zone ? GLib.TimeZone.new_identifier(node.zone) : null;
    const now = zone ? GLib.DateTime.new_now(zone) : GLib.DateTime.new_now_local();
    // "%-d" and "%A" follow the language of the session.
    const form = { time: node.seconds ? '%H:%M:%S' : '%H:%M', date: '%-d %B', weekday: '%A', day: '%-d' }[node.show ?? 'time'];
    return now.format(form) ?? '';
};

/** "3 days 4 h", "2 h 5 min", "12 min" or "40 s" until `to`. With `seconds`, "24:59" or "1:04:59". */
export function countdownText(to, now, done, seconds = false) {
    const s = Math.ceil((to - now) / 1000);
    if (s <= 0) return done ?? 'Now';
    const two = (n) => String(n).padStart(2, '0');
    if (seconds && s < 3600) return `${Math.floor(s / 60)}:${two(s % 60)}`;
    if (seconds && s < 48 * 3600) return `${Math.floor(s / 3600)}:${two(Math.floor(s / 60) % 60)}:${two(s % 60)}`;
    if (s < 60) return `${s} s`;
    const m = Math.ceil(s / 60);
    if (m < 60) return `${m} min`;
    const h = Math.floor(m / 60);
    if (h < 48) return m % 60 ? `${h} h ${m % 60} min` : `${h} h`;
    const d = Math.floor(h / 24);
    return h % 24 && d < 10 ? `${d} days ${h % 24} h` : `${d} days`;
}

/** How far a ring or bar is, from 0 to 1. One with "from" and "to" moves with the time. */
export const share = (node, now = Date.now()) => Math.min(1, Math.max(0, node.from !== undefined
    ? (now - node.from) / (node.to - node.from)
    : node.value / (node.max || (node.max === 0 ? Infinity : 100))));

// Milliseconds until this node looks different, or null when it no longer changes.
export const nextTick = (node, now) => {
    if (node.type === 'clock') return node.seconds ? 1000 - (now % 1000) : 60000 - (now % 60000);
    const left = node.to - now;
    if (left <= 0) return null;
    if (node.type === 'countdown') return left <= 60000 || node.seconds ? (left % 1000) || 1000 : (left % 60000) || 60000;
    // A ring without a text of its own shows the time left.
    const says = node.type === 'ring' && !node.text;
    if (says && (node.seconds || left <= 60000)) return (left % 1000) || 1000;
    // A ring or a bar moves in about 300 steps, at most one a second.
    const step = Math.min(60000, Math.max(1000, (node.to - node.from) / 300));
    return Math.min(left, step - ((now - node.from) % step), says ? (left % 60000) || 60000 : Infinity);
};

// --- painted nodes ---------------------------------------------------------------

function paint(width, height, classes, describe, draw) {
    const area = new Gtk.DrawingArea({
        content_width: width, content_height: height, css_classes: classes, accessible_role: Gtk.AccessibleRole.IMG,
    });
    name(area, describe);
    area.set_draw_func((a, cr, w, h) => {
        const c = a.get_color();
        try {
            draw(cr, w, h, (alpha) => cr.setSourceRGBA(c.red, c.green, c.blue, c.alpha * alpha), a);
        } catch (e) {
            logError(e, '[widgets] drawing failed');
        }
        cr.$dispose();
    });
    return area;
}

const toneClass = (node) => (node.tone === 'normal' ? [] : [node.tone && node.tone !== 'accent' ? `tone-${node.tone}` : 'paint-accent']);

function roundTop(cr, x, y, w, h, r) {
    r = Math.min(r, w / 2, h);
    cr.newPath();
    cr.moveTo(x, y + h);
    cr.lineTo(x, y + r);
    cr.arc(x + r, y + r, r, Math.PI, 1.5 * Math.PI);
    cr.arc(x + w - r, y + r, r, 1.5 * Math.PI, 2 * Math.PI);
    cr.lineTo(x + w, y + h);
    cr.closePath();
}

function chart(node) {
    const { values, kind } = node;
    const labels = node.labels ?? [];
    const area = paint(60, labels.length ? 56 : 40, toneClass(node), node.describe, (cr, w, h, color, a) => {
        if (values.length === 0) return;
        const font = a.get_pango_context().get_font_description().copy();
        const points = font.get_size() * 0.82;
        if (font.get_size_is_absolute()) font.set_absolute_size(points);
        else font.set_size(points);
        const layouts = labels.map((t) => { const l = a.create_pango_layout(t); l.set_font_description(font); return l; });
        const textHeight = layouts.length ? Math.max(...layouts.map((l) => l.get_pixel_size()[1])) + 4 : 0;
        const bar = kind === 'bar';
        const pad = bar ? 0 : 4;
        const top = pad;
        const bottom = h - textHeight - pad;
        const low = node.min ?? (bar ? Math.min(0, ...values) : Math.min(...values));
        const high = node.max ?? Math.max(...values, bar ? 0 : -Infinity);
        const y = (v) => (high === low ? (bar ? bottom : (top + bottom) / 2) : bottom - ((Math.min(high, Math.max(low, v)) - low) / (high - low)) * (bottom - top));
        const n = values.length;
        const gap = bar ? Math.min(6, (w / n) * 0.25) : 0;
        const x = (i) => (bar ? (i + 0.5) * (w / n) : n === 1 ? w / 2 : pad + (i * (w - 2 * pad)) / (n - 1));
        if (bar) {
            const marked = node.highlight ?? n - 1;
            const zero = y(Math.max(low, 0));
            values.forEach((v, i) => {
                color(i === marked || marked < 0 ? 1 : 0.42);
                const at = y(v);
                const tall = Math.max(v === 0 ? 1 : 2, Math.abs(zero - at));
                roundTop(cr, i * (w / n) + gap / 2, v < 0 ? zero : zero - tall, w / n - gap, tall, 3);
                cr.fill();
            });
        } else {
            const line = () => { cr.newPath(); values.forEach((v, i) => (i ? cr.lineTo(x(i), y(v)) : cr.moveTo(x(0), y(v)))); };
            if (kind === 'area') {
                line();
                cr.lineTo(x(n - 1), bottom + pad);
                cr.lineTo(x(0), bottom + pad);
                cr.closePath();
                color(0.2);
                cr.fill();
            }
            line();
            cr.setLineWidth(2.2);
            cr.setLineJoin(1);
            cr.setLineCap(1);
            color(1);
            cr.stroke();
            const marked = node.highlight ?? n - 1;
            if (marked >= 0 && marked < n) {
                cr.arc(x(marked), y(values[marked]), 3.6, 0, 2 * Math.PI);
                cr.fill();
            }
        }
        if (layouts.length) {
            // The text takes the color of the card, not of the chart.
            const c = a.get_parent().get_color();
            cr.setSourceRGBA(c.red, c.green, c.blue, c.alpha * 0.75);
            const at = (i) => x(layouts.length === n ? i : (i * (n - 1)) / Math.max(1, layouts.length - 1));
            const widest = Math.max(...layouts.map((l) => l.get_pixel_size()[0])) + 8;
            const every = Math.max(1, Math.ceil((widest * layouts.length) / w));
            layouts.forEach((l, i) => {
                if (i % every) return;
                const [tw] = l.get_pixel_size();
                cr.moveTo(Math.min(w - tw, Math.max(0, at(i) - tw / 2)), h - textHeight + 4);
                PangoCairo.show_layout(cr, l);
            });
        }
    });
    area.hexpand = true;
    area.vexpand = true;
    return area;
}

const part = (node) => share(node);

function ring(node, env) {
    const size = Math.round(RING[node.size ?? 'normal'] * env.scale);
    const area = paint(size, size, toneClass(node), node.describe, (cr, w, h, color, a) => {
        const r = Math.min(w, h) / 2;
        const thick = Math.max(5, r * 0.2);
        cr.setLineWidth(thick);
        cr.setLineCap(1);
        color(0.2);
        cr.arc(w / 2, h / 2, r - thick / 2, 0, 2 * Math.PI);
        cr.stroke();
        if (part(node) > 0) {
            color(1);
            cr.arc(w / 2, h / 2, r - thick / 2, -Math.PI / 2, -Math.PI / 2 + 2 * Math.PI * part(node));
            cr.stroke();
        }
        // A ring that moves by itself shows the time left when it has no text.
        const say = node.text ?? (node.from !== undefined ? countdownText(node.to, Date.now(), '', node.seconds) : '');
        if (!say) return;
        const c = a.get_parent().get_color();
        cr.setSourceRGBA(c.red, c.green, c.blue, c.alpha);
        const l = a.create_pango_layout(say);
        const f = a.get_pango_context().get_font_description().copy();
        f.set_weight(Pango.Weight.BOLD);
        f.set_absolute_size(r * 0.52 * Pango.SCALE);
        l.set_font_description(f);
        const room = (r - thick) * 1.7;
        const [tw] = l.get_pixel_size();
        if (tw > room) { f.set_absolute_size(r * 0.52 * Pango.SCALE * (room / tw)); l.set_font_description(f); }
        const [tw2, th] = l.get_pixel_size();
        cr.moveTo((w - tw2) / 2, (h - th) / 2);
        PangoCairo.show_layout(cr, l);
    });
    area.halign = Gtk.Align.START;
    area.valign = Gtk.Align.CENTER;
    return area;
}

function progress(node) {
    const area = paint(40, 8, toneClass(node), node.describe, (cr, w, h, color) => {
        const pill = (width) => {
            cr.newPath();
            cr.arc(h / 2, h / 2, h / 2, Math.PI / 2, 1.5 * Math.PI);
            cr.arc(Math.max(h / 2, width - h / 2), h / 2, h / 2, 1.5 * Math.PI, Math.PI / 2);
            cr.closePath();
            cr.fill();
        };
        color(0.2);
        pill(w);
        color(1);
        if (part(node) > 0) pill(Math.max(h, w * part(node)));
    });
    area.hexpand = true;
    area.valign = Gtk.Align.CENTER;
    return area;
}

// --- everything else ----------------------------------------------------------------

function letterTile(text, size) {
    const l = new Gtk.Label({ label: [...text.trim()].slice(0, 2).join('') || '?', css_classes: ['letter'], width_request: size, height_request: size, xalign: 0.5 });
    const attrs = new Pango.AttrList();
    attrs.insert(Pango.attr_size_new_absolute(Math.round(size * ([...text].length > 1 ? 0.4 : 0.5)) * Pango.SCALE));
    l.attributes = attrs;
    return l;
}

function icon(node, env) {
    const px = Math.round(ICON[node.size ?? 'normal'] * env.scale);
    let w;
    if (node.letter !== undefined) w = letterTile(node.letter, px);
    else if (node.app !== undefined) {
        const gicon = env.appIcon(node.app);
        w = gicon ? Gtk.Image.new_from_gicon(gicon) : letterTile(node.app.split('.').pop().slice(0, 1).toUpperCase(), px);
    } else {
        const known = Gtk.IconTheme.get_for_display(Gdk.Display.get_default()).has_icon(node.name);
        if (!known) env.note(`There is no icon "${node.name}"`);
        w = Gtk.Image.new_from_icon_name(known ? node.name : 'application-x-addon-symbolic');
    }
    if (w instanceof Gtk.Image) w.pixel_size = px;
    w.halign = Gtk.Align.START;
    w.valign = Gtk.Align.CENTER;
    return w;
}

function image(node, env) {
    const height = Math.round((node.height ?? 64) * env.scale);
    const width = node.width ? Math.round(node.width * env.scale) : height;
    const cover = node.fit === 'cover' || node.round === true;
    // A Picture asks for the size of its image, so it lies over an empty box of the right size.
    const picture = new Gtk.Picture({ content_fit: cover ? Gtk.ContentFit.COVER : Gtk.ContentFit.CONTAIN, can_shrink: true, hexpand: true, vexpand: true, alternative_text: node.describe });
    const frame = new Gtk.Overlay({ child: new Gtk.Box({ width_request: width, height_request: height }), overflow: Gtk.Overflow.HIDDEN, halign: Gtk.Align.START, valign: Gtk.Align.CENTER });
    if (node.round) frame.add_css_class('round');
    frame.add_overlay(picture);
    env.picture(node.src, width, height, cover).then((texture) => { picture.paintable = texture; }, (e) => {
        picture.tooltip_text = e.message;
        env.note(`${node.src}: ${e.message}`);
    });
    return frame;
}

function dots(node) {
    const many = node.items.length > 14;
    const box = new Gtk.Box({ spacing: many ? 4 : 7, accessible_role: Gtk.AccessibleRole.IMG, halign: Gtk.Align.START });
    name(box, node.describe);
    for (const d of node.items) {
        const column = new Gtk.Box({ orientation: VERTICAL, spacing: 4 });
        const dot = new Gtk.Label({ label: many ? '' : d.text, css_classes: ['dot', `dot-${d.state}`, ...(many ? ['dot-small'] : [])], halign: Gtk.Align.CENTER });
        column.append(dot);
        if (d.label && !many) column.append(new Gtk.Label({ label: d.label, css_classes: ['text-small', 'tone-dim'] }));
        box.append(column);
    }
    return box;
}

// A box that does something when clicked. A button around it would swallow the
// buttons inside, so it listens itself and tells screen readers that it is a button.
function tappable(box, act) {
    box.add_css_class('tap');
    box.focusable = true;
    box.cursor = Gdk.Cursor.new_from_name('pointer', null);
    const click = new Gtk.GestureClick({ button: 1 });
    click.connect('released', (g, _n, x, y) => {
        if (x < 0 || y < 0 || x > box.get_width() || y > box.get_height()) return;
        g.set_state(Gtk.EventSequenceState.CLAIMED);
        act();
    });
    box.add_controller(click);
    const keys = new Gtk.EventControllerKey();
    keys.connect('key-pressed', (_c, key) => {
        if (!box.is_focus() || ![Gdk.KEY_Return, Gdk.KEY_KP_Enter, Gdk.KEY_space].includes(key)) return false;
        act();
        return true;
    });
    box.add_controller(keys);
}

function box(node, env, vertical) {
    const out = new Gtk.Box({
        orientation: vertical ? VERTICAL : HORIZONTAL, spacing: GAP[node.gap ?? 'normal'],
        ...(node.action ? { accessible_role: Gtk.AccessibleRole.BUTTON } : {}),
    });
    node.children.forEach((c, i) => {
        if (node.spread && i > 0) out.append(new Gtk.Box({ hexpand: !vertical, vexpand: vertical }));
        const w = build(c, env, vertical);
        out.append(w);
    });
    if (node.action) tappable(out, () => env.act(node.action));
    return out;
}

function list(node, env) {
    if (node.children.length === 0) return label(node.empty ?? 'Nothing here', ['tone-dim']);
    const inner = new Gtk.Box({ orientation: VERTICAL, spacing: GAP[node.gap ?? 'normal'], accessible_role: Gtk.AccessibleRole.LIST });
    for (const c of node.children) {
        const item = new Gtk.Box({ accessible_role: Gtk.AccessibleRole.LIST_ITEM });
        const w = build(c, env, true);
        w.hexpand = true;
        item.append(w);
        inner.append(item);
    }
    const scroller = new Gtk.ScrolledWindow({ child: inner, hscrollbar_policy: Gtk.PolicyType.NEVER, vexpand: true, propagate_natural_height: true });
    env.scrollers.push(scroller);
    return scroller;
}

function grid(node, env) {
    const gap = GAP[node.gap ?? 'normal'];
    const out = new Gtk.Grid({ column_spacing: gap, row_spacing: gap, column_homogeneous: true });
    node.children.forEach((c, i) => {
        const w = build(c, env, true);
        w.hexpand = true;
        out.attach(w, i % node.columns, Math.floor(i / node.columns), 1, 1);
    });
    return out;
}

function button(node, env) {
    const content = new Gtk.Box({ spacing: 7, halign: Gtk.Align.CENTER });
    if (node.icon) content.append(new Gtk.Image({ icon_name: node.icon, pixel_size: 16 }));
    if (node.label) content.append(new Gtk.Label({ label: node.label, ellipsize: Pango.EllipsizeMode.END }));
    const b = new Gtk.Button({ child: content, css_classes: ['act', ...({ accent: ['accent'], flat: ['plain'] }[node.style] ?? [])], halign: Gtk.Align.START, valign: Gtk.Align.CENTER });
    name(b, node.describe ?? node.label);
    if (node.disabled) {
        b.sensitive = false;
        b.tooltip_text = node.disabled;
    }
    b.connect('clicked', () => env.act(node.action));
    return b;
}

function link(node, env) {
    const b = new Gtk.Button({ child: label(node.text, [], { lines: 2 }), css_classes: ['link'], halign: Gtk.Align.START, cursor: Gdk.Cursor.new_from_name('pointer', null), accessible_role: Gtk.AccessibleRole.LINK });
    name(b, node.text);
    b.tooltip_text = node.url;
    b.connect('clicked', () => env.act({ open: node.url }));
    return b;
}

function toggle(node, env) {
    const send = (on) => env.act({ event: node.id, value: on });
    if (node.look === 'tick' || node.look === 'task') {
        const marks = (on) => (on && node.look === 'task' ? ['crossed'] : []);
        const text = label(node.label, marks(node.on), { lines: 2 });
        const c = new Gtk.CheckButton({ child: text, active: node.on });
        name(c, node.label);
        c.connect('toggled', () => { text.css_classes = marks(c.active); send(c.active); });
        return c;
    }
    const row = new Gtk.Box({ spacing: 10 });
    const text = label(node.label, [], { lines: 2 });
    text.hexpand = true;
    const s = new Gtk.Switch({ active: node.on, valign: Gtk.Align.CENTER });
    name(s, node.label);
    s.connect('notify::active', () => send(s.active));
    row.append(text);
    row.append(s);
    return row;
}

function input(node, env) {
    const row = new Gtk.Box({ spacing: 7 });
    // The label is what to type, so it shows in the empty field and nowhere else.
    const entry = new Gtk.Entry({ text: node.value ?? env.typed.get(node.id) ?? '', placeholder_text: node.label, hexpand: true, width_chars: 6, max_length: 2000 });
    name(entry, node.label);
    entry._id = node.id;
    env.inputs.push(entry);
    const send = () => {
        const value = entry.text.trim();
        if (value === '') return;
        entry.text = '';
        env.act({ event: node.id, value });
    };
    entry.connect('activate', send);
    row.append(entry);
    if (node.button) {
        const b = new Gtk.Button({ label: node.button, css_classes: ['act', 'accent'], valign: Gtk.Align.CENTER });
        b.connect('clicked', send);
        row.append(b);
    }
    return row;
}

const SIMPLE = {
    text: (n) => label(n.text, [...(n.size && n.size !== 'normal' ? [`text-${n.size}`] : []), ...(n.bold ? ['bold'] : [])], { lines: n.lines ?? 0 }),
    number: (n) => {
        const row = new Gtk.Box({ spacing: 5, halign: Gtk.Align.START });
        const value = label(n.value, ['number', ...(n.size === 'large' ? ['number-large'] : [])], { lines: 1 });
        value.valign = Gtk.Align.BASELINE_FILL;
        row.append(value);
        if (n.unit) {
            const unit = label(n.unit, ['unit'], { wrap: false });
            unit.valign = Gtk.Align.BASELINE_FILL;
            row.append(unit);
        }
        return row;
    },
    divider: () => new Gtk.Separator({ orientation: HORIZONTAL, valign: Gtk.Align.CENTER, hexpand: true }),
    clock: (n) => label('', ['time', `time-${n.size ?? 'normal'}`, ...(n.bold ? ['bold'] : [])], { wrap: false }),
    countdown: (n) => label('', ['time', `time-${n.size ?? 'normal'}`], { lines: 1 }),
    icon, image, dots, ring, progress, list, grid, button, link, input, chart, switch: toggle,
    column: (n, env) => box(n, env, true),
    row: (n, env) => box(n, env, false),
};

function build(node, env, inColumn) {
    const w = SIMPLE[node.type](node, env);
    if (node.tone && node.tone !== 'normal' && !['chart', 'ring', 'progress'].includes(node.type)) w.add_css_class(`tone-${node.tone}`);
    if (node.align) {
        w.halign = ALIGN[node.align];
        if (w instanceof Gtk.Label) { w.xalign = { start: 0, center: 0.5, end: 1 }[node.align]; w.justify = { start: 0, center: 2, end: 1 }[node.align]; }
    }
    if (node.grow) {
        if (inColumn) w.vexpand = true;
        else w.hexpand = true;
    } else if (!inColumn && !['chart', 'progress', 'switch', 'input', 'column', 'list', 'divider'].includes(node.type)) w.hexpand = false;
    if (!inColumn && node.type !== 'chart' && node.type !== 'list' && !node.grow) w.valign = Gtk.Align.CENTER;
    if (node.describe && ['text', 'number', 'icon', 'column', 'row', 'grid', 'list'].includes(node.type)) name(w, node.describe);
    if (node.tooltip) w.tooltip_text = node.tooltip;
    if (node.type === 'clock' || node.type === 'countdown' || ((node.type === 'ring' || node.type === 'progress') && node.from !== undefined)) env.times.push([node, w]);
    if (node.type === 'countdown' && node.event) env.ends.push({ to: node.to, name: node.event });
    return w;
}

/**
 * Draw `tree`. `on` gives what a node may need:
 *   act(action)                       a real click or key press on a node
 *   picture(src, w, h, cover)         a promise of a Gdk.Texture
 *   appIcon(id)                       a Gio.Icon or null
 *   note(text)                        a line for the log
 *   scale                             the user's text size, 1 for the usual one
 * `before` is the result of the last drawing. Text in a field, the focus and the
 * place in a list carry over from it.
 */
export function draw(tree, on, before = null) {
    const env = { scale: 1, ...on, times: [], ends: [], scrollers: [], inputs: [], typed: new Map((before?.inputs ?? []).map((e) => [e._id, e.text])) };
    const root = build(tree, env, true);
    root.vexpand = true;
    const focus = before?.inputs.find((e) => e.has_focus || e.get_delegate()?.has_focus)?._id;
    const places = (before?.scrollers ?? []).map((s) => s.vadjustment.value);
    env.scrollers.forEach((s, i) => {
        if (!places[i]) return;
        const id = s.vadjustment.connect('changed', (a) => {
            if (a.upper <= a.page_size) return;
            a.disconnect(id);
            a.value = places[i];
        });
    });
    const tick = (now = Date.now()) => {
        let next = Infinity;
        for (const [node, w] of env.times) {
            if (node.type === 'clock') w.label = clockText(node);
            else if (node.type === 'countdown') w.label = countdownText(node.to, now, node.done, node.seconds);
            else w.queue_draw();
            next = Math.min(next, nextTick(node, now) ?? Infinity);
        }
        return next;
    };
    tick();
    return {
        root, inputs: env.inputs, scrollers: env.scrollers,
        /** The countdowns that run the widget when they end: [{ to, name }]. */
        ends: env.ends,
        /** Whether this tree contains any clock, countdown or timed ring. */
        hasTicks: env.times.length > 0,
        /** Update clocks and countdowns. Returns the milliseconds until they change again. */
        tick,
        refocus() {
            const e = focus && env.inputs.find((x) => x._id === focus);
            if (e) { e.grab_focus(); e.set_position(-1); }
        },
    };
}

/** The icon of an installed app, or null. */
export function appIcon(id) {
    try {
        return desktopAppIcon(Gio.DesktopAppInfo?.new(`${id}.desktop`)) ?? null;
    } catch (e) {
        return null;
    }
}
