// Bar editor — right-click a bar to edit its edge / mode / thickness with a LIVE PREVIEW:
// every click re-arranges the bar immediately (not saved), and you commit with Save or revert
// with Discard. The popover is non-grabbing so the bar surface can re-arrange while it's open
// (an autohide/modal popover's seat grab would defer the re-arrange until it closed). It stays
// open until you Save or Discard; right-clicking the bar again discards + closes.
//
// Anti-footgun: only safe, constrained choices (fixed edge/mode sets, thickness clamped), the
// current value highlighted, and an explicit Save/Discard so a misclick is never permanent.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';

const MIN_SIZE = 16;
const MAX_SIZE = 96;
const SIZE_STEP = 4;

// Open the popover AWAY from the bar's edge (top → down, left → right, …).
const POSITION = {
    top: Gtk.PositionType.BOTTOM,
    bottom: Gtk.PositionType.TOP,
    left: Gtk.PositionType.RIGHT,
    right: Gtk.PositionType.LEFT,
};

// `getBarCfg()` returns the current resolved bar (snapshotted as the baseline on open).
// `actions` = { preview(pending), commit(pending), discard() }:
//   preview — re-arrange the bar to (original + pending) WITHOUT saving (live preview)
//   commit  — persist `pending` to the config
//   discard — revert the bar to the saved config
export function attachEditor(barWidget, getBarCfg, actions) {
    const popover = new Gtk.Popover();
    popover.set_parent(barWidget);
    popover.set_autohide(false); // non-grabbing: lets the bar re-arrange live while open

    let base = {}; // resolved cfg at open (for highlighting + the revert baseline)
    let pending = {}; // accumulated, previewed-but-unsaved changes
    let anchor = null; // where you right-clicked (bar-local coords) — the popover pins here so
    // it doesn't jump when a mode change resizes the bar (a full-width bar would otherwise
    // re-anchor the popover to the whole strip and get placed flush against an edge).

    const cur = () => ({ ...base, ...pending });
    const dirty = () => Object.keys(pending).length > 0;

    function rebuild() {
        const c = cur();
        popover.set_position(POSITION[c.edge] ?? Gtk.PositionType.BOTTOM);
        // Pin to the original click for SAME-edge previews (a mode/size change that resizes the
        // bar) so the popover doesn't slide off. On an EDGE change the click is on the old edge,
        // so clear the pin and let GTK re-anchor to the moved bar (else it drifts off-screen).
        if (anchor) {
            // Same-edge preview → keep the pin; edge change → drop the stale pin (re-anchor to
            // the moved bar). Only touched when there's a pin to manage.
            popover.set_pointing_to(
                c.edge === base.edge
                    ? new Gdk.Rectangle({ x: anchor.x, y: anchor.y, width: 1, height: 1 })
                    : null
            );
        }

        const box = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 8,
            margin_top: 10,
            margin_bottom: 10,
            margin_start: 10,
            margin_end: 10,
        });
        box.append(makeTitle(`Edit “${c.name || c.id}”`));

        box.append(makeHeading('Edge'));
        box.append(makeChoiceRow(['top', 'bottom', 'left', 'right'], c.edge, (edge) => set({ edge })));

        box.append(makeHeading('Mode'));
        box.append(makeChoiceRow(['bar', 'dock', 'floating', 'free'], c.mode, (mode) => set({ mode })));

        box.append(makeHeading('Thickness'));
        const sizeRow = new Gtk.Box({ spacing: 6 });
        const size = c.size > 0 ? c.size : 32;
        const thinner = new Gtk.Button({ label: '−' }); // minus
        const thicker = new Gtk.Button({ label: '+' });
        thinner.connect('clicked', () => set({ size: Math.max(MIN_SIZE, size - SIZE_STEP) }));
        thicker.connect('clicked', () => set({ size: Math.min(MAX_SIZE, size + SIZE_STEP) }));
        sizeRow.append(thinner);
        sizeRow.append(new Gtk.Label({ label: `${size}px`, width_chars: 5 }));
        sizeRow.append(thicker);
        box.append(sizeRow);

        // Display: which layer the bar sits on (applies live) + how it reveals (config now;
        // the hide/overview behaviours render once their machinery lands — see CONFIG.md).
        box.append(makeHeading('Layer'));
        box.append(makeChoiceRow(
            [['Background', 'background'], ['Normal', 'top'], ['On top', 'overlay']],
            c.layer || 'top', (layer) => set({ layer })));

        box.append(makeHeading('Reveal'));
        box.append(makeChoiceRow(
            [['Always', 'always'], ['Auto-hide', 'autohide'], ['Smart-hide', 'dodge'], ['Overview', 'overview']],
            c.reveal || 'always', (reveal) => set({ reveal })));

        // Save commits; the left button discards a pending change, or just closes when clean
        // (so there's always a visible way out — the popover doesn't close on click-outside).
        box.append(new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL, margin_top: 4 }));
        const isDirty = dirty();
        const footer = new Gtk.Box({ spacing: 6, homogeneous: true });
        const discardBtn = new Gtk.Button({ label: isDirty ? 'Discard' : 'Close' });
        const saveBtn = new Gtk.Button({ label: 'Save' });
        saveBtn.add_css_class('suggested-action');
        saveBtn.set_sensitive(isDirty);
        discardBtn.connect('clicked', revert); // revert with no pending just closes
        saveBtn.connect('clicked', commit);
        footer.append(discardBtn);
        footer.append(saveBtn);
        box.append(footer);

        popover.set_child(box);
    }

    // Preview a change live (re-arranges the bar, not saved), then refresh the popover.
    function set(changes) {
        Object.assign(pending, changes);
        actions.preview(pending);
        rebuild();
    }
    function commit() {
        // commit returns false if it couldn't persist — keep the editor open so a failed Save
        // is visible (it doesn't just close + silently revert).
        if (actions.commit(pending) === false) return;
        pending = {};
        popover.popdown();
    }
    function revert() {
        if (dirty()) actions.discard(); // no disk-reconcile when there was nothing to revert
        pending = {};
        popover.popdown();
    }

    // Right-click: open (snapshot the baseline) when closed; discard + close when open.
    const click = new Gtk.GestureClick({ button: 3 }); // secondary
    click.connect('pressed', (_gesture, _nPress, x, y) => {
        if (popover.is_visible()) {
            revert();
        } else {
            base = { ...getBarCfg() };
            pending = {};
            anchor = { x, y }; // pin the popover to the click point (bar-local coords)
            rebuild();
            popover.popup();
        }
    });
    barWidget.add_controller(click);

    return popover;
}

function makeTitle(text) {
    const l = new Gtk.Label({ label: text, xalign: 0, margin_bottom: 2 });
    l.add_css_class('heading');
    return l;
}

function makeHeading(text) {
    const l = new Gtk.Label({ label: text, xalign: 0 });
    l.add_css_class('dim-label');
    return l;
}

// A row of buttons; the one matching `current` is highlighted.
// `options` are either bare strings (label == value) or [label, value] pairs. The button
// matching `current` (by value) is highlighted.
function makeChoiceRow(options, current, onChoose) {
    const row = new Gtk.Box({ spacing: 4, homogeneous: true });
    for (const opt of options) {
        const [label, value] = Array.isArray(opt) ? opt : [opt, opt];
        const btn = new Gtk.Button({ label });
        if (value === current) btn.add_css_class('suggested-action');
        btn.connect('clicked', () => onChoose(value));
        row.append(btn);
    }
    return row;
}
