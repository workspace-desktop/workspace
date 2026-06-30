// Bar editor — an early in-place editor: right-click a bar to change its edge, mode, or
// thickness. Each choice writes the config (via writeBarEdit), which the config watcher
// picks up and hot-reloads. This is the menu slice of the editor; drag handles + a full
// constrained editor come later (see .notes/bar-design-spec.md §5).
//
// Anti-footgun (the design goal — KDE's panel editing is too easy to break): only the
// safe, constrained choices are offered (a fixed set of edges/modes, thickness clamped to
// a sane range), and the current value is highlighted, so you can't author a broken state.

import Gtk from 'gi://Gtk?version=4.0';

const MIN_SIZE = 16;
const MAX_SIZE = 96;
const SIZE_STEP = 4;

// Attach a right-click "edit bar" popover to a bar's widget. `barCfg` is the resolved bar;
// `applyEdit(changes)` persists the change (writes the config → hot-reload).
export function attachEditor(barWidget, barCfg, applyEdit) {
    const popover = new Gtk.Popover();
    popover.set_parent(barWidget);

    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 8,
        margin_top: 10,
        margin_bottom: 10,
        margin_start: 10,
        margin_end: 10,
    });

    box.append(makeTitle(`Edit “${barCfg.name || barCfg.id}”`));

    // Edge.
    box.append(makeHeading('Edge'));
    box.append(
        makeChoiceRow(['top', 'bottom', 'left', 'right'], barCfg.edge, (edge) => {
            popover.popdown();
            applyEdit({ edge });
        })
    );

    // Mode.
    box.append(makeHeading('Mode'));
    box.append(
        makeChoiceRow(['bar', 'dock', 'floating'], barCfg.mode, (mode) => {
            popover.popdown();
            applyEdit({ mode });
        })
    );

    // Thickness.
    box.append(makeHeading('Thickness'));
    const sizeRow = new Gtk.Box({ spacing: 6 });
    const size = barCfg.size > 0 ? barCfg.size : 32;
    const sizeLabel = new Gtk.Label({ label: `${size}px`, width_chars: 5 });
    const thinner = new Gtk.Button({ label: '−' }); // minus sign
    const thicker = new Gtk.Button({ label: '+' });
    thinner.connect('clicked', () => {
        popover.popdown();
        applyEdit({ size: Math.max(MIN_SIZE, size - SIZE_STEP) });
    });
    thicker.connect('clicked', () => {
        popover.popdown();
        applyEdit({ size: Math.min(MAX_SIZE, size + SIZE_STEP) });
    });
    sizeRow.append(thinner);
    sizeRow.append(sizeLabel);
    sizeRow.append(thicker);
    box.append(sizeRow);

    popover.set_child(box);

    // Right-click (secondary button = 3) anywhere on the bar opens the editor.
    const click = new Gtk.GestureClick({ button: 3 });
    click.connect('pressed', () => popover.popup());
    barWidget.add_controller(click);

    return popover;
}

function makeTitle(text) {
    const l = new Gtk.Label({ label: text, xalign: 0, margin_bottom: 2 });
    l.add_css_class('heading'); // base GTK class (libadwaita's title-4 is a no-op here)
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
