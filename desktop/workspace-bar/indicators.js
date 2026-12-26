// Running/focused indicators for dock-like extensions (taskbar, pinned-dock) —
// the Dash-to-Dock option set: a position (which edge of the icon) plus a
// STYLE per state (focused app vs unfocused-but-running), drawn with cairo in
// a click-transparent DrawingArea overlaid on the icon button.
//
// Styles (Dash-to-Dock names): dots, squares, dashes, segmented, solid,
// ciliora, metro, plus pill. Dots/squares/dashes repeat per open window (capped
// at 4); segmented splits a full-length bar into that many pieces; solid/metro
// are single bars; ciliora is a leading dot plus a bar; pill is one short
// centered capsule, longer on the focused app than on a running one.
//
// Shared source (imported cross-component like workspace-launcher's apps.js), NOT a
// separate process.

import { NATURAL_SIZE } from './fit.js';

export const INDICATOR_STYLES = ['dots', 'squares', 'dashes', 'segmented', 'solid', 'ciliora', 'metro', 'pill'];
export const INDICATOR_POSITIONS = ['bottom', 'top', 'left', 'right'];

const VALUES = { position: INDICATOR_POSITIONS, focused: INDICATOR_STYLES, running: INDICATOR_STYLES };

/** The valid ones of the three settings; accepts any partial/garbage input. */
export function validIndicators(raw) {
    const valid = {};
    for (const [key, values] of Object.entries(VALUES)) if (values.includes(raw?.[key])) valid[key] = raw[key];
    return valid;
}

// {position, focused, running} with Dash-to-Dock-ish defaults (settings files
// are user-edited).
export function normalizeIndicators(raw) {
    return { position: 'bottom', focused: 'solid', running: 'dots', ...validIndicators(raw) };
}

export const TASKBAR_UUID = 'taskbar@workspace';

/** What the user picked in the taskbar's menu, from its settings file. The pinned
 *  dock beside it reads the same file: to the user the two are one dock. */
export function pickedIndicators(GLib, path) {
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        return ok ? validIndicators(JSON.parse(new TextDecoder().decode(bytes))?.indicators) : {};
    } catch (e) {
        return {}; // missing or corrupt
    }
}

function rounded(cr, x, y, w, h, r) {
    const rr = Math.min(r, w / 2, h / 2);
    cr.newSubPath();
    cr.arc(x + w - rr, y + rr, rr, -Math.PI / 2, 0);
    cr.arc(x + w - rr, y + h - rr, rr, 0, Math.PI / 2);
    cr.arc(x + rr, y + h - rr, rr, Math.PI / 2, Math.PI);
    cr.arc(x + rr, y + rr, rr, Math.PI, 1.5 * Math.PI);
    cr.closePath();
}

// A DrawingArea that renders the indicator for one icon. `state()` returns
// { running: bool, focused: bool, count: int, position, styleFocused,
//   styleRunning } — re-queue with .queue_draw() whenever it changes.
export function makeIndicator({ Gtk }, state) {
    const area = new Gtk.DrawingArea({ can_target: false, hexpand: true, vexpand: true });
    area.indicatorState = state; // for the tests
    // The bar's CSS gives `.dock-indicator` the accent as its color, so the
    // focused mark follows `shell.accent` and a theme that sets its own accent.
    area.add_css_class('dock-indicator');
    area.set_draw_func((_a, cr, w, h) => {
        const st = state();
        if (!st || !st.running) return;
        const style = st.focused ? st.styleFocused : st.styleRunning;
        const pos = st.position;
        const n = Math.max(1, Math.min(4, st.count | 0));
        if (st.focused) {
            const c = area.get_color();
            cr.setSourceRGBA(c.red, c.green, c.blue, 1.0);
        } else {
            // Running-but-unfocused must READ as an indicator, not a smudge: at
            // 0.55 alpha on a dark dock it was invisible and the dock looked like
            // it only marked the active window (user report).
            cr.setSourceRGBA(0.88, 0.89, 0.93, 0.85);
        }

        // Everything is drawn in a normalized frame: X axis = along the edge,
        // baseline hugging the chosen side, then mapped into real coords.
        const horizontal = pos === 'bottom' || pos === 'top';
        const L = horizontal ? w : h; // available length along the edge
        const TH = 3; // bar/dash thickness
        // Place a rect given (along-offset, length) in normalized space.
        const put = (off, len, th, radius) => {
            let x;
            let y;
            let rw;
            let rh;
            if (horizontal) {
                x = off;
                rw = len;
                rh = th;
                y = pos === 'bottom' ? h - th - 1.5 : 1.5;
            } else {
                y = off;
                rh = len;
                rw = th;
                x = pos === 'left' ? 1.5 : w - th - 1.5;
            }
            rounded(cr, x, y, rw, rh, radius);
            cr.fill();
        };
        const dot = (center, r) => {
            let cx;
            let cy;
            if (horizontal) {
                cx = center;
                cy = pos === 'bottom' ? h - r - 1.5 : r + 1.5;
            } else {
                cy = center;
                cx = pos === 'left' ? r + 1.5 : w - r - 1.5;
            }
            cr.arc(cx, cy, r, 0, 2 * Math.PI);
            cr.fill();
        };
        const centered = (units, unitLen, gap) => {
            const total = units * unitLen + (units - 1) * gap;
            return (L - total) / 2;
        };

        if (style === 'dots' || style === 'squares') {
            const s = style === 'dots' ? 4.5 : 4;
            const gap = 4;
            let off = centered(n, s, gap);
            for (let i = 0; i < n; i++) {
                if (style === 'dots') dot(off + s / 2, s / 2);
                else put(off, s, s, 1);
                off += s + gap;
            }
        } else if (style === 'dashes') {
            const len = 9;
            const gap = 4;
            let off = centered(n, len, gap);
            for (let i = 0; i < n; i++) {
                put(off, len, TH, 1.5);
                off += len + gap;
            }
        } else if (style === 'segmented') {
            const inset = 7;
            const gap = 3;
            const len = (L - 2 * inset - (n - 1) * gap) / n;
            let off = inset;
            for (let i = 0; i < n; i++) {
                put(off, Math.max(3, len), TH, 1.5);
                off += len + gap;
            }
        } else if (style === 'solid') {
            put(7, L - 14, TH, 1.5);
        } else if (style === 'ciliora') {
            const r = 2.2;
            put(7 + 2 * r + 4, L - 14 - 2 * r - 4, TH, 1.5);
            dot(7 + r, r);
        } else if (style === 'metro') {
            put(3, L - 6, TH + 1.5, 0);
        } else if (style === 'pill') {
            const len = Math.min(st.focused ? 16 : 6, L - 6);
            put((L - len) / 2, len, TH, TH / 2);
        }
    });
    return area;
}

/** Shared dock icon CSS, installed once per Gdk.Display. */
export function installDockCss({ Gtk, Gdk }) {
    const display = Gdk.Display.get_default();
    if (!display || display._workspaceDockCssInstalled) return;
    display._workspaceDockCssInstalled = true;
    const css = new Gtk.CssProvider();
    css.load_from_string(
        // Concentric corners with the dock capsule (radius 18 - 8px inset = 10px).
        '.taskbar-item { padding: 4px; min-width: 16px; min-height: 16px; border-radius: 10px; }' +
            '.taskbar-active { border-bottom: 2px solid @workspace_accent; }' +
            '.taskbar-active-v { border-left: 2px solid @workspace_accent; }' +
            // Buttons with the window's name (`titles`). The corners stay the same in
            // every state, only the fill changes.
            '.bar-surface button.taskbar-named { padding: 4px 8px; border-radius: 8px; }' +
            '.bar-surface button.taskbar-named.taskbar-focused { background: alpha(currentColor, 0.2); }' +
            '.bar-surface button.taskbar-named.taskbar-focused:hover { background: alpha(currentColor, 0.26); }' +
            // A click leaves the focus on the icon. Only the keyboard shows it.
            '.taskbar-item:focus:not(:focus-visible) { background: transparent; outline: none; }'
    );
    Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
}

/** Icon square side for a dock button, scaling with the bar's thickness. */
export const dockIconSide = (ctx) => Math.max(20, (ctx.barSize || NATURAL_SIZE) - 6);

/**
 * Size a dock button: a square along the bar, and as wide as the bar across it,
 * so a click at the edge of the screen counts. Its icon keeps its own size, and
 * its highlight keeps a gap to the edges, see `.taskbar-item` in bar.js.
 */
export function sizeDockButton({ Gtk }, btn, ctx) {
    const side = dockIconSide(ctx);
    const vertical = ctx.barEdge === 'left' || ctx.barEdge === 'right';
    btn.set_halign(vertical ? Gtk.Align.FILL : Gtk.Align.CENTER);
    btn.set_valign(vertical ? Gtk.Align.CENTER : Gtk.Align.FILL);
    btn.set_size_request(side, side);
    return side;
}

/** Entry in `rendered` at extension-local `(x, y)` along the bar's main axis. */
export function dockItemAt(box, rendered, vertical, x, y) {
    const p = vertical ? y : x;
    let i = 0;
    for (let c = box.get_first_child(); c; c = c.get_next_sibling()) {
        const [ok, b] = c.compute_bounds(box);
        const lo = ok ? (vertical ? b.get_y() : b.get_x()) : 0;
        const len = ok ? (vertical ? b.get_height() : b.get_width()) : 0;
        if (ok && p >= lo && p <= lo + len) return rendered[i];
        i += 1;
    }
    return null;
}
