// Displays — monitor layout, modes, orientation, mirroring. Talks to the
// Core's org.theshell.Outputs1 (GetState/Apply/Confirm/Revert/Changed). The
// panel keeps two models: `current` (the compositor's last-reported state)
// and `working` (the user's edits). Apply sends `working` with confirm:true;
// the Core holds the previous config and its own 30s revert watchdog, so a
// closed settings app can never strand a broken layout.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

// Identify badges are OVERLAY layer surfaces — optional: without the preload
// (nested under a host desktop) the import fails and the button hides itself.
let LayerShell = null;
try {
    ({ default: LayerShell } = await import('gi://Gtk4LayerShell'));
} catch (e) {
    LayerShell = null;
}

import { heading, dim, clamp, PAGE_MAX_WIDTH } from '../lib/widgets.js';
import { screenNumber } from '../../the-theme/screen-numbers.js';

const OUTPUTS_BUS = ['org.theshell.Core', '/org/theshell/Outputs', 'org.theshell.Outputs1'];
// Matches the COMPOSITOR's revert watchdog (displays::REVERT_TIMEOUT_SECS).
const REVERT_SECONDS = 30;

function buildPanel(ctx) {
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 28,
        margin_bottom: 36,
        margin_start: 32,
        margin_end: 32,
        hexpand: true,
    });
    box.set_size_request(380, -1);
    const title = new Gtk.Label({ label: 'Displays', xalign: 0 });
    title.add_css_class('settings-page-title');
    box.append(title);
    const status = dim('Connecting to the compositor…');
    box.append(status);

    let proxy = null;
    let current = null; // last GetState payload (parsed)
    let working = null; // editable copies of current.outputs
    let selectedName = null;
    let readOnly = false; // nested (winit) backend: view, no Apply
    let revertTimerId = 0;
    let dragging = null;
    let dirty = false; // unsaved edits: a Changed-signal reload must not eat them

    // --- model helpers ---
    const logicalSize = (o) => {
        // Logical = mode / scale (positions live in logical space) — a
        // 3840-wide panel at 200% occupies 1920 in the layout, not 3840.
        const m = o.mode || { width: 1920, height: 1080 };
        const portrait = o.orientation === '90' || o.orientation === '270' ||
            o.orientation === 'flipped-90' || o.orientation === 'flipped-270';
        const sc = o.scale > 0 ? o.scale : 1.0;
        const w = Math.round((portrait ? m.height : m.width) / sc);
        const h = Math.round((portrait ? m.width : m.height) / sc);
        return { w, h };
    };
    const toWorking = (st) => st.outputs.map((o) => ({
        name: o.name,
        make: o.make,
        model: o.model,
        enabled: o.enabled,
        x: o.x,
        y: o.y,
        mode: o.current_mode ? { ...o.current_mode } :
            (Array.isArray(o.modes) && o.modes[0]
                ? { width: o.modes[0].width, height: o.modes[0].height, refresh_mhz: o.modes[0].refresh_mhz }
                : null),
        orientation: o.orientation || 'normal',
        mirror_of: o.mirror_of || null,
        primary: !!o.primary,
        scale: typeof o.scale === 'number' && o.scale > 0 ? o.scale : 1.0,
        modes: Array.isArray(o.modes) ? o.modes : [],
        mm_width: o.mm_width,
        mm_height: o.mm_height,
    }));
    const inches = (o) => {
        if (!o.mm_width || !o.mm_height) return '';
        return ` ${Math.round(Math.hypot(o.mm_width, o.mm_height) / 25.4)}"`;
    };
    const displayLabel = (o) => `${o.make === 'unknown' ? '' : `${o.make} `}${o.model}${inches(o)}`;
    const hz = (mhz) => {
        const v = mhz / 1000;
        return Number.isInteger(v) ? `${v} Hz` : `${v.toFixed(2)} Hz`;
    };
    const enabledExtending = () => working.filter((o) => o.enabled && !o.mirror_of);
    const isMirrorMode = () => {
        const on = working.filter((o) => o.enabled);
        const sources = on.filter((o) => !o.mirror_of);
        return on.length > 1 && sources.length === 1 && on.every((o) => o === sources[0] || o.mirror_of === sources[0].name);
    };

    const buildRequest = (list) => ({
        // confirm: the Core arms its own revert watchdog; Confirm/Revert below.
        confirm: true,
        outputs: list.map((o) => {
            const out = { name: o.name, enabled: o.enabled, primary: o.primary };
            if (o.mode) out.mode = { width: o.mode.width, height: o.mode.height, refresh_mhz: o.mode.refresh_mhz };
            out.position = [o.x, o.y];
            out.orientation = o.orientation;
            out.scale = o.scale || 1.0;
            if (o.mirror_of) out.mirror_of = o.mirror_of;
            return out;
        }),
    });

    // Snap a dragged monitor's edges to its neighbours, resolve overlap by
    // nudging along the smaller overlap axis, then normalize to a (0,0) origin.
    const snapAndResolve = (moved) => {
        const others = enabledExtending().filter((o) => o !== moved);
        const ms = logicalSize(moved);
        const SNAP = 160; // logical px
        for (const other of others) {
            const os = logicalSize(other);
            if (Math.abs(moved.x - (other.x + os.w)) < SNAP) moved.x = other.x + os.w;
            if (Math.abs((moved.x + ms.w) - other.x) < SNAP) moved.x = other.x - ms.w;
            if (Math.abs(moved.x - other.x) < SNAP) moved.x = other.x;
            if (Math.abs(moved.y - (other.y + os.h)) < SNAP) moved.y = other.y + os.h;
            if (Math.abs((moved.y + ms.h) - other.y) < SNAP) moved.y = other.y - ms.h;
            if (Math.abs(moved.y - other.y) < SNAP) moved.y = other.y;
        }
        for (const other of others) {
            const os = logicalSize(other);
            const ox = Math.min(moved.x + ms.w, other.x + os.w) - Math.max(moved.x, other.x);
            const oy = Math.min(moved.y + ms.h, other.y + os.h) - Math.max(moved.y, other.y);
            if (ox > 0 && oy > 0) {
                if (ox < oy) moved.x += (moved.x >= other.x ? ox : -ox);
                else moved.y += (moved.y >= other.y ? oy : -oy);
            }
        }
        const ext = enabledExtending();
        const minX = Math.min(...ext.map((o) => o.x));
        const minY = Math.min(...ext.map((o) => o.y));
        for (const o of ext) { o.x -= minX; o.y -= minY; }
    };

    // --- UI scaffolding ---
    const content = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(content);

    // --- identify badges: a numbered square on every live monitor ------------
    // Assigned at the end of build(); the identify helpers close over it.
    let root = null;
    let identifyWins = [];
    let identifyTimer = 0;
    // Whether badges BELONG on screen, as distinct from whether they are on screen
    // right now. Leaving the Displays page takes them down without changing the
    // answer, so coming back puts them up again.
    let identifyWanted = false;
    const hideIdentify = () => {
        if (identifyTimer) { GLib.source_remove(identifyTimer); identifyTimer = 0; }
        for (const w of identifyWins.splice(0)) {
            try { w.destroy(); } catch (e) { /* already gone with its monitor */ }
        }
    };
    const showIdentify = () => {
        identifyWanted = true;
        hideIdentify();
        if (!LayerShell || !LayerShell.is_supported() || !working) return;
        const mons = Gdk.Display.get_default()?.get_monitors?.();
        if (!mons) return;
        for (let i = 0; i < mons.get_n_items(); i++) {
            const mon = mons.get_item(i);
            const conn = mon.get_connector?.();
            const idx = working.findIndex((o) => o.name === conn);
            if (idx < 0) continue;
            const w = new Gtk.Window();
            // Marks the window itself transparent in style.css: with no layer-shell
            // anchors the surface is content-sized and centred on the monitor, but a
            // Gtk.Window still paints its own background behind the badge, which would
            // show as a pale rectangle around it.
            w.add_css_class('identify-window');
            LayerShell.init_for_window(w);
            LayerShell.set_namespace(w, 'theshell-identify');
            LayerShell.set_layer(w, LayerShell.Layer.OVERLAY);
            LayerShell.set_monitor(w, mon);
            const badge = new Gtk.Box({
                orientation: Gtk.Orientation.VERTICAL,
                spacing: 2,
                halign: Gtk.Align.CENTER,
                valign: Gtk.Align.CENTER,
            });
            badge.add_css_class('identify-badge');
            const num = new Gtk.Label({ label: `${screenNumber(working, conn)}` });
            num.add_css_class('identify-number');
            badge.append(num);
            const name = new Gtk.Label({ label: displayLabel(working[idx]) });
            name.add_css_class('identify-name');
            badge.append(name);
            w.set_child(badge);
            w.present();
            identifyWins.push(w);
        }
    };

    // Badges stay up for as long as the Displays page is open (the user asked to
    // see which screen is which WHILE arranging them, not for a 2.5s flash).
    // Re-shown whenever the state reloads so a hotplug/enable keeps them right.
    // Only while the Displays page is ACTUALLY on screen. The badges are separate
    // OVERLAY layer surfaces, so nothing about switching stack pages hides them on its
    // own: once built, the page kept them up for the entire life of the settings app,
    // and the user saw numbered badges floating over every screen while reading, say,
    // the Keyboard page (user report). `mapped` is the honest signal — Gtk.Stack unmaps
    // the children that are not the visible child, so this covers page switches, the
    // window being minimised, and the window closing, without the page needing to know
    // anything about the stack that hosts it.
    const pageOnScreen = () => !destroyed && root !== null && root.get_mapped();
    const refreshIdentify = () => {
        if (!canIdentify || !pageOnScreen()) return;
        showIdentify();
    };

    const modeRow = new Gtk.Box({ spacing: 6 });
    modeRow.append(new Gtk.Label({ label: 'Multiple displays', xalign: 0, hexpand: true }));
    let canIdentify = false;
    try {
        canIdentify = !!LayerShell && LayerShell.is_supported();
    } catch (e) {
        canIdentify = false;
    }
    const identifyBtn = new Gtk.Button({ label: 'Identify', visible: canIdentify });
    identifyBtn.connect('clicked', () => showIdentify());
    modeRow.append(identifyBtn);
    const joinBtn = new Gtk.ToggleButton({ label: 'Join' });
    const mirrorBtn = new Gtk.ToggleButton({ label: 'Mirror', group: joinBtn });
    const modeBtns = new Gtk.Box({ spacing: 0 });
    modeBtns.add_css_class('linked');
    modeBtns.add_css_class('settings-choice');
    modeBtns.append(joinBtn);
    modeBtns.append(mirrorBtn);
    modeRow.append(modeBtns);

    const canvas = new Gtk.DrawingArea({ content_height: 190, hexpand: true });
    canvas.add_css_class('frame');

    const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4 });
    const details = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8, margin_top: 6 });

    const applyRow = new Gtk.Box({ spacing: 8, margin_top: 6 });
    const applyBtn = new Gtk.Button({ label: 'Apply', sensitive: false });
    applyBtn.add_css_class('suggested-action');
    applyRow.append(applyBtn);
    const revertRow = new Gtk.Box({ spacing: 8, margin_top: 6, visible: false });
    const revertLabel = new Gtk.Label({ xalign: 0, hexpand: true });
    const keepBtn = new Gtk.Button({ label: 'Keep changes' });
    keepBtn.add_css_class('suggested-action');
    const revertBtn = new Gtk.Button({ label: 'Revert' });
    revertRow.append(revertLabel);
    revertRow.append(revertBtn);
    revertRow.append(keepBtn);

    content.append(modeRow);
    content.append(canvas);
    content.append(list);
    content.append(details);
    content.append(applyRow);
    content.append(revertRow);
    content.set_visible(false);

    const clearChildren = (widget) => {
        let child = widget.get_first_child();
        while (child) {
            const next = child.get_next_sibling();
            widget.remove(child);
            child = next;
        }
    };

    const markDirty = () => {
        dirty = true;
        applyBtn.set_sensitive(!readOnly);
        canvas.queue_draw();
    };

    // --- canvas drawing + dragging ---
    const canvasTransform = () => {
        const ext = enabledExtending();
        if (!ext.length) return { scale: 0.05, ox: 10, oy: 10 };
        const maxX = Math.max(...ext.map((o) => o.x + logicalSize(o).w));
        const maxY = Math.max(...ext.map((o) => o.y + logicalSize(o).h));
        const w = canvas.get_width() || 640;
        const h = canvas.get_height() || 190;
        const scale = Math.min((w - 40) / Math.max(maxX, 1), (h - 40) / Math.max(maxY, 1), 0.12);
        return { scale, ox: (w - maxX * scale) / 2, oy: (h - maxY * scale) / 2 };
    };
    canvas.set_draw_func((_area, cr) => {
        if (!working) return;
        const { scale, ox, oy } = canvasTransform();
        const drawRect = (o, dx, dy, dim_) => {
            const s = logicalSize(o);
            const x = ox + o.x * scale + dx;
            const y = oy + o.y * scale + dy;
            const w = s.w * scale;
            const h = s.h * scale;
            const sel = o.name === selectedName;
            cr.setSourceRGBA(...(sel ? [0.35, 0.55, 0.95, 1] : dim_ ? [0.28, 0.28, 0.3, 1] : [0.42, 0.42, 0.45, 1]));
            cr.rectangle(x, y, w, h);
            cr.fill();
            // Outline every tile: same-color fills MERGE visually when monitors
            // sit adjacent (or a stale profile overlaps them) — three displays
            // looked like one tile without this (triple-head first-hour report).
            cr.setSourceRGBA(0.09, 0.09, 0.11, 1);
            cr.setLineWidth(2);
            cr.rectangle(x + 1, y + 1, Math.max(w - 2, 1), Math.max(h - 2, 1));
            cr.stroke();
            cr.setSourceRGBA(0.95, 0.95, 0.95, 1);
            cr.moveTo(x + w / 2 - 5, y + h / 2 + 5);
            cr.setFontSize(15);
            cr.showText(`${screenNumber(working, o.name)}`);
        };
        working.forEach((o) => {
            if (!o.enabled || o.mirror_of) return;
            drawRect(o, 0, 0, false);
        });
        let cascade = 0;
        working.forEach((o) => {
            if (!o.enabled || !o.mirror_of) return;
            const src = working.find((s) => s.name === o.mirror_of);
            if (!src) return;
            cascade += 8;
            const saved = { x: o.x, y: o.y };
            o.x = src.x; o.y = src.y;
            drawRect(o, cascade, -cascade, true);
            o.x = saved.x; o.y = saved.y;
        });
    });
    const hitTest = (px, py) => {
        const { scale, ox, oy } = canvasTransform();
        for (const o of enabledExtending().slice().reverse()) {
            const s = logicalSize(o);
            const x = ox + o.x * scale, y = oy + o.y * scale;
            if (px >= x && px <= x + s.w * scale && py >= y && py <= y + s.h * scale) return o;
        }
        return null;
    };
    const drag = new Gtk.GestureDrag();
    drag.connect('drag-begin', (_g, sx, sy) => {
        const o = hitTest(sx, sy);
        dragging = o ? { o, startX: o.x, startY: o.y } : null;
        if (o && o.name !== selectedName) { selectedName = o.name; rebuildDetails(); }
        canvas.queue_draw();
    });
    drag.connect('drag-update', (_g, dx, dy) => {
        if (!dragging) return;
        const { scale } = canvasTransform();
        dragging.o.x = Math.round(dragging.startX + dx / scale);
        dragging.o.y = Math.round(dragging.startY + dy / scale);
        canvas.queue_draw();
    });
    drag.connect('drag-end', () => {
        if (!dragging) return;
        snapAndResolve(dragging.o);
        dragging = null;
        markDirty();
        rebuildDetails();
    });
    canvas.add_controller(drag);

    // --- list + details ---
    const rebuildList = () => {
        clearChildren(list);
        working.forEach((o) => {
            const rowBtn = new Gtk.Button();
            rowBtn.add_css_class('flat');
            const h = new Gtk.Box({ spacing: 10 });
            h.append(new Gtk.Label({ label: `${screenNumber(working, o.name)}`, width_chars: 2 }));
            const lbl = new Gtk.Label({ label: displayLabel(o), xalign: 0, hexpand: true });
            if (!o.enabled) lbl.add_css_class('dim-label');
            h.append(lbl);
            if (o.mirror_of) h.append(dim(`mirrors ${o.mirror_of}`));
            if (o.primary) h.append(dim('primary'));
            rowBtn.set_child(h);
            rowBtn.connect('clicked', () => {
                selectedName = o.name;
                rebuildDetails();
                canvas.queue_draw();
            });
            list.append(rowBtn);
        });
    };

    const choiceRow = (label, options, selectedIdx, onPick) => {
        const r = new Gtk.Box({ spacing: 6 });
        r.append(new Gtk.Label({ label, xalign: 0, width_chars: 12 }));
        const dd = Gtk.DropDown.new_from_strings(options);
        dd.set_selected(Math.max(0, selectedIdx));
        dd.connect('notify::selected', () => onPick(dd.get_selected()));
        r.append(dd);
        return r;
    };

    const rebuildDetails = () => {
        clearChildren(details);
        if (!working) return;
        const o = working.find((w) => w.name === selectedName) || working[0];
        if (!o) return;
        selectedName = o.name;
        details.append(heading(displayLabel(o)));

        if (readOnly) {
            details.append(dim('Nested session: display settings are managed by the host compositor.'));
            const m = o.mode;
            if (m) details.append(dim(`${m.width} × ${m.height} @ ${hz(m.refresh_mhz)}`));
            return;
        }

        const enRow = new Gtk.Box({ spacing: 6 });
        enRow.append(new Gtk.Label({ label: 'Enabled', xalign: 0, width_chars: 12 }));
        const sw = new Gtk.Switch({ active: o.enabled, valign: Gtk.Align.CENTER });
        sw.connect('notify::active', () => {
            if (!sw.get_active() && enabledExtending().length <= 1 && !o.mirror_of) {
                sw.set_active(true); // never disable the last real display
                return;
            }
            o.enabled = sw.get_active();
            // Disabling a mirror SOURCE must not leave dangling mirrors: the
            // Core rejects an apply where an enabled output mirrors a disabled
            // one, and the whole request would bounce.
            if (!o.enabled) {
                for (const other of working) {
                    if (other !== o && other.mirror_of === o.name) other.mirror_of = null;
                }
            }
            markDirty();
            rebuildList();
        });
        enRow.append(sw);
        details.append(enRow);

        // Mirror-of picker: any display can clone any EXTENDING display —
        // the "put my main monitor on the projector" control.
        const sources = working.filter((s) => s !== o && s.enabled && !s.mirror_of);
        const mirrorOpts = ['Extend (own area)', ...sources.map((s) => `Mirror ${displayLabel(s)}`)];
        const mirrorIdx = o.mirror_of ? sources.findIndex((s) => s.name === o.mirror_of) + 1 : 0;
        details.append(choiceRow('Behavior', mirrorOpts, mirrorIdx, (idx) => {
            const next = idx === 0 ? null : sources[idx - 1]?.name || null;
            if (next && enabledExtending().length <= 1) return; // last extender can't mirror
            o.mirror_of = next;
            if (next) o.primary = false;
            markDirty();
            rebuildList();
            rebuildDetails();
        }));

        const sizes = [];
        for (const m of o.modes) {
            if (!sizes.some((s) => s.width === m.width && s.height === m.height))
                sizes.push({ width: m.width, height: m.height });
        }
        sizes.sort((a, b) => b.width * b.height - a.width * a.height);
        const curSizeIdx = Math.max(0, sizes.findIndex((s) => o.mode && s.width === o.mode.width && s.height === o.mode.height));
        details.append(choiceRow('Resolution', sizes.map((s) => `${s.width} × ${s.height}`), curSizeIdx, (idx) => {
            const s = sizes[idx];
            if (!s) return;
            const rates = o.modes.filter((m) => m.width === s.width && m.height === s.height)
                .sort((a, b) => b.refresh_mhz - a.refresh_mhz);
            o.mode = { width: s.width, height: s.height, refresh_mhz: (rates.find((r) => r.preferred) || rates[0]).refresh_mhz };
            markDirty();
            rebuildDetails(); // refresh-rate options changed
        }));

        const rates = o.modes
            .filter((m) => o.mode && m.width === o.mode.width && m.height === o.mode.height)
            .sort((a, b) => b.refresh_mhz - a.refresh_mhz);
        const curRateIdx = Math.max(0, rates.findIndex((r) => o.mode && Math.abs(r.refresh_mhz - o.mode.refresh_mhz) <= 500));
        details.append(choiceRow('Refresh rate', rates.map((r) => hz(r.refresh_mhz)), curRateIdx, (idx) => {
            const r = rates[idx];
            if (!r) return;
            o.mode = { width: o.mode.width, height: o.mode.height, refresh_mhz: r.refresh_mhz };
            markDirty();
        }));

        const orientations = [
            ['normal', 'Landscape'],
            ['90', 'Portrait right'],
            ['270', 'Portrait left'],
            ['180', 'Landscape (flipped)'],
        ];
        const curOr = Math.max(0, orientations.findIndex(([v]) => v === o.orientation));
        details.append(choiceRow('Orientation', orientations.map(([, l]) => l), curOr, (idx) => {
            o.orientation = orientations[idx][0];
            markDirty();
        }));

        // GNOME's scale steps. Fractional values render natively for clients
        // that speak fractional-scale-v1; everything else integer-scales and
        // the compositor resamples.
        const scales = [1.0, 1.25, 1.5, 1.75, 2.0];
        const cur = o.scale > 0 ? o.scale : 1.0;
        // A hand-edited value (say 1.3) must show as itself, not silently as 100%.
        if (!scales.some((v) => Math.abs(v - cur) < 0.01)) {
            scales.push(cur);
            scales.sort((a, b) => a - b);
        }
        const curScale = Math.max(0, scales.findIndex((v) => Math.abs(v - cur) < 0.01));
        details.append(choiceRow('Scale', scales.map((v) => `${Math.round(v * 100)} %`), curScale, (idx) => {
            o.scale = scales[idx];
            markDirty();
        }));

        if (!o.mirror_of && o.enabled) {
            const pRow = new Gtk.Box({ spacing: 6 });
            pRow.append(new Gtk.Label({ label: 'Primary', xalign: 0, width_chars: 12 }));
            const pc = new Gtk.CheckButton({ active: o.primary });
            pc.connect('toggled', () => {
                if (pc.get_active()) {
                    for (const w of working) w.primary = false;
                    o.primary = true;
                } else {
                    o.primary = false;
                }
                markDirty();
                rebuildList();
            });
            pRow.append(pc);
            details.append(pRow);
        }
    };

    // --- mode toggle behaviour ---
    let syncingMode = false;
    const syncModeButtons = () => {
        syncingMode = true;
        (isMirrorMode() ? mirrorBtn : joinBtn).set_active(true);
        syncingMode = false;
    };
    joinBtn.connect('toggled', () => {
        if (syncingMode || !joinBtn.get_active() || !working) return;
        let x = 0;
        for (const o of working) {
            if (!o.enabled) continue;
            o.mirror_of = null;
            o.x = x;
            o.y = 0;
            x += logicalSize(o).w;
        }
        markDirty();
        rebuildList();
        rebuildDetails();
    });
    mirrorBtn.connect('toggled', () => {
        if (syncingMode || !mirrorBtn.get_active() || !working) return;
        const on = working.filter((o) => o.enabled);
        if (on.length < 2) { syncModeButtons(); return; }
        const source = on.find((o) => o.primary && !o.mirror_of) || on.find((o) => !o.mirror_of) || on[0];
        for (const o of on) o.mirror_of = o === source ? null : source.name;
        source.mirror_of = null;
        markDirty();
        rebuildList();
        rebuildDetails();
    });

    // --- bus plumbing ---
    const stopRevertTimer = () => {
        if (revertTimerId) GLib.source_remove(revertTimerId);
        revertTimerId = 0;
        revertRow.set_visible(false);
    };
    const applyRequest = (req, onDone) => {
        proxy.call('Apply', new GLib.Variant('(s)', [JSON.stringify(req)]), Gio.DBusCallFlags.NONE, -1, null, (p, res) => {
            try {
                const [result] = p.call_finish(res).deep_unpack();
                onDone(result);
            } catch (e) {
                onDone(`error: ${e.message}`);
            }
        });
    };
    // Keep/Revert delegate to the COMPOSITOR (Outputs1.Confirm / .Revert).
    const callSimple = (method, onDone) => {
        proxy.call(method, null, Gio.DBusCallFlags.NONE, -1, null, (p, res) => {
            try {
                const [result] = p.call_finish(res).deep_unpack();
                onDone(result);
            } catch (e) {
                onDone(`error: ${e.message}`);
            }
        });
    };
    // Hide the Keep/Revert row only when the call actually LANDED (ok, or the
    // benign "nothing to confirm/revert" after the watchdog already acted): a
    // transport error must keep the controls up — the Core watchdog is still
    // armed and would revert with no way for the user to retry.
    const settled = (result) => result === 'ok' || `${result}`.includes('nothing to');
    keepBtn.connect('clicked', () => {
        callSimple('Confirm', (result) => {
            if (settled(result)) stopRevertTimer();
            if (result !== 'ok') status.set_label(result);
        });
    });
    revertBtn.connect('clicked', () => {
        callSimple('Revert', (result) => {
            if (settled(result)) {
                stopRevertTimer();
                reload();
            } else {
                status.set_label(result);
            }
        });
    });
    const startRevertCountdown = () => {
        stopRevertTimer();
        let left = REVERT_SECONDS;
        revertLabel.set_label(`Keep these display settings? Reverting in ${left}s`);
        revertRow.set_visible(true);
        revertTimerId = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 1, () => {
            left -= 1;
            if (left <= 0) {
                revertTimerId = 0; // this source ends itself
                revertRow.set_visible(false);
                reload(); // the Core reverted on its own timeout
                return GLib.SOURCE_REMOVE;
            }
            revertLabel.set_label(`Keep these display settings? Reverting in ${left}s`);
            return GLib.SOURCE_CONTINUE;
        });
    };
    applyBtn.connect('clicked', () => {
        if (!proxy || !current || !working) return;
        applyRequest(buildRequest(working), (result) => {
            if (result === 'ok') {
                status.set_label('Applied.');
                startRevertCountdown();
                reload();
            } else {
                status.set_label(result);
            }
        });
    });

    function reload() {
        if (!proxy) return;
        proxy.call('GetState', null, Gio.DBusCallFlags.NONE, -1, null, (p, res) => {
            if (!p) return; // page torn down mid-flight
            try {
                const [json] = p.call_finish(res).deep_unpack();
                const st = JSON.parse(json);
                if (!st || !Array.isArray(st.outputs)) throw new Error('malformed state');
                current = st;
                readOnly = st.backend !== 'drm';
                working = toWorking(st);
                if (!working.some((o) => o.name === selectedName))
                    selectedName = working[0]?.name || null;
                content.set_visible(true);
                status.set_label(readOnly ?
                    'Nested session. View only.' :
                    'Drag displays to arrange them, then click Apply.');
                dirty = false;
                applyBtn.set_sensitive(false);
                rebuildList();
                rebuildDetails();
                syncModeButtons();
                canvas.queue_draw();
                // First state load: flash the badges so "which screen is
                // which" is answered the moment the panel opens.
                refreshIdentify();
            } catch (e) {
                status.set_label(`Could not read display state: ${e.message}`);
            }
        });
    }

    let destroyed = false;
    let signalId = 0;
    Gio.DBusProxy.new_for_bus(
        Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null,
        OUTPUTS_BUS[0], OUTPUTS_BUS[1], OUTPUTS_BUS[2], null,
        (_src, res) => {
            try {
                if (destroyed) return;
                proxy = Gio.DBusProxy.new_for_bus_finish(res);
                signalId = proxy.connect('g-signal', (_p, _sender, signal) => {
                    // Hotplug etc. — refresh unless the user is mid-drag, mid-
                    // countdown, or has UNSAVED EDITS (a reload would silently
                    // discard them; they'll see fresh state after Apply/Revert).
                    if (signal === 'Changed' && !dragging && !revertTimerId && !dirty) reload();
                    else if (signal === 'Changed' && dirty) status.set_label('Displays changed. Apply your edits, or close and reopen Settings to refresh.');
                });
                reload();
            } catch (e) {
                status.set_label(`Display service unavailable: ${e.message}`);
            }
        });

    const scroller = new Gtk.ScrolledWindow({ hexpand: true, vexpand: true });
    scroller.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    // Same width rule as every other page (widgets.js page()).
    scroller.set_child(clamp(box, PAGE_MAX_WIDTH + 64));
    root = scroller;
    // Badges follow the page on and off screen.
    scroller.connect('map', () => refreshIdentify());
    scroller.connect('unmap', () => hideIdentify());
    // Page teardown: stop the countdown and detach the hotplug handler so no
    // callback touches disposed widgets.
    // The settings stack keeps every page MOUNTED and just swaps which is visible, so
    // `destroy` does not fire on navigation — and the badges are separate layer-shell
    // windows, so they stayed lit on every monitor while the user was three pages away
    // reading about sound. Take them down on the way out and put them back on the way
    // in, without forgetting whether they were asked for.
    scroller.connect('unmap', () => {
        const wanted = identifyWanted;
        hideIdentify();
        identifyWanted = wanted;
    });
    scroller.connect('map', () => {
        if (identifyWanted && !destroyed) showIdentify();
    });
    scroller.connect('destroy', () => {
        destroyed = true;
        identifyWanted = false;
        stopRevertTimer();
        hideIdentify(); // badges are separate windows; don't let them outlive the page
        if (proxy && signalId) proxy.disconnect(signalId);
        proxy = null;
    });
    return scroller;
}

export default {
    id: 'displays',
    title: 'Displays',
    icon: 'video-display-symbolic',
    group: 'Display & shell',
    keywords: ['monitor', 'screen', 'resolution', 'refresh', 'rotate', 'mirror', 'projector', 'layout'],
    sections: [
        { title: 'Resolution', keywords: ['mode', 'size'] },
        { title: 'Refresh rate', keywords: ['hz', 'hertz'] },
        { title: 'Orientation', keywords: ['rotate', 'portrait', 'landscape'] },
        { title: 'Mirror displays', keywords: ['clone', 'projector', 'duplicate'] },
        { title: 'Primary display', keywords: [] },
        { title: 'Arrange displays', keywords: ['layout', 'position', 'drag'] },
        { title: 'Enable or disable a display', keywords: ['off', 'turn off'] },
    ],
    build: buildPanel,
};
