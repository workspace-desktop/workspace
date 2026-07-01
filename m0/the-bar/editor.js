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

// Fixed-spacer size stepper bounds (a spacer is a gap, so a wider range than bar thickness;
// resolveItems clamps the hard limit to 1–4096).
const SPACER_MIN = 8;
const SPACER_MAX = 512;
const SPACER_STEP = 8;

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
export function attachEditor(barWidget, getBarCfg, actions, chrome = {}) {
    const popover = new Gtk.Popover();
    popover.set_parent(barWidget);
    popover.set_autohide(false); // non-grabbing: lets the bar re-arrange live while open
    // Backstop: whatever closes the popover also hides the drag handle, so it can never linger
    // visible (and input-capturing) after the editor is gone. closeEditor() also hides it up front
    // for the normal paths; this covers any future close that bypasses commit/revert.
    if (chrome.handle) popover.connect('closed', () => chrome.handle.set_visible(false));

    let base = {}; // resolved cfg at open (for highlighting + the revert baseline)
    let pending = {}; // accumulated, previewed-but-unsaved changes
    let sizeLabel = null; // the "NNpx" label — updated in place during a drag (no full rebuild)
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
        sizeLabel = new Gtk.Label({ label: `${size}px`, width_chars: 5 });
        sizeRow.append(thinner);
        sizeRow.append(sizeLabel);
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

        // Spacers: empty items that either grow to eat slack or hold a fixed width, so you can
        // spread a slot's widgets out. Each edit rewrites the whole `items` array through the same
        // live-preview path; extension items ride along (re-resolved to their canonical shape, but
        // functionally unchanged — they still auto-mount, and an extension change never restarts here).
        box.append(makeHeading('Spacers'));
        const items = (c.items || []).slice();
        const updateItem = (idx, changes) =>
            set({ items: items.map((it, i) => (i === idx ? { ...it, ...changes } : it)) });
        items.forEach((it, idx) => {
            if (it.type !== 'spacer') return;
            const row = new Gtk.Box({ spacing: 6 });
            row.append(makeChoiceRow([['Start', 'start'], ['Center', 'center'], ['End', 'end']], it.slot || 'start', (slot) => updateItem(idx, { slot })));
            const rm = new Gtk.Button({ label: '×' });
            rm.connect('clicked', () => set({ items: items.filter((_, i) => i !== idx) }));
            row.append(rm);
            box.append(row);

            const row2 = new Gtk.Box({ spacing: 6 });
            const grow = it.grow !== false;
            row2.append(makeChoiceRow([['Grow', true], ['Fixed', false]], grow, (g) => updateItem(idx, { grow: g })));
            if (!grow) {
                const s = it.size > 0 ? it.size : 32;
                const minus = new Gtk.Button({ label: '−' });
                const plus = new Gtk.Button({ label: '+' });
                minus.connect('clicked', () => updateItem(idx, { size: Math.max(SPACER_MIN, s - SPACER_STEP) }));
                plus.connect('clicked', () => updateItem(idx, { size: Math.min(SPACER_MAX, s + SPACER_STEP) }));
                row2.append(minus);
                row2.append(new Gtk.Label({ label: `${s}px`, width_chars: 5 }));
                row2.append(plus);
            }
            box.append(row2);
        });
        const addSpacer = new Gtk.Button({ label: '+ Spacer' });
        addSpacer.connect('clicked', () => {
            // Land a new spacer after everything currently in the bar (max order + 1) so it
            // doesn't collide with an existing order after a remove/re-add.
            const nextOrder = items.reduce((m, it) => Math.max(m, it.order ?? 0), -1) + 1;
            set({ items: items.concat([{ type: 'spacer', slot: 'start', order: nextOrder, grow: true, size: 32 }]) });
        });
        box.append(addSpacer);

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
    // Fast path for a continuous drag: fires at pointer-motion rate, so it re-arranges the bar
    // but updates ONLY the size label in place — skipping the full popover rebuild() (a ~40-widget
    // teardown per sample). rebuild() runs once at drag-end to refresh the footer's dirty state.
    function previewSize(size) {
        pending.size = size;
        actions.preview(pending);
        if (sizeLabel) sizeLabel.set_label(`${size}px`);
    }
    function closeEditor() {
        if (chrome.handle) chrome.handle.set_visible(false); // hide the drag handle with the editor
        popover.popdown();
    }
    function commit() {
        // commit returns false if it couldn't persist — keep the editor open so a failed Save
        // is visible (it doesn't just close + silently revert).
        if (actions.commit(pending) === false) return;
        pending = {};
        closeEditor();
    }
    function revert() {
        if (dirty()) actions.discard(); // no disk-reconcile when there was nothing to revert
        pending = {};
        closeEditor();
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
            if (chrome.handle) chrome.handle.set_visible(true); // reveal the drag handle in edit mode
        }
    });
    barWidget.add_controller(click);

    // Drag the edit-mode handle to resize the bar's thickness live. Maps the ABSOLUTE pointer
    // position (not GestureDrag's accumulated offset — the handle sits on the moving inner edge,
    // so an offset would drift) to a `size`, which flows through the same set()/preview path as
    // the +/- buttons.
    if (chrome.handle) {
        const drag = new Gtk.GestureDrag(); // default button 1
        drag.connect('drag-update', () => {
            const overlay = chrome.handle.get_parent();
            if (!overlay) return;
            const [ok, hx, hy] = drag.get_point(null);
            if (!ok) return;
            const [ok2, ox, oy] = chrome.handle.translate_coordinates(overlay, hx, hy);
            if (!ok2) return;
            const w = overlay.get_width();
            const h = overlay.get_height();
            const edge = cur().edge;
            let size;
            if (edge === 'bottom') size = h - oy;
            else if (edge === 'left') size = ox;
            else if (edge === 'right') size = w - ox;
            else size = oy; // top (default)
            previewSize(Math.max(MIN_SIZE, Math.min(MAX_SIZE, Math.round(size))));
        });
        // One rebuild at the end syncs the footer (Save now enabled) with the dragged size.
        drag.connect('drag-end', () => rebuild());
        chrome.handle.add_controller(drag);
    }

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
