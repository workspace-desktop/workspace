// Bar editor — an early in-place editor: right-click a bar to change its edge, mode, or
// thickness. Each choice applies LIVE (the host reconciles the surface without a restart) so
// the popover stays open and you can keep tweaking. This is the menu slice of the editor;
// drag handles + a full constrained editor come later (see .notes/bar-design-spec.md §5).
//
// Anti-footgun (the design goal — KDE's panel editing is too easy to break): only the
// safe, constrained choices are offered (a fixed set of edges/modes, thickness clamped to
// a sane range), and the current value is highlighted, so you can't author a broken state.

import Gtk from 'gi://Gtk?version=4.0';

const MIN_SIZE = 16;
const MAX_SIZE = 96;
const SIZE_STEP = 4;

// Open the popover AWAY from the bar's edge: a top bar opens downward, a left bar to the
// right, etc. — so the editor never overlaps the bar it's editing.
const POSITION = {
    top: Gtk.PositionType.BOTTOM,
    bottom: Gtk.PositionType.TOP,
    left: Gtk.PositionType.RIGHT,
    right: Gtk.PositionType.LEFT,
};

// Attach a right-click "edit bar" popover. `getBarCfg()` returns the CURRENT resolved bar
// (re-read each open + after each edit, so highlights track live changes); `applyEdit(changes)`
// applies + persists the change.
export function attachEditor(barWidget, getBarCfg, applyEdit) {
    const popover = new Gtk.Popover();
    popover.set_parent(barWidget);
    // NON-grabbing on purpose: an autohide popover grabs the seat to close on click-outside,
    // and while that grab is held the compositor won't re-arrange the bar surface — so edits
    // wouldn't apply until you clicked out. Without the grab, edits apply live while it's
    // open; right-click the bar again to close it.
    popover.set_autohide(false);

    // Rebuild the popover contents from the current config (after an edit + on each open) so
    // the highlighted "current" values and the open direction stay correct.
    function rebuild() {
        const cfg = getBarCfg();
        popover.set_position(POSITION[cfg.edge] ?? Gtk.PositionType.BOTTOM);

        const box = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 8,
            margin_top: 10,
            margin_bottom: 10,
            margin_start: 10,
            margin_end: 10,
        });
        box.append(makeTitle(`Edit “${cfg.name || cfg.id}”`));

        box.append(makeHeading('Edge'));
        box.append(makeChoiceRow(['top', 'bottom', 'left', 'right'], cfg.edge, (edge) => choose({ edge })));

        box.append(makeHeading('Mode'));
        box.append(makeChoiceRow(['bar', 'dock', 'floating', 'free'], cfg.mode, (mode) => choose({ mode })));

        box.append(makeHeading('Thickness'));
        const sizeRow = new Gtk.Box({ spacing: 6 });
        const size = cfg.size > 0 ? cfg.size : 32;
        const thinner = new Gtk.Button({ label: '−' }); // minus
        const thicker = new Gtk.Button({ label: '+' });
        thinner.connect('clicked', () => choose({ size: Math.max(MIN_SIZE, size - SIZE_STEP) }));
        thicker.connect('clicked', () => choose({ size: Math.min(MAX_SIZE, size + SIZE_STEP) }));
        sizeRow.append(thinner);
        sizeRow.append(new Gtk.Label({ label: `${size}px`, width_chars: 5 }));
        sizeRow.append(thicker);
        box.append(sizeRow);

        popover.set_child(box);
    }

    // Apply an edit, then rebuild so the popover reflects the new state — it stays open and
    // applies LIVE (no grab to defer the surface change), so you can tweak several in a row.
    function choose(changes) {
        applyEdit(changes);
        rebuild();
        if (!popover.is_visible()) popover.popup(); // idempotent guard
    }

    // Right-click the bar toggles the editor (since it doesn't auto-close on click-outside).
    const click = new Gtk.GestureClick({ button: 3 }); // secondary
    click.connect('pressed', () => {
        if (popover.is_visible()) {
            popover.popdown();
        } else {
            rebuild();
            popover.popup();
        }
    });
    barWidget.add_controller(click);

    return popover;
}

function makeTitle(text) {
    const l = new Gtk.Label({ label: text, xalign: 0, margin_bottom: 2 });
    l.add_css_class('heading'); // base GTK class
    return l;
}

function makeHeading(text) {
    const l = new Gtk.Label({ label: text, xalign: 0 });
    l.add_css_class('dim-label'); // base GTK class
    return l;
}

// A row of buttons; the one matching `current` is highlighted (suggested-action).
function makeChoiceRow(options, current, onChoose) {
    const row = new Gtk.Box({ spacing: 4, homogeneous: true });
    for (const opt of options) {
        const btn = new Gtk.Button({ label: opt });
        if (opt === current) btn.add_css_class('suggested-action');
        btn.connect('clicked', () => onChoose(opt));
        row.append(btn);
    }
    return row;
}
