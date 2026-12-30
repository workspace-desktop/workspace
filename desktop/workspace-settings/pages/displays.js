// Displays: screen layout, modes, orientation, mirroring. Talks to the Core's
// org.workspacedesktop.Outputs1 (GetState/Apply/Confirm/Revert/Changed). The page keeps
// two models: `current` (the compositor's last-reported state) and `working`
// (the user's edits). Apply sends `working` with confirm:true; the Core holds
// the previous config and runs its own 30 s revert watchdog, so a closed
// settings app can never strand a broken layout. A window over Settings asks for the
// answer: the page can be too short to show it after a change of the scale.
//
// Rows are built once and updated in place so GTK does not re-run initial CSS
// transitions on every screen pick.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Cairo from 'cairo';

// Identify badges are OVERLAY layer surfaces. Optional: without gtk4-layer-shell
// the import fails and the Identify row hides itself.
let LayerShell = null;
try {
    ({ default: LayerShell } = await import('gi://Gtk4LayerShell'));
} catch (e) {
    LayerShell = null;
}

import { page, group, row, dim, segmentedControl, shellConfig, setRowVisible, addRow, clearCard } from '../lib/widgets.js';
import { DEFAULT_ACCENT } from '../../workspace-theme/accent.js';
import { screenNumber } from '../../workspace-theme/screen-numbers.js';
import { askToKeep } from '../lib/trial.js';
import { nightLightGroup } from './night-light.js';

const OUTPUTS_BUS = ['org.workspacedesktop.Core', '/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1'];
// How long Identify keeps the badges up.
const IDENTIFY_SECONDS = 5;
// Gap between a badge and the corner of its screen, in logical px.
const BADGE_MARGIN = 24;

const ORIENTATIONS = [
    ['normal', 'Landscape'],
    ['90', 'Portrait right'],
    ['270', 'Portrait left'],
    ['180', 'Landscape (flipped)'],
];
// GNOME's scale steps. Fractional values render natively for clients that
// speak fractional-scale-v1; everything else integer-scales and the
// compositor resamples.
const SCALES = [1.0, 1.25, 1.5, 1.75, 2.0];

// --- model helpers (pure, exported for tests) ------------------------------------

/**
 * Logical size: mode / scale, rotated. Positions live in logical space. Rounded up, as in
 * the Core: a screen that starts one pixel early would share that pixel with this one.
 */
export function logicalSize(o) {
    const m = o.mode || { width: 1920, height: 1080 };
    const portrait = o.orientation === '90' || o.orientation === '270' ||
        o.orientation === 'flipped-90' || o.orientation === 'flipped-270';
    const sc = o.scale > 0 ? o.scale : 1.0;
    const w = Math.ceil((portrait ? m.height : m.width) / sc);
    const h = Math.ceil((portrait ? m.width : m.height) / sc);
    return { w, h };
}

/** GetState payload to editable copies. */
export function toWorking(st) {
    return st.outputs.map((o) => ({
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
}

const inches = (o) => {
    if (!o.mm_width || !o.mm_height) return '';
    return ` ${Math.round(Math.hypot(o.mm_width, o.mm_height) / 25.4)}"`;
};
const displayLabel = (o) => `${o.make === 'unknown' ? '' : `${o.make} `}${o.model}${inches(o)}`;
export const hz = (mhz) => {
    const v = mhz / 1000;
    return Number.isInteger(v) ? `${v} Hz` : `${v.toFixed(2)} Hz`;
};

const enabledExtending = (working) => working.filter((o) => o.enabled && !o.mirror_of);

/** Every enabled screen but one mirrors that one. */
export function isMirrorMode(working) {
    const on = working.filter((o) => o.enabled);
    const sources = on.filter((o) => !o.mirror_of);
    return on.length > 1 && sources.length === 1 &&
        on.every((o) => o === sources[0] || o.mirror_of === sources[0].name);
}

/** Join: no mirrors, every enabled screen in one row, left to right. */
export function joinAll(working) {
    let x = 0;
    for (const o of working) {
        if (!o.enabled) continue;
        o.mirror_of = null;
        o.x = x;
        o.y = 0;
        x += logicalSize(o).w;
    }
}

/** Mirror: every enabled screen shows the primary (or the first). False if fewer than two are on. */
export function mirrorAll(working) {
    const on = working.filter((o) => o.enabled);
    if (on.length < 2) return false;
    const source = on.find((o) => o.primary && !o.mirror_of) || on.find((o) => !o.mirror_of) || on[0];
    // A screen that is off must not come back as the copy of a copy.
    for (const o of working) o.mirror_of = o === source || !o.enabled ? null : source.name;
    return true;
}

// How much of an edge two screens share at least, so that the pointer gets across.
const EDGE = 64; // logical px

/** The place nearest to where `o` is that touches one of `placed` and overlaps none. */
function nearestPlace(o, placed) {
    const { w, h } = logicalSize(o);
    const rects = placed.map((p) => ({ x: p.x, y: p.y, ...logicalSize(p) }));
    const shared = (a, aLen, b, bLen) => Math.min(a + aLen, b + bLen) - Math.max(a, b);
    const fits = (x, y) => {
        const all = rects.map((r) => [shared(x, w, r.x, r.w), shared(y, h, r.y, r.h)]);
        return all.every(([i, j]) => i <= 0 || j <= 0)
            && all.some(([i, j]) => (i === 0 && j >= EDGE) || (j === 0 && i >= EDGE));
    };
    const xs = [o.x, ...rects.flatMap((r) => [r.x - w, r.x - w + EDGE, r.x + r.w - EDGE, r.x + r.w])];
    const ys = [o.y, ...rects.flatMap((r) => [r.y - h, r.y - h + EDGE, r.y + r.h - EDGE, r.y + r.h])];
    let best = null;
    for (const x of xs) {
        for (const y of ys) {
            const far = Math.hypot(x - o.x, y - o.y);
            if ((!best || far < best.far) && fits(x, y)) best = { x, y, far };
        }
    }
    return best;
}

/**
 * Put the screens side by side: each touches another, none overlap, and each moves as
 * little as it can. `fixed` (the primary if not given) stays, `last` takes what is left.
 * Then the layout's corner goes to (0,0).
 */
export function settle(working, { fixed = null, last = null } = {}) {
    const on = enabledExtending(working);
    const todo = on.filter((o) => o !== last);
    fixed ??= todo.find((o) => o.primary) ?? todo[0] ?? last;
    if (!fixed) return;
    const placed = [fixed];
    const put = (o, at) => {
        o.x = at.x;
        o.y = at.y;
        placed.push(o);
    };
    let rest = todo.filter((o) => o !== fixed);
    while (rest.length) {
        const [o, at] = rest.map((r) => [r, nearestPlace(r, placed)]).reduce((a, b) => (b[1].far < a[1].far ? b : a));
        put(o, at);
        rest = rest.filter((r) => r !== o);
    }
    if (last && last !== fixed) put(last, nearestPlace(last, placed));
    const minX = Math.min(...on.map((o) => o.x));
    const minY = Math.min(...on.map((o) => o.y));
    for (const o of on) { o.x -= minX; o.y -= minY; }
}

/** `o` had the size `before`. The screens right of it and below it move along. */
export function followSize(working, o, before) {
    if (!enabledExtending(working).includes(o)) return;
    const now = logicalSize(o);
    for (const other of enabledExtending(working)) {
        if (other.x >= o.x + before.w) other.x += now.w - before.w;
        if (other.y >= o.y + before.h) other.y += now.h - before.h;
    }
    settle(working, { fixed: o });
}

/** `o` has its own area again. When another screen is there by now, it goes to the right end. */
export function joinIn(working, o) {
    const right = (s) => s.x + logicalSize(s).w;
    const bottom = (s) => s.y + logicalSize(s).h;
    const others = enabledExtending(working).filter((s) => s !== o);
    settle(others);
    if (others.some((s) => o.x < right(s) && s.x < right(o) && o.y < bottom(s) && s.y < bottom(o))) {
        const end = others.reduce((a, b) => (right(b) > right(a) ? b : a));
        o.x = right(end);
        o.y = end.y;
    }
    settle(working, { last: o });
}

/** Snap a dragged screen's edges to its neighbours, then put it beside them. */
export function snapAndResolve(working, moved) {
    const others = enabledExtending(working).filter((o) => o !== moved);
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
    settle(working, { last: moved });
}

/** Distinct resolutions, largest first. */
function sizesFor(o) {
    const sizes = [];
    for (const m of o.modes) {
        if (!sizes.some((s) => s.width === m.width && s.height === m.height))
            sizes.push({ width: m.width, height: m.height });
    }
    sizes.sort((a, b) => b.width * b.height - a.width * a.height);
    return sizes;
}

/** Refresh rates at the current resolution, fastest first. */
export function ratesFor(o) {
    return o.modes
        .filter((m) => o.mode && m.width === o.mode.width && m.height === o.mode.height)
        .sort((a, b) => b.refresh_mhz - a.refresh_mhz);
}

/**
 * The index of `mode`'s refresh rate in `rates`: the exact rate, else the nearest
 * within 0.5 Hz. A screen at 59.94 Hz that also offers 60 Hz must show 59.94, or
 * picking 60 would change nothing. -1 when none is close.
 */
export function rateIndex(rates, mode) {
    if (!mode) return -1;
    const exact = rates.findIndex((r) => r.refresh_mhz === mode.refresh_mhz);
    if (exact >= 0) return exact;
    let best = -1;
    rates.forEach((r, i) => {
        const d = Math.abs(r.refresh_mhz - mode.refresh_mhz);
        if (d <= 500 && (best < 0 || d < Math.abs(rates[best].refresh_mhz - mode.refresh_mhz))) best = i;
    });
    return best;
}

/** The scale steps, plus a hand-edited value (say 1.3) so it shows as itself and not as 100 %. */
export function scalesFor(o) {
    const cur = o.scale > 0 ? o.scale : 1.0;
    const scales = SCALES.slice();
    if (!scales.some((v) => Math.abs(v - cur) < 0.01)) {
        scales.push(cur);
        scales.sort((a, b) => a - b);
    }
    return scales;
}

const accentHex = () => {
    const a = shellConfig()?.accent;
    return typeof a === 'string' && /^#[0-9a-fA-F]{6}$/.test(a) ? a : DEFAULT_ACCENT;
};
const hexRgb = (hex) => [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255);

// --- identify badges ---------------------------------------------------------------

// gtk4-layer-shell must load before libwayland to make layer surfaces
// (run-settings.sh preloads it). Imported later, as above, it only warns, and a
// badge would come up as an ordinary window that the Core tiles next to Settings.
function layerShellUsable() {
    if (!LayerShell) return false;
    if (!(GLib.getenv('LD_PRELOAD') || '').includes('libgtk4-layer-shell')) return false;
    try {
        return LayerShell.is_supported();
    } catch (e) {
        return false;
    }
}

/**
 * A number badge in the top left corner of every screen, like GNOME's. Shown for
 * IDENTIFY_SECONDS, then hidden. The badge takes no keyboard and no pointer, so a
 * click on it lands on the window below.
 *
 * One window per connector, kept hidden between presses: a resident GTK process
 * that creates and destroys GL windows per use leaks under llvmpipe.
 */
function identifyBadges() {
    const wins = new Map(); // connector -> { win, num, name }
    let timer = 0;

    const makeWindow = () => {
        // Undecorated: a decorated GTK window resets its input region to its
        // border on every resize, which would undo the empty one set below.
        const win = new Gtk.Window({ decorated: false });
        win.add_css_class('identify-window');
        LayerShell.init_for_window(win);
        LayerShell.set_namespace(win, 'workspace-identify');
        LayerShell.set_layer(win, LayerShell.Layer.OVERLAY);
        LayerShell.set_keyboard_mode(win, LayerShell.KeyboardMode.NONE);
        LayerShell.set_anchor(win, LayerShell.Edge.TOP, true);
        LayerShell.set_anchor(win, LayerShell.Edge.LEFT, true);
        LayerShell.set_margin(win, LayerShell.Edge.TOP, BADGE_MARGIN);
        LayerShell.set_margin(win, LayerShell.Edge.LEFT, BADGE_MARGIN);
        // Zero: placed inside the area the bars leave free, so it never sits under one.
        LayerShell.set_exclusive_zone(win, 0);
        win.connect('realize', () => {
            const surface = win.get_surface();
            if (!surface) return;
            const passThrough = () => surface.set_input_region(new Cairo.Region());
            passThrough();
            surface.connect_after('layout', passThrough);
        });
        const badge = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        badge.add_css_class('identify-badge');
        const num = new Gtk.Label();
        num.add_css_class('identify-number');
        badge.append(num);
        const name = new Gtk.Label({ ellipsize: 3 /* END */, max_width_chars: 28 });
        name.add_css_class('identify-name');
        badge.append(name);
        win.set_child(badge);
        return { win, num, name };
    };

    const hide = () => {
        if (timer) { GLib.source_remove(timer); timer = 0; }
        for (const b of wins.values()) b.win.set_visible(false);
    };

    /** Put the badges up for `outputs` (the working list) and restart the timer. */
    const show = (outputs) => {
        if (timer) { GLib.source_remove(timer); timer = 0; }
        const mons = Gdk.Display.get_default()?.get_monitors?.();
        if (!mons) return;
        const seen = new Set();
        for (let i = 0; i < mons.get_n_items(); i++) {
            const mon = mons.get_item(i);
            const conn = mon?.get_connector?.();
            const o = outputs.find((x) => x.name === conn);
            if (!o) continue;
            seen.add(conn);
            try {
                let b = wins.get(conn);
                if (!b) { b = makeWindow(); wins.set(conn, b); }
                b.num.set_label(`${screenNumber(outputs, conn)}`);
                b.name.set_label(displayLabel(o));
                // GDK makes a new GdkMonitor when a screen comes back: rebind every time.
                LayerShell.set_monitor(b.win, mon);
                b.win.present();
            } catch (e) {
                logError(e, `workspace-settings: no identify badge on ${conn}`);
            }
        }
        // A screen that is gone takes its badge with it.
        for (const [conn, b] of wins) {
            if (seen.has(conn)) continue;
            wins.delete(conn);
            try { b.win.destroy(); } catch (e) { /* already gone with its monitor */ }
        }
        timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, IDENTIFY_SECONDS, () => {
            timer = 0;
            hide();
            return GLib.SOURCE_REMOVE;
        });
    };

    const destroy = () => {
        hide();
        for (const b of wins.values()) {
            try { b.win.destroy(); } catch (e) { /* already gone */ }
        }
        wins.clear();
    };

    return { show, hide, destroy, showing: () => timer !== 0 };
}

// --- page ------------------------------------------------------------------------

// A drop-down whose options can change without replacing the widget. `onPick`
// runs only for the user's picks, never for set().
function dropDown(onPick) {
    const dd = new Gtk.DropDown({ model: Gtk.StringList.new([]), valign: Gtk.Align.CENTER });
    let syncing = false;
    let key = null;
    dd.connect('notify::selected', () => {
        if (!syncing) onPick(dd.get_selected());
    });
    const set = (strings, idx) => {
        syncing = true;
        try {
            const k = strings.join('\n');
            if (k !== key) {
                key = k;
                dd.set_model(Gtk.StringList.new(strings));
            }
            if (dd.get_selected() !== Math.max(0, idx)) dd.set_selected(Math.max(0, idx));
        } finally {
            syncing = false;
        }
    };
    return { widget: dd, set };
}

// A switch whose `set()` never reaches `onToggle`.
function guardedSwitch(onToggle) {
    const sw = new Gtk.Switch({ valign: Gtk.Align.CENTER });
    let syncing = false;
    sw.connect('notify::active', () => {
        if (!syncing) onToggle(sw.get_active());
    });
    const set = (active) => {
        if (sw.get_active() === active) return;
        syncing = true;
        try { sw.set_active(active); } finally { syncing = false; }
    };
    return { widget: sw, set };
}

function buildPanel(ctx) {
    const { widget: scroller, box } = page('Displays');
    const status = dim('Connecting to the compositor…');
    box.append(status);

    let proxy = null;
    let current = null; // last GetState payload (parsed)
    let working = null; // editable copies of current.outputs
    let selectedName = null;
    let readOnly = false; // nested (winit) backend: view, no Apply
    let question = null; // the window that asks to keep an applied change
    let dragging = null;
    let dirty = false; // unsaved edits: a Changed-signal reload must not eat them
    let destroyed = false;
    let signalId = 0;
    let accent = hexRgb(accentHex());

    const selected = () => working?.find((w) => w.name === selectedName) || working?.[0] || null;

    const content = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14, visible: false });
    box.append(content);

    // --- Arrangement card: canvas, Join / Mirror, Identify -----------------------
    const canvas = new Gtk.DrawingArea({ content_height: 230, hexpand: true });
    canvas.add_css_class('displays-canvas');
    const canvasBox = new Gtk.Box({ margin_top: 12, margin_bottom: 12, margin_start: 12, margin_end: 12 });
    canvasBox.append(canvas);

    const modeRow = row('Multiple displays',
        'Join spreads the desktop across your screens. Mirror shows the same picture on all of them.');
    const modeControl = segmentedControl(
        [{ label: 'Join', value: 'join' }, { label: 'Mirror', value: 'mirror' }],
        { labelWidget: modeRow._title, onSelect: (value) => pickMode(value) });
    modeRow.append(modeControl.widget);

    const canIdentify = layerShellUsable();
    const badges = canIdentify ? identifyBadges() : null;
    const identifyBtn = new Gtk.Button({ label: 'Identify' });
    identifyBtn.connect('clicked', () => {
        if (badges && working) badges.show(working);
    });
    const identifyRow = row('Identify screens',
        `Show each screen's number on that screen for ${IDENTIFY_SECONDS} seconds.`, identifyBtn);

    const arrangeGroup = group('Arrangement', [canvasBox, modeRow, identifyRow]);
    content.append(arrangeGroup);
    setRowVisible(identifyRow, canIdentify);

    // --- Screens card: one row per screen, click to select ---------------------
    const screensGroup = group('Screens');
    const screensCard = screensGroup._card;
    screensCard.set_overflow(Gtk.Overflow.HIDDEN); // row hover follows the rounded corners
    content.append(screensGroup);
    let screenRows = new Map(); // name -> { btn, chip, title, sub, check }
    let screenRowKey = null;

    // --- Selected screen card ---------------------------------------------------
    const enabledSw = guardedSwitch((on) => setEnabled(on));
    const enabledRow = row('Enabled', null, enabledSw.widget);
    const behaviorDd = dropDown((idx) => pickBehavior(idx));
    const behaviorRow = row('Behavior', null, behaviorDd.widget);
    const resolutionDd = dropDown((idx) => pickResolution(idx));
    const resolutionRow = row('Resolution', null, resolutionDd.widget);
    const rateDd = dropDown((idx) => pickRate(idx));
    const rateRow = row('Refresh rate', null, rateDd.widget);
    const orientDd = dropDown((idx) => pickOrientation(idx));
    const orientRow = row('Orientation', null, orientDd.widget);
    const scaleDd = dropDown((idx) => pickScale(idx));
    const scaleRow = row('Scale', null, scaleDd.widget);
    const primarySw = guardedSwitch((on) => setPrimary(on));
    const primaryRow = row('Primary display', 'Bars set to the primary display appear on this screen.', primarySw.widget);
    const detailGroup = group(' ', [enabledRow, behaviorRow, resolutionRow, rateRow, orientRow, scaleRow, primaryRow]);
    const detailTitle = detailGroup.get_first_child(); // group()'s title label
    content.append(detailGroup);

    // --- Apply --------------------------------------------------------------------
    const applyBox = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END, margin_top: 4 });
    const applyBtn = new Gtk.Button({ label: 'Apply', sensitive: false });
    applyBtn.add_css_class('suggested-action');
    applyBox.append(applyBtn);
    content.append(applyBox);

    // --- Night light: needs no screen list, so it shows from the start ---------
    const nightCard = nightLightGroup((fn) => ctx?.onTeardown?.(fn), (text) => ctx?.oops?.(text));
    box.append(nightCard);

    const markDirty = () => {
        dirty = true;
        applyBtn.set_sensitive(!readOnly);
        canvas.queue_draw();
    };

    // --- in-place sync of every row from `working` --------------------------------
    const screenSubtitle = (o) => {
        if (!o.enabled) return 'Off';
        const parts = [];
        if (o.mode) parts.push(`${o.mode.width} × ${o.mode.height}, ${hz(o.mode.refresh_mhz)}`);
        if (o.mirror_of) parts.push(`mirrors screen ${screenNumber(working, o.mirror_of)}`);
        if (o.primary) parts.push('primary');
        return parts.join(', ');
    };

    const buildScreenRows = () => {
        clearCard(screensCard);
        screenRows = new Map();
        for (const o of working) {
            const name = o.name;
            const btn = new Gtk.Button();
            btn.add_css_class('flat');
            btn.add_css_class('displays-screen-row');
            const h = new Gtk.Box({ spacing: 12 });
            const chip = new Gtk.Label({ valign: Gtk.Align.CENTER });
            chip.add_css_class('displays-chip');
            h.append(chip);
            const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true, valign: Gtk.Align.CENTER });
            const title = new Gtk.Label({ xalign: 0, ellipsize: 3 /* END */ });
            v.append(title);
            const sub = new Gtk.Label({ xalign: 0, ellipsize: 3 /* END */ });
            sub.add_css_class('dim-label');
            sub.add_css_class('settings-row-subtitle');
            v.append(sub);
            h.append(v);
            const check = Gtk.Image.new_from_icon_name('object-select-symbolic');
            check.add_css_class('displays-check');
            h.append(check);
            btn.set_child(h);
            btn.connect('clicked', () => select(name));
            addRow(screensCard, btn);
            screenRows.set(name, { btn, chip, title, sub, check });
        }
    };

    const syncList = () => {
        // New rows only when the set of screens changes (a hotplug), never on a click.
        const key = working.map((o) => o.name).join('\n');
        if (key !== screenRowKey) {
            screenRowKey = key;
            buildScreenRows();
        }
        for (const o of working) {
            const r = screenRows.get(o.name);
            if (!r) continue;
            const isSel = o.name === selectedName;
            r.chip.set_label(`${screenNumber(working, o.name)}`);
            r.title.set_label(displayLabel(o));
            r.sub.set_label(screenSubtitle(o));
            r.check.set_opacity(isSel ? 1 : 0);
            if (isSel) r.btn.add_css_class('selected');
            else r.btn.remove_css_class('selected');
            if (o.enabled) r.title.remove_css_class('dim-label');
            else r.title.add_css_class('dim-label');
        }
    };

    const syncDetails = () => {
        const o = selected();
        if (!o) return;
        selectedName = o.name;
        detailTitle.set_label(`${screenNumber(working, o.name)}. ${displayLabel(o)}`);

        enabledSw.set(o.enabled);
        enabledSw.widget.set_sensitive(!readOnly);

        const sources = working.filter((s) => s !== o && s.enabled && !s.mirror_of);
        behaviorDd.set(['Own area', ...sources.map((s) => `Mirror screen ${screenNumber(working, s.name)}`)],
            o.mirror_of ? sources.findIndex((s) => s.name === o.mirror_of) + 1 : 0);
        behaviorDd.widget.set_sensitive(!readOnly && sources.length > 0);
        behaviorDd.sources = sources;

        const sizes = sizesFor(o);
        resolutionDd.set(sizes.map((s) => `${s.width} × ${s.height}`),
            sizes.findIndex((s) => o.mode && s.width === o.mode.width && s.height === o.mode.height));
        resolutionDd.sizes = sizes;

        const rates = ratesFor(o);
        rateDd.set(rates.map((r) => hz(r.refresh_mhz)), rateIndex(rates, o.mode));
        rateDd.rates = rates;

        orientDd.set(ORIENTATIONS.map(([, l]) => l), ORIENTATIONS.findIndex(([v]) => v === o.orientation));

        const scales = scalesFor(o);
        const cur = o.scale > 0 ? o.scale : 1.0;
        scaleDd.set(scales.map((v) => `${Math.round(v * 100)} %`), scales.findIndex((v) => Math.abs(v - cur) < 0.01));
        scaleDd.scales = scales;

        for (const dd of [resolutionDd, rateDd, orientDd, scaleDd]) dd.widget.set_sensitive(!readOnly && o.enabled);

        // Turning primary OFF would leave no primary, which the Core reads as
        // "keep the old one": pick another screen to move it instead.
        primarySw.set(o.primary);
        primarySw.widget.set_sensitive(!readOnly && !o.primary);
        primaryRow._subtitle.set_label(o.primary
            ? 'Bars set to the primary display appear on this screen. Turn this on for another screen to move them.'
            : 'Bars set to the primary display appear on this screen.');
        setRowVisible(primaryRow, o.enabled && !o.mirror_of);
    };

    const syncMode = () => {
        modeControl.setValue(isMirrorMode(working) ? 'mirror' : 'join');
        modeControl.setSensitive(!readOnly && working.filter((o) => o.enabled).length > 1);
    };

    const syncAll = () => {
        syncList();
        syncDetails();
        syncMode();
        canvas.queue_draw();
    };

    const select = (name) => {
        if (name === selectedName) return;
        selectedName = name;
        syncList();
        syncDetails();
        canvas.queue_draw();
    };

    // --- edits --------------------------------------------------------------------
    function setEnabled(on) {
        const o = selected();
        if (!o) return;
        if (!on && enabledExtending(working).length <= 1 && !o.mirror_of) {
            enabledSw.set(true); // never disable the last real display
            return;
        }
        o.enabled = on;
        // Disabling a mirror SOURCE must not leave dangling mirrors: the Core
        // rejects an apply where an enabled output mirrors a disabled one, and
        // the whole request would bounce.
        if (!o.enabled) {
            for (const other of working) {
                if (other !== o && other.mirror_of === o.name) other.mirror_of = null;
            }
        } else if (o.mirror_of && !enabledExtending(working).some((s) => s.name === o.mirror_of)) {
            // What it copied before is off or a copy itself by now.
            o.mirror_of = null;
        }
        if (o.enabled && !o.mirror_of) joinIn(working, o);
        else settle(working);
        markDirty();
        syncAll();
    }

    function pickBehavior(idx) {
        const o = selected();
        if (!o) return;
        const next = idx === 0 ? null : behaviorDd.sources?.[idx - 1]?.name || null;
        if (next && o.enabled && enabledExtending(working).length <= 1 && !o.mirror_of) {
            syncDetails(); // the last extending screen can't mirror
            return;
        }
        o.mirror_of = next;
        if (next) o.primary = false;
        if (o.enabled && !next) joinIn(working, o);
        else settle(working);
        markDirty();
        syncAll();
    }

    function pickResolution(idx) {
        const o = selected();
        const s = resolutionDd.sizes?.[idx];
        if (!o || !s) return;
        const rates = o.modes.filter((m) => m.width === s.width && m.height === s.height)
            .sort((a, b) => b.refresh_mhz - a.refresh_mhz);
        const before = logicalSize(o);
        o.mode = { width: s.width, height: s.height, refresh_mhz: (rates.find((r) => r.preferred) || rates[0]).refresh_mhz };
        followSize(working, o, before);
        markDirty();
        syncList();
        syncDetails(); // the refresh rates follow the resolution
    }

    function pickRate(idx) {
        const o = selected();
        const r = rateDd.rates?.[idx];
        if (!o || !r || !o.mode) return;
        o.mode = { width: o.mode.width, height: o.mode.height, refresh_mhz: r.refresh_mhz };
        markDirty();
        syncList();
    }

    function pickOrientation(idx) {
        const o = selected();
        if (!o || !ORIENTATIONS[idx]) return;
        const before = logicalSize(o);
        o.orientation = ORIENTATIONS[idx][0];
        followSize(working, o, before);
        markDirty();
    }

    function pickScale(idx) {
        const o = selected();
        const v = scaleDd.scales?.[idx];
        if (!o || !v) return;
        const before = logicalSize(o);
        o.scale = v;
        followSize(working, o, before);
        markDirty();
    }

    function setPrimary(on) {
        const o = selected();
        if (!o || !on) return;
        for (const w of working) w.primary = false;
        o.primary = true;
        markDirty();
        syncList();
        syncDetails();
    }

    function pickMode(value) {
        if (!working) return;
        if (value === 'join') {
            joinAll(working);
        } else if (!mirrorAll(working)) {
            syncMode();
            return;
        }
        markDirty();
        syncAll();
    }

    // --- canvas drawing + dragging --------------------------------------------------
    const canvasTransform = () => {
        const ext = enabledExtending(working);
        if (!ext.length) return { scale: 0.05, ox: 10, oy: 10 };
        const maxX = Math.max(...ext.map((o) => o.x + logicalSize(o).w));
        const maxY = Math.max(...ext.map((o) => o.y + logicalSize(o).h));
        const w = canvas.get_width() || 640;
        const h = canvas.get_height() || 230;
        const scale = Math.min((w - 32) / Math.max(maxX, 1), (h - 32) / Math.max(maxY, 1), 0.12);
        return { scale, ox: (w - maxX * scale) / 2, oy: (h - maxY * scale) / 2 };
    };
    const roundedRect = (cr, x, y, w, h, r) => {
        const rr = Math.min(r, w / 2, h / 2);
        cr.newSubPath();
        cr.arc(x + w - rr, y + rr, rr, -Math.PI / 2, 0);
        cr.arc(x + w - rr, y + h - rr, rr, 0, Math.PI / 2);
        cr.arc(x + rr, y + h - rr, rr, Math.PI / 2, Math.PI);
        cr.arc(x + rr, y + rr, rr, Math.PI, 1.5 * Math.PI);
        cr.closePath();
    };
    canvas.set_draw_func((area, cr) => {
        if (!working) return;
        const fg = area.get_color();
        const fgRgb = [fg.red, fg.green, fg.blue];
        const { scale, ox, oy } = canvasTransform();
        const drawTile = (o, dx, dy, mirror, extra = '') => {
            const s = logicalSize(o);
            const x = ox + o.x * scale + dx + 2;
            const y = oy + o.y * scale + dy + 2;
            const w = Math.max(s.w * scale - 4, 4);
            const h = Math.max(s.h * scale - 4, 4);
            const sel = o.name === selectedName;
            roundedRect(cr, x, y, w, h, 8);
            if (sel) cr.setSourceRGBA(...accent, mirror ? 0.55 : 1);
            else if (mirror) cr.setSourceRGBA(0.12, 0.12, 0.14, 1);
            else cr.setSourceRGBA(...fgRgb, 0.16);
            cr.fillPreserve();
            // Outline every tile: adjacent tiles of one colour merged into one
            // shape without it (triple-head first-hour report).
            cr.setSourceRGBA(...(sel ? [1, 1, 1] : fgRgb), sel ? 0.35 : 0.28);
            cr.setLineWidth(1.5);
            if (mirror) cr.setDash([4, 3], 0);
            cr.stroke();
            cr.setDash([], 0);
            // A mirror sits behind its source with only its edge showing: no text.
            if (mirror) return;

            const text = sel ? [1, 1, 1] : fgRgb;
            const lines = [`${o.model || ''}`, extra].filter((l) => l);
            const numStr = `${screenNumber(working, o.name)}`;
            const numSize = Math.min(22, Math.max(12, h / 4));
            cr.selectFontFace('Sans', Cairo.FontSlant.NORMAL, Cairo.FontWeight.BOLD);
            cr.setFontSize(numSize);
            const ne = cr.textExtents(numStr);
            cr.selectFontFace('Sans', Cairo.FontSlant.NORMAL, Cairo.FontWeight.NORMAL);
            cr.setFontSize(10.5);
            // Only the lines that fit, in order, while the tile has room for them.
            const shown = [];
            for (const l of lines) {
                const e = cr.textExtents(l);
                if (e.width + 12 >= w || ne.height + 16 * (shown.length + 1) + 12 > h) break;
                shown.push({ l, e });
            }
            const top = y + (h - (ne.height + 16 * shown.length)) / 2;
            cr.selectFontFace('Sans', Cairo.FontSlant.NORMAL, Cairo.FontWeight.BOLD);
            cr.setFontSize(numSize);
            cr.setSourceRGBA(...text, 0.95);
            cr.moveTo(x + (w - ne.width) / 2 - ne.xBearing, top - ne.yBearing);
            cr.showText(numStr);
            cr.selectFontFace('Sans', Cairo.FontSlant.NORMAL, Cairo.FontWeight.NORMAL);
            cr.setFontSize(10.5);
            cr.setSourceRGBA(...text, 0.75);
            shown.forEach(({ l, e }, i) => {
                cr.moveTo(x + (w - e.width) / 2 - e.xBearing, top + ne.height + 16 * (i + 1) - (e.height + e.yBearing));
                cr.showText(l);
            });
        };
        // Mirrors first, so they peek out from behind the screen they copy.
        let cascade = 0;
        for (const o of working) {
            if (!o.enabled || !o.mirror_of) continue;
            const src = working.find((s) => s.name === o.mirror_of);
            if (!src) continue;
            cascade += 8;
            drawTile({ ...o, x: src.x, y: src.y }, cascade, -cascade, true);
        }
        for (const o of working) {
            if (!o.enabled || o.mirror_of) continue;
            const copies = working.filter((m) => m.enabled && m.mirror_of === o.name)
                .map((m) => screenNumber(working, m.name));
            drawTile(o, 0, 0, false, copies.length ? `also on ${copies.join(', ')}` : '');
        }
    });
    const hitTest = (px, py) => {
        const { scale, ox, oy } = canvasTransform();
        for (const o of enabledExtending(working).slice().reverse()) {
            const s = logicalSize(o);
            const x = ox + o.x * scale, y = oy + o.y * scale;
            if (px >= x && px <= x + s.w * scale && py >= y && py <= y + s.h * scale) return o;
        }
        return null;
    };
    const beginDrag = (o) => {
        dragging = o && !readOnly ? { o, startX: o.x, startY: o.y, moved: false } : null;
        if (o) select(o.name);
    };
    const updateDrag = (dx, dy) => {
        if (!dragging) return;
        const { scale } = canvasTransform();
        dragging.o.x = Math.round(dragging.startX + dx / scale);
        dragging.o.y = Math.round(dragging.startY + dy / scale);
        dragging.moved = dragging.moved || Math.abs(dx) > 2 || Math.abs(dy) > 2;
        canvas.queue_draw();
    };
    const endDrag = () => {
        if (!dragging) return;
        const { o, startX, startY, moved } = dragging;
        dragging = null;
        if (!moved) {
            // A click, not a drag: selecting a screen is not an edit.
            o.x = startX;
            o.y = startY;
            canvas.queue_draw();
            return;
        }
        snapAndResolve(working, o);
        markDirty();
        syncMode();
    };
    const drag = new Gtk.GestureDrag();
    drag.connect('drag-begin', (_g, sx, sy) => {
        if (working) beginDrag(hitTest(sx, sy));
    });
    drag.connect('drag-update', (_g, dx, dy) => updateDrag(dx, dy));
    drag.connect('drag-end', () => endDrag());
    canvas.add_controller(drag);

    // --- bus plumbing ---------------------------------------------------------------
    const buildRequest = (list) => ({
        // confirm: the Core arms its own revert watchdog; askQuestion() below.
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
    const call = (method, args, onDone) => {
        if (!proxy) return;
        proxy.call(method, args, Gio.DBusCallFlags.NONE, -1, null, (p, res) => {
            if (destroyed) return;
            try {
                const [result] = p.call_finish(res).deep_unpack();
                onDone(result);
            } catch (e) {
                onDone(`error: ${e.message}`);
            }
        });
    };
    const failed = (result) => ctx?.oops?.(`${result}`.replace(/^error: /, ''), 'Could not change the displays');
    const endQuestion = () => {
        question?._end();
        question = null;
    };
    const askQuestion = () => {
        endQuestion();
        // The question goes away only when the call LANDED (ok, or the benign "nothing
        // to confirm/revert" after the watchdog already acted): after a transport error
        // the watchdog is still armed, and the user can try again.
        const answer = (method) => () => call(method, null, (result) => {
            if (result !== 'ok' && !`${result}`.includes('nothing to')) {
                failed(result);
                return;
            }
            endQuestion();
            reload(); // a screen may have come or gone during the countdown
        });
        question = askToKeep(ctx?.getWindow?.() ?? null, {
            title: 'Keep these display settings?', text: (left) => `The old ones come back in ${left}.`,
            keep: answer('Confirm'), back: answer('Revert'),
            late: () => { // the Core reverted on its own timeout
                endQuestion();
                reload();
            },
        });
    };
    applyBtn.connect('clicked', () => {
        if (!proxy || !current || !working) return;
        call('Apply', new GLib.Variant('(s)', [JSON.stringify(buildRequest(working))]), (result) => {
            if (result !== 'ok') {
                failed(result);
                return;
            }
            askQuestion();
            reload();
        });
    });

    function reload() {
        call('GetState', null, (json) => {
            try {
                const st = JSON.parse(json);
                if (!st || !Array.isArray(st.outputs)) throw new Error('malformed state');
                current = st;
                readOnly = st.backend !== 'drm';
                working = toWorking(st);
                accent = hexRgb(accentHex());
                if (!working.some((o) => o.name === selectedName))
                    selectedName = working[0]?.name || null;
                content.set_visible(true);
                status.set_label(readOnly ?
                    'Nested session. The host compositor manages these screens, so this page only shows them.' :
                    'Drag the screens to arrange them, then click Apply.');
                dirty = false;
                applyBtn.set_sensitive(false);
                syncAll();
                // Badges that are up follow a hotplug or an enable.
                if (badges?.showing()) badges.show(working);
            } catch (e) {
                status.set_label(`Could not read display state: ${e.message}`);
            }
        });
    }

    Gio.DBusProxy.new_for_bus(
        Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null,
        OUTPUTS_BUS[0], OUTPUTS_BUS[1], OUTPUTS_BUS[2], null,
        (_src, res) => {
            try {
                if (destroyed) return;
                proxy = Gio.DBusProxy.new_for_bus_finish(res);
                signalId = proxy.connect('g-signal', (_p, _sender, signal) => {
                    // Hotplug etc.: refresh unless the user is mid-drag, mid-
                    // countdown, or has UNSAVED EDITS (a reload would silently
                    // discard them; they see fresh state after Apply/Revert).
                    if (signal === 'Changed' && !dragging && !question && !dirty) reload();
                    else if (signal === 'Changed' && dirty) status.set_label('Displays changed. Apply your edits, or close and reopen Settings to refresh.');
                });
                reload();
            } catch (e) {
                status.set_label(`Display service unavailable: ${e.message}`);
            }
        });

    // Badges are separate layer surfaces: leaving the page takes them down.
    // The settings stack keeps every page mounted and unmaps the hidden ones.
    scroller.connect('unmap', () => badges?.hide());
    // Appearance may have changed the accent while this page was away.
    scroller.connect('map', () => {
        accent = hexRgb(accentHex());
        canvas.queue_draw();
    });
    // `destroy` never fires for a page in GJS (see settings.js), so teardown
    // goes through ctx.onTeardown, which the window runs on close.
    const teardown = () => {
        if (destroyed) return;
        destroyed = true;
        endQuestion();
        badges?.destroy();
        if (proxy && signalId) proxy.disconnect(signalId);
        signalId = 0;
        proxy = null;
    };
    ctx?.onTeardown?.(teardown);

    // For the headless test: the live widgets, so it can check that selecting
    // another screen keeps them.
    scroller._displays = {
        select, dragTile: (name, dx, dy) => {
            beginDrag(working.find((o) => o.name === name));
            updateDrag(dx, dy);
            endDrag();
        },
        apply: () => applyBtn.emit('clicked'), applySensitive: () => applyBtn.get_sensitive(),
        question: () => question,
        enabledSwitch: enabledSw.widget, primarySwitch: primarySw.widget,
        resolution: resolutionDd.widget, scale: scaleDd, modeControl, detailTitle, identifyRow,
        screenRows: () => screenRows, working: () => working, isDirty: () => dirty,
    };
    return scroller;
}

export default {
    id: 'displays',
    title: 'Displays',
    icon: 'video-display-symbolic',
    group: 'Display & shell',
    keywords: ['monitor', 'screen', 'resolution', 'refresh', 'rotate', 'mirror', 'projector', 'layout', 'identify', 'night light'],
    sections: [
        { title: 'Resolution', keywords: ['mode', 'size'] },
        { title: 'Refresh rate', keywords: ['hz', 'hertz'] },
        { title: 'Orientation', keywords: ['rotate', 'portrait', 'landscape'] },
        { title: 'Mirror displays', label: 'Multiple displays', keywords: ['clone', 'projector', 'duplicate', 'join'] },
        { title: 'Primary display', keywords: [] },
        { title: 'Arrange displays', label: 'Arrangement', keywords: ['layout', 'position', 'drag'] },
        { title: 'Identify screens', keywords: ['number', 'which screen'] },
        { title: 'Enable or disable a display', label: 'Enabled', keywords: ['off', 'turn off'] },
        { title: 'Night light', keywords: ['blue light', 'warm', 'redshift', 'color temperature', 'colour temperature', 'eyes', 'night shift'] },
        { title: 'Night light warmth', label: 'Warmth', keywords: ['temperature', 'kelvin', 'orange', 'yellow'] },
        { title: 'Night light schedule', label: 'Schedule', keywords: ['sunset', 'sunrise', 'evening', 'time', 'automatic'] },
    ],
    build: buildPanel,
};
