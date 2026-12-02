// Bar editor — right-click the bar BACKGROUND to edit its edge / mode / thickness with a
// LIVE PREVIEW: every click re-arranges the bar immediately (not saved), and you commit with
// Save or revert with Discard. (A right-click ON a mounted item is claimed first by the
// in-bar chrome — inbar.js — and opens that item's context menu instead.) The popover is
// non-grabbing so the bar surface can re-arrange while it's open (an autohide/modal popover's
// seat grab would defer the re-arrange until it closed). It stays open until you Save or
// Discard; right-clicking the bar background again discards + closes.
//
// Anti-footgun: only safe, constrained choices (fixed edge/mode sets, thickness clamped), the
// current value highlighted, and an explicit Save/Discard so a misclick is never permanent.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';

import { extHide, extShow, extMoveToSlot, extReorder } from './items.js';
import { onQuarantineChanged } from './extensions.js';

const MIN_SIZE = 16;
const MAX_SIZE = 96;
const SIZE_STEP = 4;

// Fixed-spacer size stepper bounds (a spacer is a gap, so a wider range than bar thickness;
// resolveItems clamps the hard limit to 1–4096).
const SPACER_MIN = 8;
const SPACER_MAX = 512;
const SPACER_STEP = 8;

// Free-placement geometry (mode:free): x/y offset + width/height. Steppers move in POS_STEP; the
// hard bounds are generous (config coerces to non-negative). MIN_VISIBLE keeps a grabbable slice
// on-monitor when dragging so a free bar can never be lost off-screen.
const POS_STEP = 8;
const POS_MAX = 8000;
const MIN_VISIBLE = 40;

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
// Returns a handle for the in-bar chrome (inbar.js): { popover, isOpen, current, setItems }
// — so in-bar edits merge into the same pending preview while the editor is open.
export function attachEditor(barWidget, getBarCfg, actions, chrome = {}) {
    const popover = new Gtk.Popover();
    popover.add_css_class('theshell-menu');
    popover.add_css_class('bar-editor');
    popover.set_parent(barWidget);
    popover.set_autohide(false); // non-grabbing: lets the bar re-arrange live while open
    // Backstop: whatever closes the popover also hides the drag handle, so it can never linger
    // visible (and input-capturing) after the editor is gone. closeEditor() also hides it up front
    // for the normal paths; this covers any future close that bypasses commit/revert.
    if (chrome.handle) popover.connect('closed', () => chrome.handle.set_visible(false));

    let base = {}; // resolved cfg at open (for highlighting + the revert baseline)
    let pending = {}; // accumulated, previewed-but-unsaved changes
    let sizeLabel = null; // the "NNpx" label — updated in place during a drag (no full rebuild)
    const posLabels = { x: null, y: null }; // free-mode X/Y labels, updated live during a move drag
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
        box.append(makeTitle(`Edit "${c.name || c.id}"`));

        box.append(makeHeading('Edge'));
        box.append(makeChoiceRow(
            [['Top', 'top'], ['Bottom', 'bottom'], ['Left', 'left'], ['Right', 'right']],
            c.edge, (edge) => set({ edge })));

        box.append(makeHeading('Mode'));
        box.append(makeChoiceRow(
            [['Bar', 'bar'], ['Dock', 'dock'], ['Floating', 'floating'], ['Free', 'free']],
            c.mode, (mode) => set({ mode })));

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

        // Free placement: X/Y offset from the top-left corner + fixed W/H (0 = natural). Shown only
        // in free mode; you can also DRAG the whole bar to move it (the move gesture below).
        posLabels.x = null;
        posLabels.y = null;
        if (c.mode === 'free') {
            box.append(makeHeading('Position and size'));
            posLabels.x = makeGeomRow(box, 'X', c.x || 0, (v) => set({ x: clampPos(v) }));
            posLabels.y = makeGeomRow(box, 'Y', c.y || 0, (v) => set({ y: clampPos(v) }));
            makeGeomRow(box, 'W', c.width || 0, (v) => set({ width: clampPos(v) }), true);
            makeGeomRow(box, 'H', c.height || 0, (v) => set({ height: clampPos(v) }), true);
        }

        box.append(makeHeading('Corners'));
        box.append(makeChoiceRow(
            [['Square', 0], ['Soft', 8], ['Round', 12], ['Pill', 24]],
            c.radius || 0, (radius) => set({ radius })));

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

        // Extensions: which extensions appear on the bar + in which slot. ADDITIVE — an extension
        // not listed here auto-mounts at its default slot; the "×" writes an enabled:false tombstone
        // (removes it without forgetting it), "+ Add" brings a removed one back, the slot chooser
        // moves it, and ▲/▼ reorder within a slot. Read from the host's live palette (listExtensions)
        // so auto-mounted extensions show too — c.items alone can't see them. All edits funnel
        // through set({items}) → the live preview.
        appendExtensions(box, c, actions, set);

        // Spacers: empty items that either grow to eat slack or hold a fixed width, so you can
        // spread a slot's widgets out. Each edit rewrites the whole `items` array through the same
        // live-preview path.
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

        // Delete the whole bar — a DESTRUCTIVE action, kept apart from Save/Discard and
        // behind a confirm so a misclick never nukes a bar. Only shown when the caller
        // supports it (older embeddings pass no `delete`).
        if (typeof actions.delete === 'function') {
            const deleteBtn = new Gtk.Button({ label: 'Delete bar…', margin_top: 8 });
            deleteBtn.add_css_class('destructive-action');
            deleteBtn.connect('clicked', () => {
                const confirm = new Gtk.Popover();
                confirm.add_css_class('theshell-menu');
                confirm.set_parent(deleteBtn);
                confirm.set_autohide(true);
                confirm.connect('closed', () => confirm.unparent());
                const cbox = new Gtk.Box({
                    orientation: Gtk.Orientation.VERTICAL, spacing: 8,
                    margin_top: 8, margin_bottom: 8, margin_start: 8, margin_end: 8,
                });
                cbox.append(new Gtk.Label({ label: 'Delete this bar?', xalign: 0 }));
                const crow = new Gtk.Box({ spacing: 6, homogeneous: true });
                const cancel = new Gtk.Button({ label: 'Cancel' });
                const del = new Gtk.Button({ label: 'Delete' });
                del.add_css_class('destructive-action');
                cancel.connect('clicked', () => confirm.popdown());
                del.connect('clicked', () => { confirm.popdown(); doDelete(); });
                crow.append(cancel);
                crow.append(del);
                cbox.append(crow);
                confirm.set_child(cbox);
                confirm.popup();
            });
            box.append(deleteBtn);
        }

        // Save commits; the left button discards a pending change, or just closes when clean
        // (so there's always a visible way out — the popover doesn't close on click-outside).
        const isDirty = dirty();
        const footer = new Gtk.Box({
            spacing: 6,
            homogeneous: true,
            margin_bottom: 10,
            margin_start: 10,
            margin_end: 10,
        });
        const discardBtn = new Gtk.Button({ label: isDirty ? 'Discard' : 'Close' });
        const saveBtn = new Gtk.Button({ label: 'Save' });
        saveBtn.add_css_class('suggested-action');
        saveBtn.set_sensitive(isDirty);
        discardBtn.connect('clicked', revert); // revert with no pending just closes
        saveBtn.connect('clicked', commit);
        footer.append(discardBtn);
        footer.append(saveBtn);

        // The option list can outgrow the monitor (one row per extension + spacers); the
        // compositor can slide a popup on-screen but not shrink it, so a too-tall popover
        // used to clip whatever ended up past the edge — usually Save/Discard. Scroll the
        // CONTENT, capped to the monitor, and keep the footer outside the scroller so the
        // way out is always visible.
        const scroller = new Gtk.ScrolledWindow({
            hscrollbar_policy: Gtk.PolicyType.NEVER,
            vscrollbar_policy: Gtk.PolicyType.AUTOMATIC,
            propagate_natural_height: true,
            propagate_natural_width: true,
        });
        scroller.set_max_content_height(maxContentHeight());
        scroller.set_child(box);
        const outer = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        outer.append(scroller);
        outer.append(new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL, margin_bottom: 4 }));
        outer.append(footer);

        popover.set_child(outer);
    }

    // Room for the scrollable content: the monitor minus the footer and popover chrome, and
    // minus the bar itself only when the bar actually eats vertical space (top/bottom — keeps
    // the live-previewed bar visible under the popover). A side bar's `size` is horizontal
    // thickness, and a free bar can sit anywhere; both get the full monitor height. The cap
    // only has to keep the popup no taller than the output: the compositor then slides it
    // fully on-screen wherever the anchor is. Conservative fallback when the monitor is
    // unknown (not yet mapped).
    function maxContentHeight() {
        const g = monitorGeometry(barWidget);
        const c = cur();
        const horizontal = c.mode !== 'free' && (c.edge === 'top' || c.edge === 'bottom');
        const barSize = horizontal ? (c.size > 0 ? c.size : 32) : 0;
        const FOOTER_AND_CHROME = 120;
        return Math.max(160, (g ? g.height : 800) - barSize - FOOTER_AND_CHROME);
    }

    // The thickness resize handle is shown in edit mode, EXCEPT on a free bar — free bars resize
    // via the W/H steppers, and the handle can't resize them anyway (it drives `size`, which free
    // ignores). Hiding it also removes a second button-1 drag target overlapping the move gesture.
    function syncHandle() {
        if (chrome.handle) chrome.handle.set_visible(popover.is_visible() && cur().mode !== 'free');
    }

    // Preview a change live (re-arranges the bar, not saved), then refresh the popover.
    function set(changes) {
        Object.assign(pending, changes);
        actions.preview(pending);
        rebuild();
        syncHandle(); // a mode change flips whether the resize handle applies
    }
    // Fast path for a continuous drag: fires at pointer-motion rate, so it re-arranges the bar
    // but updates ONLY the size label in place — skipping the full popover rebuild() (a ~40-widget
    // teardown per sample). rebuild() runs once at drag-end to refresh the footer's dirty state.
    function previewSize(size) {
        pending.size = size;
        actions.preview(pending);
        if (sizeLabel) sizeLabel.set_label(`${size}px`);
    }
    // Same idea for a free-mode whole-bar move: update x/y + re-arrange, refresh only the X/Y
    // labels in place (no full rebuild); rebuild() runs once at drag-end.
    function previewMove(x, y) {
        pending.x = x;
        pending.y = y;
        actions.preview(pending);
        if (posLabels.x) posLabels.x.set_label(`${x}`);
        if (posLabels.y) posLabels.y.set_label(`${y}`);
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
    function doDelete() {
        if (typeof actions.delete !== 'function') return;
        // The bar is going away, so pending edits are moot. A failed delete keeps the
        // editor open (like a failed Save) so the failure is visible. On success,
        // actions.delete() synchronously reconciles the bars and destroys this widget
        // tree, so do not touch the popover or handle afterward.
        if (actions.delete() === false) return;
        pending = {};
    }
    function revert() {
        // Clear pending BEFORE the discard: the disk reconcile it triggers re-enters
        // refreshBase, which re-previews any still-set pending — it must see the editor
        // clean, or Discard would visually re-apply the edits it just abandoned. (The
        // commit path is safe as-is: its reconcile happens with pending equal to what was
        // just written, so the re-preview no-ops on the signature guards.)
        const wasDirty = dirty();
        pending = {};
        if (wasDirty) actions.discard(); // no disk-reconcile when there was nothing to revert
        closeEditor();
    }

    // Open the editor: snapshot the baseline, pin the popover to (x, y) in bar-local
    // coords. Shared by the background right-click below and the in-bar item menus'
    // "Edit bar…" entry (a fully-covered bar has no background left to right-click).
    function openEditor(x, y) {
        base = { ...getBarCfg() };
        pending = {};
        anchor = { x, y };
        rebuild();
        popover.popup();
        syncHandle(); // reveal the resize handle in edit mode (unless free — W/H steppers instead)
    }

    // Right-click: open (snapshot the baseline) when closed; discard + close when open.
    const click = new Gtk.GestureClick({ button: 3 }); // secondary
    click.connect('pressed', (_gesture, _nPress, x, y) => {
        if (popover.is_visible()) {
            revert();
        } else {
            openEditor(x, y);
        }
    });
    barWidget.add_controller(click);

    // Drag the edit-mode handle to resize the bar's thickness live. Maps the ABSOLUTE pointer
    // position (not GestureDrag's accumulated offset — the handle sits on the moving inner edge,
    // so an offset would drift) to a `size`, which flows through the same set()/preview path as
    // the +/- buttons.
    if (chrome.handle) {
        const drag = new Gtk.GestureDrag(); // default button 1
        // Claim the sequence so this handle drag is exclusive — a descendant claim cancels the
        // ancestor whole-bar move gesture, so grabbing the handle only ever resizes (never moves).
        drag.connect('drag-begin', () => drag.set_state(Gtk.EventSequenceState.CLAIMED));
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

    // Free-mode whole-bar MOVE: in edit mode, drag anywhere on a free bar to move it. Uses the
    // gesture's cumulative OFFSET added to the press-time x/y — for a move the whole surface (and
    // its local coordinate frame) travels with the pointer, so the compositor's press-time grab
    // origin makes offset == compositor-space delta (stable, no drift, unlike the resize handle).
    // It doesn't claim its sequence, so a descendant (a button/handle) that claims cancels it and
    // plain clicks still reach the extension under the pointer; when the bar isn't a free bar in
    // edit mode it explicitly denies itself so nothing is stolen. (drag-begin fires on press, so
    // `moved` gates the drag-end rebuild to real moves only.)
    const move = new Gtk.GestureDrag();
    let moving = false;
    let moved = false;
    let startX = 0;
    let startY = 0;
    let clampX = POS_MAX;
    let clampY = POS_MAX;
    move.connect('drag-begin', () => {
        moved = false;
        if (!popover.is_visible() || cur().mode !== 'free') {
            moving = false;
            move.set_state(Gtk.EventSequenceState.DENIED); // release the sequence (clicks pass through)
            return;
        }
        moving = true;
        const c = cur();
        startX = c.x || 0;
        startY = c.y || 0;
        // Keep at least MIN_VISIBLE px on the monitor so a free bar can never be dragged off-screen.
        const g = monitorGeometry(barWidget);
        clampX = Math.max(0, (g ? g.width : POS_MAX) - MIN_VISIBLE);
        clampY = Math.max(0, (g ? g.height : POS_MAX) - MIN_VISIBLE);
    });
    move.connect('drag-update', () => {
        if (!moving) return;
        const [ok, dx, dy] = move.get_offset();
        if (!ok) return;
        moved = true;
        previewMove(
            Math.max(0, Math.min(clampX, Math.round(startX + dx))),
            Math.max(0, Math.min(clampY, Math.round(startY + dy)))
        );
    });
    move.connect('drag-end', () => {
        if (!moving) return;
        moving = false;
        if (moved) rebuild(); // sync footer (Save enabled) with the dragged position; skip on a pure click
    });
    barWidget.add_controller(move);

    return {
        popover,
        isOpen: () => popover.is_visible(),
        open: openEditor,
        current: cur,
        setItems: (items) => set({ items }),
        // Re-baseline an OPEN editor after the on-disk config changed under it (external
        // edit, another writer). Without this, cur().items stays the popover-open-time
        // snapshot while the host has remounted to the NEW items — so in-bar spacer menus
        // would edit the wrong entry and a later Save would silently revert the external
        // change. pending still layers on top: a conflicting pending items[] edit remains
        // last-writer-wins, same as before.
        refreshBase: (cfg) => {
            if (!popover.is_visible()) return;
            base = { ...cfg };
            // The disk reconcile just re-arranged the live bar to the SAVED config; if
            // there are pending edits the editor still shows as active, put their
            // preview back on top of the new baseline (preview re-reads the raw config,
            // so it composes raw+pending exactly like any other preview).
            if (dirty()) actions.preview(pending);
            rebuild();
            syncHandle(); // the new baseline may have flipped free <-> non-free
        },
    };
}

export function makeTitle(text) {
    const l = new Gtk.Label({ label: text, xalign: 0, margin_bottom: 2 });
    l.add_css_class('heading');
    return l;
}

function makeHeading(text) {
    const l = new Gtk.Label({ label: text, xalign: 0 });
    l.add_css_class('dim-label');
    return l;
}

const SLOT_RANK = { start: 0, center: 1, end: 2 };

// The "Extensions" editor section: one row per extension the bar knows about (from the host's
// live palette), with a slot chooser (move), ▲/▼ (reorder within slot), and × (remove = hide
// tombstone), plus a "+ Add extension" picker to bring a removed one back. Additive: an unlisted
// extension auto-mounts, so this never has to enumerate the whole set to avoid losing one. Every
// edit rewrites items[] through set() → the live preview.
function appendExtensions(box, c, actions, set) {
    if (typeof actions.listExtensions !== 'function') return;
    let catalog;
    try {
        catalog = actions.listExtensions() || [];
    } catch (e) {
        return; // never let a palette hiccup break the editor
    }
    if (!catalog.length) return;
    box.append(makeHeading('Extensions'));
    const items0 = (c.items || []).slice();

    // The transforms live in items.js (shared with the in-bar chrome); a null return is a
    // no-op (already there / can't move) and must not dirty the pending state.
    const moveToSlot = (e, slot) => {
        const items = extMoveToSlot(items0, catalog, e, slot);
        if (items) set({ items });
    };
    const reorder = (e, dir) => {
        const items = extReorder(items0, catalog, e, dir);
        if (items) set({ items });
    };
    const hide = (e) => set({ items: extHide(items0, e) });
    const show = (e) => set({ items: extShow(items0, e) });

    const shown = catalog
        .filter((e) => e.enabled)
        .sort((a, b) => SLOT_RANK[a.currentSlot] - SLOT_RANK[b.currentSlot] || (a.currentOrder ?? 0) - (b.currentOrder ?? 0));
    for (const e of shown) {
        const row1 = new Gtk.Box({ spacing: 6 });
        const nameLabel = new Gtk.Label({ label: e.quarantined ? `⚠ ${e.name}` : e.name, xalign: 0, hexpand: true, max_width_chars: 16, single_line_mode: true });
        if (e.quarantined) nameLabel.set_tooltip_text(`Disabled after repeated errors: ${e.quarantineReason || 'crashed the bar'}`);
        row1.append(nameLabel);
        // A quarantined extension (auto-disabled after crashing/hanging the bar) gets
        // a Re-enable action that lifts the quarantine and reloads it (Stage 1 recovery).
        if (e.quarantined && typeof actions.clearQuarantine === 'function') {
            const reenable = new Gtk.Button({ label: 'Re-enable' });
            reenable.add_css_class('theshell-accent');
            reenable.set_tooltip_text('Reload and re-enable this extension');
            reenable.connect('clicked', () => {
                // The reload is async — reflect it in place and clear the warning
                // once it completes, so the row doesn't keep showing ⚠/Re-enable
                // for an extension that is already back (bot review).
                reenable.set_sensitive(false);
                reenable.set_label('Re-enabling…');
                // clearQuarantine resolves true only when EVERY host reloaded
                // cleanly — on any failure the control returns so the user can
                // retry (a broken extension must not display as recovered).
                const restore = (why) => {
                    reenable.set_sensitive(true);
                    reenable.set_label('Re-enable');
                    reenable.set_tooltip_text(`Reload failed${why ? ` (${why})` : ''}. Check the log and try again.`);
                };
                try {
                    Promise.resolve(actions.clearQuarantine(e.uuid)).then((ok) => {
                        if (ok === false) return restore('');
                        nameLabel.set_label(e.name);
                        nameLabel.set_tooltip_text(null);
                        if (reenable.get_parent()) row1.remove(reenable);
                        // A sibling bar still DISCOVERING the extension is outside
                        // the promise; if its later load fails, the host
                        // re-quarantines — at ANY later time, so subscribe rather
                        // than poll. Unsubscribes when the row dies (the popover
                        // rebuilds per open) or when the event fires.
                        if (typeof actions.listExtensions === 'function') {
                            let unsub = onQuarantineChanged((uuid) => {
                                if (uuid !== e.uuid) return;
                                try {
                                    const now = actions.listExtensions()
                                        .find((x) => x.uuid === e.uuid);
                                    // Only a RE-QUARANTINE consumes the watcher: a
                                    // benign clear event (another editor re-enabling
                                    // the same uuid) must not eat this row's guard
                                    // against a later failure (bot review).
                                    if (!now?.quarantined) return;
                                    nameLabel.set_label(`⚠ ${e.name}`);
                                    nameLabel.set_tooltip_text(
                                        `Disabled after repeated errors: ${now.quarantineReason || 'load failed'}`);
                                    if (!reenable.get_parent()) row1.append(reenable);
                                    restore(now.quarantineReason || '');
                                } catch (err2) { /* editor may be gone */ }
                                unsub?.();
                                unsub = null;
                            });
                            row1.connect('destroy', () => {
                                unsub?.();
                                unsub = null;
                            });
                        }
                    }).catch((err) => {
                        logError(err, 'clearQuarantine');
                        restore(err?.message ?? '');
                    });
                } catch (err) {
                    logError(err, 'clearQuarantine');
                    restore(err?.message ?? '');
                }
            });
            row1.append(reenable);
        }
        const rm = new Gtk.Button({ label: '×' });
        rm.set_tooltip_text('Remove from bar');
        rm.connect('clicked', () => hide(e));
        row1.append(rm);
        box.append(row1);

        const row2 = new Gtk.Box({ spacing: 6 });
        row2.append(makeChoiceRow([['Start', 'start'], ['Center', 'center'], ['End', 'end']], e.currentSlot, (slot) => moveToSlot(e, slot)));
        const up = new Gtk.Button({ label: '▲' });
        const dn = new Gtk.Button({ label: '▼' });
        up.set_tooltip_text('Move earlier in slot');
        dn.set_tooltip_text('Move later in slot');
        up.connect('clicked', () => reorder(e, -1));
        dn.connect('clicked', () => reorder(e, +1));
        row2.append(up);
        row2.append(dn);
        box.append(row2);
    }

    // "+ Add extension": bring back a removed (hidden) extension. When nothing's hidden, every
    // extension is already on the bar, so the button explains that instead of opening an empty list.
    const hidden = catalog.filter((e) => !e.enabled);
    const addBtn = new Gtk.Button({ label: '+ Add extension' });
    addBtn.set_sensitive(hidden.length > 0);
    if (!hidden.length) addBtn.set_tooltip_text('All extensions are already on the bar');
    addBtn.connect('clicked', () => {
        const pop = new Gtk.Popover();
        pop.add_css_class('theshell-menu');
        pop.set_parent(addBtn);
        pop.set_autohide(true);
        // Release the transient picker when it closes (click-outside cancel OR select-then-popdown),
        // so repeated opens don't leak parented popovers on the button.
        pop.connect('closed', () => pop.unparent());
        const list = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 2,
            margin_top: 6,
            margin_bottom: 6,
            margin_start: 6,
            margin_end: 6,
        });
        for (const e of hidden) {
            const b = new Gtk.Button({ label: e.name });
            b.connect('clicked', () => {
                pop.popdown();
                show(e);
            });
            list.append(b);
        }
        pop.set_child(list);
        pop.popup();
    });
    box.append(addBtn);
}

const clampPos = (v) => Math.max(0, Math.min(POS_MAX, Math.round(v)));

// A labelled numeric stepper row: [label] [−] [value] [+]. Appends to `box`, returns the value
// Label so a live move drag can update it in place. `isDim` → a 0 value renders as "auto".
function makeGeomRow(box, label, val, onChange, isDim) {
    const row = new Gtk.Box({ spacing: 6 });
    row.append(new Gtk.Label({ label, width_chars: 2, xalign: 0 }));
    const minus = new Gtk.Button({ label: '−' });
    const plus = new Gtk.Button({ label: '+' });
    const valLabel = new Gtk.Label({ label: isDim && !val ? 'auto' : `${val}`, width_chars: 5 });
    minus.connect('clicked', () => onChange(val - POS_STEP));
    plus.connect('clicked', () => onChange(val + POS_STEP));
    row.append(minus);
    row.append(valLabel);
    row.append(plus);
    box.append(row);
    return valLabel;
}

// The Gdk.Rectangle geometry of the monitor a widget's window is on (for on-screen clamping),
// or null if it can't be resolved (headless / not yet mapped).
function monitorGeometry(widget) {
    try {
        const root = widget.get_root && widget.get_root();
        const surface = root && root.get_surface && root.get_surface();
        // Prefer the widget's own display (multi-display-correct); fall back to the default.
        const display = (root && root.get_display && root.get_display()) || Gdk.Display.get_default();
        if (surface && display && display.get_monitor_at_surface) {
            const mon = display.get_monitor_at_surface(surface);
            if (mon) return mon.get_geometry();
        }
    } catch (e) {
        // fall through to null
    }
    return null;
}

// A row of buttons; the one matching `current` is highlighted.
// `options` are either bare strings (label == value) or [label, value] pairs. The button
// matching `current` (by value) is highlighted.
export function makeChoiceRow(options, current, onChoose) {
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
