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
// Shared source (imported cross-component like the-launcher's apps.js), NOT a
// separate process.

export const INDICATOR_STYLES = ['dots', 'squares', 'dashes', 'segmented', 'solid', 'ciliora', 'metro', 'pill'];
export const INDICATOR_POSITIONS = ['bottom', 'top', 'left', 'right'];

// {position, focused, running} with Dash-to-Dock-ish defaults; accepts any
// partial/garbage input (settings files are user-edited).
export function normalizeIndicators(raw) {
    const pick = (v, list, dflt) => (typeof v === 'string' && list.includes(v) ? v : dflt);
    return {
        position: pick(raw?.position, INDICATOR_POSITIONS, 'bottom'),
        focused: pick(raw?.focused, INDICATOR_STYLES, 'solid'),
        running: pick(raw?.running, INDICATOR_STYLES, 'dots'),
    };
}

// The shell accent (same source the theme provider uses), cheaply cached — the
// indicator redraws far more often than the config changes.
let _accent = { hex: '#3584e4', at: 0 };
export function accentRgb(GLib) {
    const now = GLib.get_monotonic_time();
    if (now - _accent.at > 2_000_000) {
        _accent.at = now;
        try {
            const path = GLib.getenv('THESHELL_CONFIG')
                || GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);
            const [ok, bytes] = GLib.file_get_contents(path);
            const a = ok ? JSON.parse(new TextDecoder().decode(bytes))?.shell?.accent : null;
            _accent.hex = typeof a === 'string' && /^#[0-9a-fA-F]{6}$/.test(a.trim()) ? a.trim() : '#3584e4';
        } catch (e) {
            _accent.hex = '#3584e4';
        }
    }
    const h = _accent.hex;
    return [parseInt(h.slice(1, 3), 16) / 255, parseInt(h.slice(3, 5), 16) / 255, parseInt(h.slice(5, 7), 16) / 255];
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
export function makeIndicator({ Gtk, GLib }, state) {
    const area = new Gtk.DrawingArea({ can_target: false, hexpand: true, vexpand: true });
    area.set_draw_func((_a, cr, w, h) => {
        const st = state();
        if (!st || !st.running) return;
        const style = st.focused ? st.styleFocused : st.styleRunning;
        const pos = st.position;
        const n = Math.max(1, Math.min(4, st.count | 0));
        if (st.focused) {
            const [r, g, b] = accentRgb(GLib);
            cr.setSourceRGBA(r, g, b, 1.0);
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
