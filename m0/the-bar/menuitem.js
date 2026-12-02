// One look for every row in the bar's right-click menus: the label on a shared left
// edge and, for a setting, its current value dimmed on the right. Extensions describe
// entries as plain objects ({ label, value, checked, activate }); the fields come
// from extension code, so menuentry.js type-checks each one.

import Gtk from 'gi://Gtk?version=4.0';

import { normalizeEntry } from './menuentry.js';

const MAX_LABEL_CHARS = 40;
const MAX_VALUE_CHARS = 16;

// A flat menu row button for `entry`.
export function menuItem(entry, { destructive = false } = {}) {
    const { label, value } = normalizeEntry(entry);
    const b = new Gtk.Button();
    b.add_css_class('menu-item');
    if (destructive) b.add_css_class('menu-item-destructive');
    const row = new Gtk.Box({ spacing: 8 });
    const text = new Gtk.Label({ label, xalign: 0, hexpand: true, max_width_chars: MAX_LABEL_CHARS });
    text.set_ellipsize(3 /* Pango END */);
    row.append(text);
    if (value !== null) {
        const v = new Gtk.Label({ label: value, xalign: 1, max_width_chars: MAX_VALUE_CHARS });
        v.set_ellipsize(3 /* Pango END */);
        v.add_css_class('menu-item-value');
        row.append(v);
    }
    b.set_child(row);
    return b;
}

// A small section title for a menu (the item's name).
export function menuTitle(text) {
    const l = new Gtk.Label({ label: text, xalign: 0 });
    l.add_css_class('menu-title');
    return l;
}

// A thin rule between groups, added only when something above it is a menu row.
export function appendSeparator(list) {
    for (let c = list.get_first_child(); c; c = c.get_next_sibling()) {
        if (c instanceof Gtk.Button) {
            list.append(new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL }));
            return;
        }
    }
}
