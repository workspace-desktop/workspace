// The living room's controls: accent, light or dark, and the bundled themes.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';

import { C } from './paint.js';
import { glyph } from './rooms.js';
import { Art, box, button, label, say } from './widgets.js';

const ROOT = GLib.getenv('WORKSPACE_ROOT') ||
    GLib.build_filenamev([GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path()), '..']);

const read = (...p) => {
    try {
        return new TextDecoder().decode(GLib.file_get_contents(GLib.build_filenamev([ROOT, 'config', ...p]))[1]);
    } catch (e) {
        return null;
    }
};

/** The bundled themes as { name, css }, the stock look first. */
export function themes() {
    const out = [{ name: 'Stock', css: '' }];
    try {
        const e = Gio.File.new_for_path(GLib.build_filenamev([ROOT, 'config', 'themes'])).enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
        for (let i = e.next_file(null); i; i = e.next_file(null)) {
            const file = i.get_name();
            const css = file.endsWith('.css') ? read('themes', file) : null;
            if (css) out.push({ name: file.slice(0, -4).replace(/^./, (c) => c.toUpperCase()).replace('Plan9', 'Plan 9'), css });
        }
    } catch (e) { /* no themes folder: the stock look only */ }
    return [out[0], ...out.slice(1).sort((a, b) => a.name.localeCompare(b.name))];
}

/** `apply(key, value)` writes one setting. Returns { widget, sync(state) }. */
export function lookControls(ui, apply, own) {
    const { u, pal } = ui;
    let accents = [];
    try {
        accents = JSON.parse(read('palette.json')).accents ?? [];
    } catch (e) { /* no palette: light, dark and themes remain */ }
    const dots = new Gtk.FlowBox({ selection_mode: Gtk.SelectionMode.NONE, max_children_per_line: 10, min_children_per_line: 6, column_spacing: 0.35 * u, row_spacing: 0.35 * u });
    const swatches = accents.map(({ hex, name }) => {
        const b = button(new Art(24, 24, [C(12, 12, 12, hex, { s: null })], pal, { width: 1.9 * u, height: 1.9 * u }), 'swatch', () => apply('accent', hex), { tooltip_text: name });
        b.remove_css_class('t-btn');
        dots.append(b);
        b.get_parent().focusable = false;
        return { b, hex, name };
    });
    const mode = (name, g, value) => {
        const inner = box(false, 0.5 * u, [new Art(24, 24, glyph(g, 'ink'), pal, { width: 1.2 * u, height: 1.2 * u }), label(name, '')], '', { halign: Gtk.Align.CENTER });
        return button(inner, '', () => apply('scheme', value), { hexpand: true, name });
    };
    const light = mode('Light', 'sun', 'default');
    const dark = mode('Dark', 'moon', 'prefer-dark');
    const all = themes();
    if (own && !all.some((t) => t.css === own)) all.unshift({ name: 'Yours', css: own });
    const chips = new Gtk.FlowBox({ selection_mode: Gtk.SelectionMode.NONE, max_children_per_line: 4, min_children_per_line: 2, column_spacing: 0.35 * u, row_spacing: 0.35 * u, homogeneous: true });
    const named = all.map((t) => {
        const b = button(t.name, '', () => apply('theme', t.css));
        chips.append(b);
        b.get_parent().focusable = false;
        return { b, ...t };
    });
    const mark = (b, on, name) => {
        if (on) b.add_css_class('on'); else b.remove_css_class('on');
        say(b, on ? `${name}, in use` : name);
    };
    return {
        widget: box(true, 0.7 * u, [dots, box(false, 0.5 * u, [light, dark]), chips]),
        sync(s) {
            for (const x of swatches) mark(x.b, x.hex.toLowerCase() === String(s.accent).toLowerCase(), x.name);
            mark(light, !s.dark, 'Light');
            mark(dark, s.dark, 'Dark');
            for (const x of named) mark(x.b, x.css === s.theme, x.name);
        },
        other(s, key) {
            if (key === 'scheme') return s.dark ? 'default' : 'prefer-dark';
            if (key === 'theme') return (all.find((t) => t.css !== s.theme) ?? all[0]).css;
            return (swatches.find((x) => x.hex.toLowerCase() !== String(s.accent).toLowerCase()) ?? {}).hex;
        },
    };
}
