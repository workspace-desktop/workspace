// Fonts — accessibility-grade typography controls, GNOME-Tweaks-shaped:
// preferred interface / document / monospace fonts, rendering (hinting +
// antialiasing), and the text scaling factor. Everything writes the STANDARD
// org.gnome.desktop.interface keys, which GTK apps (ours included) already
// follow through the settings portal — no custom plumbing, immediate effect.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';

import { page, group, row, comboRow, dim } from '../lib/widgets.js';

const SCHEMA = 'org.gnome.desktop.interface';

function ifaceSettings() {
    try {
        const src = Gio.SettingsSchemaSource.get_default();
        if (src && src.lookup(SCHEMA, true)) return Gio.Settings.new(SCHEMA);
    } catch (e) { /* fall through */ }
    return null;
}

// A row with a Gtk.FontDialogButton bound to a gsettings font-name key.
function fontRow(st, title, subtitle, key) {
    const btn = new Gtk.FontDialogButton({ dialog: new Gtk.FontDialog() });
    const cur = st.get_string(key);
    if (cur) btn.set_font_desc(Pango.FontDescription.from_string(cur));
    let syncing = false;
    btn.connect('notify::font-desc', () => {
        if (syncing) return;
        const d = btn.get_font_desc();
        if (d) st.set_string(key, d.to_string());
    });
    st.connect(`changed::${key}`, () => {
        syncing = true;
        btn.set_font_desc(Pango.FontDescription.from_string(st.get_string(key)));
        syncing = false;
    });
    return row(title, subtitle, btn);
}

function build(ctx) {
    const { widget, box } = page('Fonts',
        'Different eyes need different type — these apply to every app that follows the desktop font settings.');

    const st = ifaceSettings();
    if (!st) {
        box.append(dim('The org.gnome.desktop.interface schema is not available on this system.'));
        return widget;
    }

    box.append(group('Preferred fonts', [
        fontRow(st, 'Interface text', 'Menus, buttons, the shell', 'font-name'),
        fontRow(st, 'Document text', 'Reading and writing surfaces', 'document-font-name'),
        fontRow(st, 'Monospace text', 'Terminals and code', 'monospace-font-name'),
    ]));

    const HINTING = ['full', 'medium', 'slight', 'none'];
    const AA = ['rgba', 'grayscale', 'none'];
    box.append(group('Rendering', [
        comboRow('Hinting', 'How strongly glyphs snap to the pixel grid',
            ['Full', 'Medium', 'Slight', 'None'],
            Math.max(0, HINTING.indexOf(st.get_string('font-hinting'))),
            (idx) => st.set_string('font-hinting', HINTING[idx])),
        comboRow('Antialiasing', 'Subpixel suits LCDs; greyscale is display-agnostic',
            ['Subpixel (for LCD screens)', 'Standard (greyscale)', 'None'],
            Math.max(0, AA.indexOf(st.get_string('font-antialiasing'))),
            (idx) => st.set_string('font-antialiasing', AA[idx])),
    ]));

    // Text scaling: the accessibility lever — scales FONT size everywhere
    // without touching display scale. Spin in 5% steps, clamped sanely.
    const spin = Gtk.SpinButton.new_with_range(0.5, 3.0, 0.05);
    spin.set_digits(2);
    spin.set_value(st.get_double('text-scaling-factor') || 1.0);
    let applying = false;
    spin.connect('value-changed', () => {
        if (!applying) st.set_double('text-scaling-factor', spin.get_value());
    });
    st.connect('changed::text-scaling-factor', () => {
        applying = true;
        spin.set_value(st.get_double('text-scaling-factor'));
        applying = false;
    });
    box.append(group('Size', [row('Text scaling factor', '1.00 = default; applies live', spin)]));

    return widget;
}

export default {
    id: 'fonts',
    title: 'Fonts',
    icon: 'font-x-generic-symbolic',
    group: 'Display & Shell',
    keywords: ['font', 'text', 'size', 'scaling', 'hinting', 'antialiasing', 'accessibility', 'monospace'],
    sections: [
        { title: 'Preferred fonts', keywords: ['interface', 'document', 'monospace'] },
        { title: 'Rendering', keywords: ['hinting', 'antialiasing', 'subpixel'] },
        { title: 'Text size', keywords: ['scaling', 'bigger', 'accessibility'] },
    ],
    build,
};
