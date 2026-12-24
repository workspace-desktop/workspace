// One look for every row in the bar's right-click menus: the label on a shared left
// edge, and on the right whatever says what a click does. A plain action has
// nothing there; an on/off setting has a small switch; a setting with several
// values shows the current one and a chevron, and expands into the list of values
// with a check mark on the current one. Extensions describe entries as plain
// objects ({ label, value, checked, choices, activate }); menuentry.js type-checks
// every field.

import Gtk from 'gi://Gtk?version=4.0';

import { normalizeEntry } from './menuentry.js';
import { wrapTip } from '../workspace-theme/tooltip.js';

const MAX_LABEL_CHARS = 40;
const MAX_VALUE_CHARS = 16;
// Tray labels come from other apps with no length limit.
const MAX_TOOLTIP_CHARS = 300;

// Long labels are cut in the MIDDLE: the tray flattens nested app menus into
// "Parent ▸ Leaf", and the leaf is the part that says what a click does. A label
// that may be cut carries its full text as a tooltip.
function rowLabel(text) {
    const l = new Gtk.Label({ label: text, xalign: 0, hexpand: true, max_width_chars: MAX_LABEL_CHARS });
    l.set_ellipsize(2 /* Pango MIDDLE */);
    if (text.length > MAX_LABEL_CHARS) l.set_tooltip_text(wrapTip(text.slice(0, MAX_TOOLTIP_CHARS)));
    return l;
}

function valueLabel(text) {
    const v = new Gtk.Label({ label: text, xalign: 1, max_width_chars: MAX_VALUE_CHARS });
    v.set_ellipsize(3 /* Pango END */);
    v.add_css_class('menu-item-value');
    return v;
}

// A flat menu row button for `entry` (an action or an on/off setting).
export function menuItem(entry, { destructive = false } = {}) {
    const { label, value, checked } = normalizeEntry(entry);
    const b = new Gtk.Button();
    b.add_css_class('menu-item');
    if (destructive) {
        // destructive-action too: the shipped themes and user themes style that.
        b.add_css_class('destructive-action');
        b.add_css_class('menu-item-destructive');
    }
    const row = new Gtk.Box({ spacing: 8 });
    row.append(rowLabel(label));
    if (value !== null) row.append(valueLabel(value));
    if (checked !== null) {
        // Shows the state only; the whole row is the click target.
        const sw = new Gtk.Switch({ active: checked, can_target: false, can_focus: false, valign: Gtk.Align.CENTER });
        sw.add_css_class('menu-switch');
        row.append(sw);
    }
    b.set_child(row);
    return b;
}

// An entry with `choices`: a header row (label, current value, chevron) that
// expands in place to one row per choice. `onPick(index)` runs when a choice is
// clicked. Returns the widget to append.
export function menuChoices(entry, onPick) {
    const { label, value, choices } = normalizeEntry(entry);
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    box.add_css_class('menu-choices-entry');
    const head = new Gtk.Button();
    head.add_css_class('menu-item');
    const row = new Gtk.Box({ spacing: 8 });
    row.append(rowLabel(label));
    const current = value ?? choices?.find((c) => c.selected)?.label ?? null;
    if (current !== null) row.append(valueLabel(current));
    const chevron = new Gtk.Image({ icon_name: 'pan-end-symbolic', pixel_size: 12 });
    chevron.add_css_class('menu-item-value');
    row.append(chevron);
    head.set_child(row);
    box.append(head);

    const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    list.add_css_class('menu-choices');
    (choices || []).forEach((c, i) => {
        const b = new Gtk.Button();
        b.add_css_class('menu-item');
        b.add_css_class('menu-choice');
        const r = new Gtk.Box({ spacing: 8 });
        const mark = new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 14 });
        mark.set_opacity(c.selected ? 1 : 0);
        r.append(mark);
        r.append(rowLabel(c.label));
        b.set_child(r);
        b.connect('clicked', () => onPick(i));
        list.append(b);
    });
    const rev = new Gtk.Revealer({
        child: list,
        reveal_child: false,
        transition_type: Gtk.RevealerTransitionType.SLIDE_DOWN,
        transition_duration: 120,
    });
    box.append(rev);
    head.connect('clicked', () => {
        const open = !rev.get_reveal_child();
        rev.set_reveal_child(open);
        chevron.set_from_icon_name(open ? 'pan-down-symbolic' : 'pan-end-symbolic');
    });
    return box;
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
        if (c instanceof Gtk.Button || c.has_css_class?.('menu-choices-entry')) {
            list.append(new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL }));
            return;
        }
    }
}
