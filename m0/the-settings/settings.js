// the-settings — Workspace Settings (M5 start): a normal floating window with a
// sidebar of panels. Writes the same config files every component hot-reloads, so
// changes apply live with no restart anywhere:
//   - Displays: monitor layout / resolution / refresh / orientation / mirroring,
//     over the Core's org.theshell.Outputs1 bus API (the one panel that is NOT a
//     config-file edit: display state lives in the compositor, which persists
//     applied arrangements per monitor set in ~/.config/theshell/displays.json).
//   - Appearance: picks a shipped theme (or stock) by writing
//     ~/.config/theshell/theme.css — every surface restyles on save (the-theme).
//   - Wallpaper: edits the config's `wallpaper` key — the-wallpaper watches it.
//   - About: what this is.
//
// Process model: a UNIQUE GApplication (org.theshell.Settings): the first spawn opens
// the window, later spawns just present it.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { installUserTheme } from '../the-theme/theme.js';

let _themeMonitor = null; // keeps the theme file watch alive

const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const ROOT = GLib.getenv('THESHELL_ROOT') || GLib.build_filenamev([SELF_DIR, '..']);

// The picker manages the SAME file the theme loader reads: $THESHELL_THEME wins,
// else the default user path — so picking a theme always affects this session.
const THEME_TARGET =
    GLib.getenv('THESHELL_THEME') ||
    GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'theme.css']);
const CONFIG_TARGET =
    GLib.getenv('THESHELL_CONFIG') ||
    GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);

// The shipped themes (file resolved against the tree; missing files are skipped).
const THEMES = [
    { id: 'stock', name: 'Stock', desc: 'The default look — no theme file.', file: null },
    { id: 'nord', name: 'Nord', desc: 'Arctic blues, cool greys.', file: 'config/themes/nord.css' },
    { id: 'sunset', name: 'Sunset', desc: 'Warm gradients, rose accents.', file: 'config/themes/sunset.css' },
    { id: 'mono', name: 'Mono', desc: 'Flat near-black, single accent.', file: 'config/themes/mono.css' },
    { id: 'example', name: 'Starter', desc: 'The documented example — a base to edit.', file: 'config/theme.example.css' },
];

const readFile = (path) => {
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        return ok ? new TextDecoder().decode(bytes) : null;
    } catch (e) {
        return null;
    }
};

const themeSource = (t) => (t.file ? readFile(GLib.build_filenamev([ROOT, t.file])) : '');

// Which shipped theme the CURRENT theme.css matches: exact content match, else
// 'custom' when a non-empty file exists, else 'stock'.
function currentThemeId() {
    const cur = readFile(THEME_TARGET);
    if (cur === null || cur.trim() === '') return 'stock';
    for (const t of THEMES) {
        if (t.file && themeSource(t) === cur) return t.id;
    }
    return 'custom';
}

function applyTheme(t) {
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(THEME_TARGET), 0o755);
        if (t.id === 'stock') {
            // An empty theme file IS stock: simpler than deleting (keeps the watch alive
            // and the user's place if they re-edit).
            GLib.file_set_contents(THEME_TARGET, '');
        } else {
            const src = themeSource(t);
            if (src === null) return false;
            GLib.file_set_contents(THEME_TARGET, src);
        }
        return true;
    } catch (e) {
        logError(e, 'the-settings: could not write theme.css');
        return false;
    }
}

// --- config (wallpaper) helpers --------------------------------------------------------

// Returns the parsed config, or the string 'corrupt' when the file exists but does
// not parse — the caller must NOT patch-and-write over that, or it would replace the
// user's whole config (bars and all) with just the changed key.
function readConfig() {
    const raw = readFile(CONFIG_TARGET);
    if (raw === null) return {}; // absent → seeded from defaults by the writer
    try {
        const parsed = JSON.parse(raw);
        return parsed && typeof parsed === 'object' ? parsed : 'corrupt';
    } catch (e) {
        return 'corrupt';
    }
}

// First existing packaged default, for seeding a missing user config: patching an
// empty object would otherwise shadow every default the components rely on.
function defaultConfig() {
    for (const p of [
        '/etc/xdg/theshell/config.json',
        GLib.build_filenamev([ROOT, 'config', 'config.default.json']),
    ]) {
        const raw = readFile(p);
        if (raw) {
            try {
                const parsed = JSON.parse(raw);
                if (parsed && typeof parsed === 'object') return parsed;
            } catch (e) {
                // fall through to the next candidate
            }
        }
    }
    return {};
}

function writeConfigPatch(patch) {
    try {
        const existing = GLib.file_test(CONFIG_TARGET, GLib.FileTest.EXISTS)
            ? readConfig()
            : defaultConfig();
        if (existing === 'corrupt') {
            // Refuse rather than clobber: merging into {} would destroy every other key.
            oops(`${CONFIG_TARGET} is not valid JSON — fix or remove it first; not overwriting.`);
            return false;
        }
        const cfg = existing;
        Object.assign(cfg, patch);
        GLib.mkdir_with_parents(GLib.path_get_dirname(CONFIG_TARGET), 0o755);
        GLib.file_set_contents(CONFIG_TARGET, `${JSON.stringify(cfg, null, 2)}\n`);
        return true;
    } catch (e) {
        logError(e, 'the-settings: could not write config.json');
        return false;
    }
}

// --- UI ---------------------------------------------------------------------------------

const app = new Gtk.Application({ application_id: 'org.theshell.Settings' });
let win = null;

function heading(text) {
    const l = new Gtk.Label({ label: text, xalign: 0 });
    l.add_css_class('title-2');
    return l;
}

function oops(message) {
    try {
        new Gtk.AlertDialog({ message: 'Could not save', detail: message }).show(win);
    } catch (e) {
        logError(e, 'the-settings: alert failed');
    }
}

function dim(text) {
    const l = new Gtk.Label({ label: text, xalign: 0, wrap: true });
    l.add_css_class('dim-label');
    return l;
}

// --- Displays panel ---------------------------------------------------------------------
//
// Talks to org.theshell.Outputs1 (GetState/Apply/Changed). The panel keeps two
// models: `current` (the compositor's last-reported state) and `working` (the
// user's edits). Apply sends `working`; a 15s countdown then offers Keep/Revert
// — revert re-applies the pre-apply state, so a black/scrambled screen fixes
// itself even if the user can't see this window (the timer fires regardless).

const OUTPUTS_BUS = ['org.theshell.Core', '/org/theshell/Outputs', 'org.theshell.Outputs1'];
// Matches the COMPOSITOR's revert watchdog (displays::REVERT_TIMEOUT_SECS):
// the countdown here is cosmetic — the Core reverts on its own if this app
// dies or the user never answers, so a broken layout can't get stuck.
const REVERT_SECONDS = 30;

function displaysPanel() {
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 24,
        margin_bottom: 24,
        margin_start: 28,
        margin_end: 28,
    });
    box.append(heading('Displays'));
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
        const m = o.mode || { width: 1920, height: 1080 };
        const portrait = o.orientation === '90' || o.orientation === '270' ||
            o.orientation === 'flipped-90' || o.orientation === 'flipped-270';
        return portrait ? { w: m.height, h: m.width } : { w: m.width, h: m.height };
    };
    const toWorking = (st) => st.outputs.map((o) => ({
        name: o.name,
        make: o.make,
        model: o.model,
        enabled: o.enabled,
        x: o.x,
        y: o.y,
        mode: o.current_mode ? { ...o.current_mode } :
            (o.modes[0] ? { width: o.modes[0].width, height: o.modes[0].height, refresh_mhz: o.modes[0].refresh_mhz } : null),
        orientation: o.orientation || 'normal',
        mirror_of: o.mirror_of || null,
        primary: !!o.primary,
        modes: o.modes,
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
            if (o.mirror_of) out.mirror_of = o.mirror_of;
            return out;
        }),
    });

    // Snap a dragged monitor's edges to its neighbours, resolve overlap by
    // nudging along x, then normalize the arrangement to a (0,0) origin.
    const snapAndResolve = (moved) => {
        const others = enabledExtending().filter((o) => o !== moved);
        const ms = logicalSize(moved);
        const SNAP = 160; // logical px
        for (const other of others) {
            const os = logicalSize(other);
            // Horizontal butt-joints.
            if (Math.abs(moved.x - (other.x + os.w)) < SNAP) moved.x = other.x + os.w;
            if (Math.abs((moved.x + ms.w) - other.x) < SNAP) moved.x = other.x - ms.w;
            if (Math.abs(moved.x - other.x) < SNAP) moved.x = other.x;
            // Vertical alignment + butt-joints.
            if (Math.abs(moved.y - (other.y + os.h)) < SNAP) moved.y = other.y + os.h;
            if (Math.abs((moved.y + ms.h) - other.y) < SNAP) moved.y = other.y - ms.h;
            if (Math.abs(moved.y - other.y) < SNAP) moved.y = other.y;
        }
        // Overlap: push the moved monitor out along the smaller axis of overlap.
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

    // Join/Mirror mode switch.
    const modeRow = new Gtk.Box({ spacing: 6 });
    modeRow.append(new Gtk.Label({ label: 'Multiple Displays', xalign: 0, hexpand: true }));
    const joinBtn = new Gtk.ToggleButton({ label: 'Join' });
    const mirrorBtn = new Gtk.ToggleButton({ label: 'Mirror', group: joinBtn });
    const modeBtns = new Gtk.Box({ spacing: 0 });
    modeBtns.add_css_class('linked');
    modeBtns.append(joinBtn);
    modeBtns.append(mirrorBtn);
    modeRow.append(modeBtns);

    // Layout canvas.
    const canvas = new Gtk.DrawingArea({ content_height: 190, hexpand: true });
    canvas.add_css_class('frame');

    // Monitor list + per-monitor details.
    const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4 });
    const details = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8, margin_top: 6 });

    // Apply row + revert countdown.
    const applyRow = new Gtk.Box({ spacing: 8, margin_top: 6 });
    const applyBtn = new Gtk.Button({ label: 'Apply', sensitive: false });
    applyBtn.add_css_class('suggested-action');
    applyRow.append(applyBtn);
    const revertRow = new Gtk.Box({ spacing: 8, margin_top: 6, visible: false });
    const revertLabel = new Gtk.Label({ xalign: 0, hexpand: true });
    const keepBtn = new Gtk.Button({ label: 'Keep Changes' });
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
    // Fit the arrangement into the canvas; mirrors draw as a cascade behind the
    // source (they occupy the source's region).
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
        const drawRect = (o, i, dx, dy, dim_) => {
            const s = logicalSize(o);
            const x = ox + o.x * scale + dx;
            const y = oy + o.y * scale + dy;
            const w = s.w * scale;
            const h = s.h * scale;
            const sel = o.name === selectedName;
            cr.setSourceRGBA(...(sel ? [0.35, 0.55, 0.95, 1] : dim_ ? [0.28, 0.28, 0.3, 1] : [0.42, 0.42, 0.45, 1]));
            cr.rectangle(x, y, w, h);
            cr.fill();
            cr.setSourceRGBA(0.95, 0.95, 0.95, 1);
            cr.moveTo(x + w / 2 - 5, y + h / 2 + 5);
            cr.setFontSize(15);
            cr.showText(`${i + 1}`);
        };
        working.forEach((o, i) => {
            if (!o.enabled || o.mirror_of) return;
            drawRect(o, i, 0, 0, false);
        });
        // Mirrors cascade over their source, slightly offset so they're visible.
        let cascade = 0;
        working.forEach((o, i) => {
            if (!o.enabled || !o.mirror_of) return;
            const src = working.find((s) => s.name === o.mirror_of);
            if (!src) return;
            cascade += 8;
            const saved = { x: o.x, y: o.y };
            o.x = src.x; o.y = src.y;
            drawRect(o, i, cascade, -cascade, true);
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
        working.forEach((o, i) => {
            const row = new Gtk.Button();
            row.add_css_class('flat');
            const h = new Gtk.Box({ spacing: 10 });
            h.append(new Gtk.Label({ label: `${i + 1}`, width_chars: 2 }));
            const lbl = new Gtk.Label({ label: displayLabel(o), xalign: 0, hexpand: true });
            if (!o.enabled) lbl.add_css_class('dim-label');
            h.append(lbl);
            if (o.mirror_of) h.append(dim(`mirrors ${o.mirror_of}`));
            if (o.primary) h.append(dim('primary'));
            row.set_child(h);
            row.connect('clicked', () => {
                selectedName = o.name;
                rebuildDetails();
                canvas.queue_draw();
            });
            list.append(row);
        });
    };

    const choiceRow = (label, options, selectedIdx, onPick) => {
        const row = new Gtk.Box({ spacing: 6 });
        row.append(new Gtk.Label({ label, xalign: 0, width_chars: 12 }));
        const dd = Gtk.DropDown.new_from_strings(options);
        dd.set_selected(Math.max(0, selectedIdx));
        dd.connect('notify::selected', () => onPick(dd.get_selected()));
        row.append(dd);
        return row;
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

        // Enabled switch (refused for the last usable display).
        const enRow = new Gtk.Box({ spacing: 6 });
        enRow.append(new Gtk.Label({ label: 'Enabled', xalign: 0, width_chars: 12 }));
        const sw = new Gtk.Switch({ active: o.enabled, valign: Gtk.Align.CENTER });
        sw.connect('notify::active', () => {
            if (!sw.get_active() && enabledExtending().length <= 1 && !o.mirror_of) {
                sw.set_active(true); // never disable the last real display
                return;
            }
            o.enabled = sw.get_active();
            markDirty();
            rebuildList();
        });
        enRow.append(sw);
        details.append(enRow);

        // Mirror-of picker: this is the "put my main monitor on the projector"
        // control — any display can clone any EXTENDING display.
        const sources = working.filter((s) => s !== o && s.enabled && !s.mirror_of);
        const mirrorOpts = ['Extend (own area)', ...sources.map((s) => `Mirror ${displayLabel(s)}`)];
        const mirrorIdx = o.mirror_of ? sources.findIndex((s) => s.name === o.mirror_of) + 1 : 0;
        details.append(choiceRow('Behaviour', mirrorOpts, mirrorIdx, (idx) => {
            const next = idx === 0 ? null : sources[idx - 1]?.name || null;
            if (next && enabledExtending().length <= 1) return; // last extender can't mirror
            o.mirror_of = next;
            if (next) o.primary = false;
            markDirty();
            rebuildList();
            rebuildDetails();
        }));

        // Resolution (unique sizes, largest first).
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

        // Refresh rate for the chosen resolution.
        const rates = o.modes
            .filter((m) => o.mode && m.width === o.mode.width && m.height === o.mode.height)
            .sort((a, b) => b.refresh_mhz - a.refresh_mhz);
        const curRateIdx = Math.max(0, rates.findIndex((r) => o.mode && Math.abs(r.refresh_mhz - o.mode.refresh_mhz) <= 500));
        details.append(choiceRow('Refresh Rate', rates.map((r) => hz(r.refresh_mhz)), curRateIdx, (idx) => {
            const r = rates[idx];
            if (!r) return;
            o.mode = { width: o.mode.width, height: o.mode.height, refresh_mhz: r.refresh_mhz };
            markDirty();
        }));

        // Orientation.
        const orientations = [
            ['normal', 'Landscape'],
            ['90', 'Portrait Right'],
            ['270', 'Portrait Left'],
            ['180', 'Landscape (flipped)'],
        ];
        const curOr = Math.max(0, orientations.findIndex(([v]) => v === o.orientation));
        details.append(choiceRow('Orientation', orientations.map(([, l]) => l), curOr, (idx) => {
            o.orientation = orientations[idx][0];
            markDirty();
        }));

        // Primary display.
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
    // Keep/Revert delegate to the COMPOSITOR (Outputs1.Confirm / .Revert): the
    // Core holds the previous config and its own watchdog, so closing this
    // window mid-countdown still auto-reverts.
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
    keepBtn.connect('clicked', () => {
        callSimple('Confirm', (result) => {
            stopRevertTimer();
            if (result !== 'ok') status.set_label(result);
        });
    });
    revertBtn.connect('clicked', () => {
        callSimple('Revert', () => {
            stopRevertTimer();
            reload();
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
                    'Nested session — read-only view.' :
                    'Drag displays to arrange them, then Apply.');
                dirty = false;
                applyBtn.set_sensitive(false);
                rebuildList();
                rebuildDetails();
                syncModeButtons();
                canvas.queue_draw();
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
                proxy = Gio.DBusProxy.new_for_bus_finish(res);
                proxy.connect('g-signal', (_p, _sender, signal) => {
                    // Hotplug etc. — refresh unless the user is mid-drag, mid-
                    // countdown, or has UNSAVED EDITS (a reload would silently
                    // discard them; they'll see fresh state after Apply/Revert).
                    if (signal === 'Changed' && !dragging && !revertTimerId && !dirty) reload();
                    else if (signal === 'Changed' && dirty) status.set_label('Displays changed — Apply or re-open to refresh.');
                });
                reload();
            } catch (e) {
                status.set_label(`Display service unavailable: ${e.message}`);
            }
        });

    // Scrolled: with several monitors the details section outgrows the window.
    const scroller = new Gtk.ScrolledWindow({ hexpand: true, vexpand: true });
    scroller.set_policy(Gtk.PolicyType.NEVER, Gtk.PolicyType.AUTOMATIC);
    scroller.set_child(box);
    return scroller;
}

function appearancePanel() {
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 24,
        margin_bottom: 24,
        margin_start: 28,
        margin_end: 28,
    });
    box.append(heading('Appearance'));
    box.append(dim('Themes are one CSS file — picking one writes ~/.config/theshell/theme.css ' +
        'and every surface restyles live. Edit that file for your own theme (see THEMING.md).'));

    const group = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, margin_top: 8 });
    const rows = new Map();
    const syncChecks = () => {
        const cur = currentThemeId();
        for (const [id, check] of rows) check.set_visible(id === cur);
        custom.set_visible(cur === 'custom');
    };
    for (const t of THEMES) {
        if (t.file && themeSource(t) === null) continue; // not shipped in this tree
        const row = new Gtk.Button();
        row.add_css_class('flat');
        const h = new Gtk.Box({ spacing: 10 });
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, hexpand: true });
        v.append(new Gtk.Label({ label: t.name, xalign: 0 }));
        v.append(dim(t.desc));
        const check = Gtk.Image.new_from_icon_name('object-select-symbolic');
        check.set_visible(false);
        h.append(v);
        h.append(check);
        row.set_child(h);
        row.connect('clicked', () => {
            if (applyTheme(t)) syncChecks();
            else oops(`Writing ${THEME_TARGET} failed — check permissions/disk.`);
        });
        rows.set(t.id, check);
        group.append(row);
    }
    const custom = dim('A custom theme.css is active — picking a theme above replaces it.');
    custom.set_visible(false);
    box.append(group);
    box.append(custom);
    syncChecks();
    return box;
}

function wallpaperPanel() {
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 24,
        margin_bottom: 24,
        margin_start: 28,
        margin_end: 28,
    });
    box.append(heading('Wallpaper'));
    box.append(dim('Applied live by the wallpaper — no restart.'));

    const wp = () => {
        const c = readConfig().wallpaper;
        return c && typeof c === 'object' ? c : {};
    };
    const current = dim('');
    const syncCurrent = () => {
        const c = wp();
        const what =
            c.source === 'folder'
                ? `Folder: ${typeof c.folder === 'string' ? c.folder : (c.folder?.light || c.folder?.dark || '—')}`
                : `Image: ${typeof c.default === 'string' ? c.default : (c.default?.light || c.default?.dark || '—')}`;
        current.set_label(`${what}   ·   mode: ${c.mode || 'cover'}`);
    };

    const rowBtns = new Gtk.Box({ spacing: 8, margin_top: 8 });
    const pickImage = new Gtk.Button({ label: 'Choose image…' });
    pickImage.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Choose a wallpaper image' });
        dialog.open(win, null, (d, res) => {
            try {
                const path = d.open_finish(res)?.get_path();
                if (!path) return;
                if (!writeConfigPatch({ wallpaper: { ...wp(), source: 'image', default: path } })) {
                    oops(`Writing ${CONFIG_TARGET} failed — check permissions/disk.`);
                }
                syncCurrent();
            } catch (e) {
                // dismissed
            }
        });
    });
    const pickFolder = new Gtk.Button({ label: 'Choose folder…' });
    pickFolder.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Choose a wallpaper folder' });
        dialog.select_folder(win, null, (d, res) => {
            try {
                const path = d.select_folder_finish(res)?.get_path();
                if (!path) return;
                // the-wallpaper reads folder as an object with per-theme keys.
                if (!writeConfigPatch({ wallpaper: { ...wp(), source: 'folder', folder: { light: path, dark: path } } })) {
                    oops(`Writing ${CONFIG_TARGET} failed — check permissions/disk.`);
                }
                syncCurrent();
            } catch (e) {
                // dismissed
            }
        });
    });
    rowBtns.append(pickImage);
    rowBtns.append(pickFolder);
    box.append(rowBtns);

    const modeRow = new Gtk.Box({ spacing: 6 });
    modeRow.append(new Gtk.Label({ label: 'Mode' }));
    const modes = ['cover', 'contain', 'center', 'stretch', 'tile'];
    const dd = Gtk.DropDown.new_from_strings(modes);
    dd.set_selected(Math.max(0, modes.indexOf(wp().mode || 'cover')));
    dd.connect('notify::selected', () => {
        if (!writeConfigPatch({ wallpaper: { ...wp(), mode: modes[dd.get_selected()] } })) {
            oops(`Writing ${CONFIG_TARGET} failed — check permissions/disk.`);
        }
        syncCurrent();
    });
    modeRow.append(dd);
    box.append(modeRow);
    box.append(current);
    syncCurrent();
    return box;
}

function aboutPanel() {
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 24,
        margin_bottom: 24,
        margin_start: 28,
        margin_end: 28,
    });
    box.append(heading('Workspace'));
    box.append(dim('A from-scratch, GNOME-faithful, component-isolated desktop shell.\n' +
        'Bars and docks are edited in place: right-click any bar. Themes: THEMING.md.\n' +
        'Extensions: the-bar/EXTENSIONS.md.'));
    return box;
}

app.connect('activate', () => {
    if (win) {
        win.present();
        return;
    }
    win = new Gtk.ApplicationWindow({
        application: app,
        title: 'Settings',
        default_width: 760,
        default_height: 520,
    });
    win.add_css_class('theshell-settings');
    _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib });

    const stack = new Gtk.Stack({ hexpand: true, vexpand: true });
    stack.add_titled(displaysPanel(), 'displays', 'Displays');
    stack.add_titled(appearancePanel(), 'appearance', 'Appearance');
    stack.add_titled(wallpaperPanel(), 'wallpaper', 'Wallpaper');
    stack.add_titled(aboutPanel(), 'about', 'About');
    const sidebar = new Gtk.StackSidebar({ stack });
    sidebar.set_size_request(180, -1);

    const split = new Gtk.Box({ spacing: 0 });
    split.append(sidebar);
    split.append(new Gtk.Separator({ orientation: Gtk.Orientation.VERTICAL }));
    split.append(stack);
    win.set_child(split);
    win.present();
});

app.run([]);
