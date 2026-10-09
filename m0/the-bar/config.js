// the-bar config — load + resolve the shell config (bars/panels now; more settings later).
//
// The config is STRICT JSON (every consumer — this GJS bar, the Rust core, the bash
// supervisor via jq — parses it with zero extra deps). One file describes every Bar; a
// Bar is ONE layer-shell surface = one edge row. See ../CONFIG.md for the schema.
//
// Reliability (this is OS-grade): the session ALWAYS boots. A missing/unparseable config,
// a too-new version, or a malformed bars collection never kills the bar — we drop the bad
// part with a log and fall back to today's single top bar. An explicit `bars: []` is valid:
// the editor uses it when the user deliberately deletes their final bar.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { barTranslucency } from '../the-theme/translucency.js';

export const CONFIG_VERSION = 1;

// Mode presets: the field defaults a `mode` selects. Any field is overridable per-bar
// (resolution: explicit field → mode preset → BAR_DEFAULTS).
const MODES = {
    // Classic full-edge strip that reserves space (today's top bar).
    bar: { length: 'fill', exclusive: 'auto', size: 32, keyboard: 'none', layer: 'top' },
    // Content-sized floating strip that stays clear of other bars but reserves nothing.
    dock: {
        length: 'fit',
        align: 'center',
        exclusive: 'respect',
        size: 0,
        margin: 8,
        radius: 12, // GNOME-dash rounding by default; radius: 0 opts out
        keyboard: 'none',
        layer: 'top',
    },
    // Floating BAR: a full-length strip detached from the edge by a margin (empty all around);
    // reserves nothing, windows pass under it.
    floating: { length: 'fill', exclusive: 'ignore', size: 32, margin: 12, radius: 12, keyboard: 'none', layer: 'top' },
    // Free floating: a content-or-fixed-size widget placed at an arbitrary x/y (offset from the
    // top-left corner), overlapping everything. Drag the whole bar to move it (the graphical
    // editor); width/height 0 = natural size.
    free: { length: 'fit', exclusive: 'ignore', size: 0, x: 12, y: 12, width: 0, height: 0, keyboard: 'none', layer: 'top' },
};

// Global field defaults (under the mode preset).
const BAR_DEFAULTS = {
    enabled: true,
    output: 'primary',
    mode: 'bar',
    edge: 'top',
    layer: 'top',
    length: 'fill',
    align: 'center',
    size: 32,
    exclusive: 'auto',
    reveal: 'always',
    keyboard: 'none',
    stack: 0,
    // Free-placement geometry (mode:free only). x/y = offset from the top-left corner;
    // width/height = fixed size (0 = natural). Ignored by every other mode.
    x: 0,
    y: 0,
    width: 0,
    height: 0,
};

const EDGES = ['top', 'bottom', 'left', 'right'];
const ALIGNS = ['start', 'center', 'end'];
const LAYERS = ['background', 'bottom', 'top', 'overlay'];
const KEYBOARDS = ['none', 'on-demand', 'exclusive'];
// Visibility / reveal behaviour. 'always' and 'overview' act today; 'autohide' /
// 'dodge' are RESERVED so the model + schema are complete (validated now, implemented
// later): 'autohide' = hidden off-edge, slides out on mouse hover; 'dodge' = smart-hide
// under an overlapping or fullscreen window; 'overview' = GNOME-dash style, hidden until
// the overview opens (bar.js follows Overview1.StateChanged — keep it on layer:top so it
// renders above the overview backdrop).
const REVEALS = ['always', 'autohide', 'dodge', 'overview'];
const SLOTS = ['start', 'center', 'end'];

// The session must ALWAYS boot: when nothing loads, synthesize today's single top bar
// with all discovered extensions at their default slots (the `items: []`-absent path).
export function builtinFallback() {
    return {
        version: CONFIG_VERSION,
        bars: [resolveBar({ id: 'top-bar', name: 'Top Bar', mode: 'bar' })],
    };
}

// First existing of: $THESHELL_CONFIG, XDG user config, system config, in-tree default.
// `selfDir` is the-bar's own dir (so the in-tree default resolves regardless of CWD).
export function resolveConfigPath(selfDir) {
    const candidates = [
        GLib.getenv('THESHELL_CONFIG'),
        GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']),
        '/etc/xdg/theshell/config.json',
        selfDir ? GLib.build_filenamev([selfDir, '..', 'config', 'config.default.json']) : null,
    ];
    for (const path of candidates) {
        if (path && GLib.file_test(path, GLib.FileTest.EXISTS)) return path;
    }
    return null;
}

// Load + resolve the config. Returns { version, bars: [resolvedBar...] }, NEVER throws.
export function loadConfig(selfDir) {
    const path = resolveConfigPath(selfDir);
    if (!path) {
        log('[config] no config file found; using the built-in single top bar');
        return builtinFallback();
    }
    let raw;
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        if (!ok) throw new Error('file_get_contents failed');
        raw = JSON.parse(new TextDecoder().decode(bytes));
    } catch (e) {
        logError(e, `[config] could not read/parse ${path}; using the built-in default`);
        // `unreadable` tells consumers like the shell translucency to keep the
        // last state that parsed rather than reset (the file may be mid-save).
        return { ...builtinFallback(), unreadable: true };
    }
    if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
        log(`[config] ${path}: not an object; using the built-in default`);
        return { ...builtinFallback(), unreadable: true };
    }
    // The file parsed: its `shell` holds even when its bars fall back below.
    const shell = raw.shell && typeof raw.shell === 'object' ? raw.shell : undefined;
    const fallback = () => ({ ...builtinFallback(), shell });
    // Version gate: a present-but-not-a-non-negative-integer version is suspect (a drifted
    // schema), and a version newer than we understand we must not risk mis-parsing — both
    // fall back rather than guess.
    let version = CONFIG_VERSION;
    if (raw.version !== undefined) {
        if (!Number.isInteger(raw.version) || raw.version < 0) {
            log(`[config] ${path}: invalid version ${JSON.stringify(raw.version)}; using the built-in default`);
            return fallback();
        }
        version = raw.version;
    }
    if (version > CONFIG_VERSION) {
        log(`[config] ${path}: version ${version} > supported ${CONFIG_VERSION}; using the built-in default`);
        return fallback();
    }

    if (!Array.isArray(raw.bars)) {
        log(`[config] ${path}: bars is not an array; using the built-in default`);
        return fallback();
    }
    const rawBars = raw.bars;
    const seenIds = new Set();
    const bars = [];
    for (const rb of rawBars) {
        const bar = resolveBar(rb);
        if (!bar) continue; // dropped + logged in resolveBar
        if (seenIds.has(bar.id)) {
            log(`[config] duplicate bar id '${bar.id}'; dropping the later one`);
            continue;
        }
        seenIds.add(bar.id);
        bars.push(bar);
    }
    // An explicitly empty array means the user wants no bars. A non-empty array whose
    // entries all failed validation is corrupt and still gets the boot-safe fallback.
    if (bars.length === 0 && rawBars.length !== 0) {
        log(`[config] ${path}: no valid bars; using the built-in default`);
        return fallback();
    }
    tracing(`[config] loaded ${bars.length} bar(s) from ${path}`);
    // `shell` rides along for consumers like applyAccent — dropping it here
    // silently disabled the accent everywhere (Sol review).
    return { version, bars, shell };
}

function tracing(msg) {
    // Plain log; kept as a named fn so a future verbosity flag has one place to gate.
    log(msg);
}

// Resolve one raw bar against its mode preset + defaults, validate + coerce. Returns the
// resolved bar, or null if it's unusable (missing id) — a bad bar is dropped, not fatal.
export function resolveBar(rb) {
    if (typeof rb !== 'object' || rb === null) {
        log('[config] bar entry is not an object; dropping it');
        return null;
    }
    if (typeof rb.id !== 'string' || rb.id === '') {
        log('[config] bar entry missing a string `id`; dropping it');
        return null;
    }
    const mode = MODES[rb.mode] ? rb.mode : 'bar';
    if (rb.mode && !MODES[rb.mode]) {
        log(`[config] bar '${rb.id}': unknown mode '${rb.mode}'; using 'bar'`);
    }
    // Resolve: BAR_DEFAULTS ← mode preset ← explicit fields.
    const bar = Object.assign({}, BAR_DEFAULTS, MODES[mode], rb, { mode });

    bar.name = typeof bar.name === 'string' ? bar.name : bar.id;
    bar.enabled = bar.enabled !== false;
    // autoMount (default true): discovered extensions mount even without an items[]
    // entry — today's single-bar behaviour. false = OPT-IN only (a fresh dock starts
    // empty; "+ Add extension" / the in-bar picker populate it).
    bar.autoMount = bar.autoMount !== false;
    bar.edge = EDGES.includes(bar.edge) ? bar.edge : 'top';
    bar.align = ALIGNS.includes(bar.align) ? bar.align : 'center';
    bar.layer = LAYERS.includes(bar.layer) ? bar.layer : 'top';
    bar.keyboard = KEYBOARDS.includes(bar.keyboard) ? bar.keyboard : 'none';
    bar.size = Number.isFinite(bar.size) && bar.size >= 0 ? Math.round(bar.size) : 0;
    // Corner radius of the bar surface (px, clamped 0..64). Presets: docks/floating
    // round by default (the GNOME dash look); classic edge bars stay square.
    bar.radius =
        Number.isFinite(bar.radius) && bar.radius >= 0 ? Math.min(64, Math.round(bar.radius)) : 0;
    bar.stack = Number.isInteger(bar.stack) ? bar.stack : 0;
    // Free-placement geometry: non-negative ints; x/y offset, width/height (0 = natural).
    const geom = (v) => (Number.isFinite(v) && v >= 0 ? Math.round(v) : 0);
    bar.x = geom(bar.x);
    bar.y = geom(bar.y);
    bar.width = geom(bar.width);
    bar.height = geom(bar.height);
    bar.reveal = REVEALS.includes(bar.reveal) ? bar.reveal : 'always';
    // Translucency overrides: a number 0..0.8 and a boolean, or null to follow
    // `shell.transparency` / `shell.blur`.
    const tl = barTranslucency(rb);
    bar.transparency = tl.transparency;
    bar.blur = tl.blur;
    bar.length = resolveLength(bar.length);
    bar.margin = resolveMargin(bar.margin);
    bar.exclusive = resolveExclusive(bar, mode);
    bar.items = resolveItems(bar);
    return bar;
}

// The WRITABLE user config path (THESHELL_CONFIG, else XDG `~/.config/theshell/config.json`),
// ensured to exist by seeding from the in-tree default the first time — so the editor never
// writes to the read-only in-tree default or a system config. Returns null if it can't be
// created (editor edits then no-op + log). `selfDir` is the-bar's dir (for the default).
export function ensureUserConfig(selfDir) {
    const target =
        GLib.getenv('THESHELL_CONFIG') ||
        GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);
    if (GLib.file_test(target, GLib.FileTest.EXISTS)) return target;
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(target), 0o755);
        // Seed from the config the bar is actually using (the resolved path: system or
        // in-tree default), NOT a hardcoded file — so the seeded copy contains the same
        // bars the user sees, and an edit targets a bar that exists in it.
        const src = resolveConfigPath(selfDir);
        let json = null;
        if (src && src !== target && GLib.file_test(src, GLib.FileTest.EXISTS)) {
            const [ok, bytes] = GLib.file_get_contents(src);
            if (ok) json = new TextDecoder().decode(bytes);
        }
        if (json === null) json = `${JSON.stringify(builtinFallback(), null, 2)}\n`;
        return GLib.file_set_contents(target, json) ? target : null;
    } catch (e) {
        logError(e, '[config] could not seed the user config for editing');
        return null;
    }
}

// mtime of a file to the microsecond, or null when absent: the race guard for the
// read-modify-write helpers below. Captured before the read and compared just before
// the write; a mismatch means ANOTHER writer (the settings app, a second editor)
// landed in between, and writing would silently drop whatever it changed — for a
// whole-subtree writer that is an unrelated edit gone. The settings app's
// mutateConfig has had the same guard against THIS editor; this closes the other
// direction. Exported so the wallpaper's writers can use the same one.
export function fileMtime(path) {
    try {
        const info = Gio.File.new_for_path(path)
            .query_info('time::modified,time::modified-usec', Gio.FileQueryInfoFlags.NONE, null);
        return `${info.get_attribute_uint64('time::modified')}.${info.get_attribute_uint32('time::modified-usec')}`;
    } catch (e) {
        return null;
    }
}

// Apply an edit to one bar in the RAW config file on disk and write it back (atomically,
// so the FileMonitor sees one clean change and the bar hot-reloads). Edits the raw user
// config — NOT the resolved one — so only the changed field is touched and the user's
// formatting/intent is preserved. Returns true on success. Used by the right-click editor.
export function writeBarEdit(path, barId, changes) {
    if (!path || typeof barId !== 'string') return false;
    try {
        const before = fileMtime(path);
        const [ok, bytes] = GLib.file_get_contents(path);
        if (!ok) return false;
        const raw = JSON.parse(new TextDecoder().decode(bytes));
        if (typeof raw !== 'object' || raw === null || !Array.isArray(raw.bars)) return false;
        const bar = raw.bars.find((b) => b && typeof b === 'object' && b.id === barId);
        if (!bar) {
            log(`[config] writeBarEdit: no bar '${barId}' in ${path}`);
            return false;
        }
        Object.assign(bar, changes);
        if (fileMtime(path) !== before) {
            log(`[config] writeBarEdit: ${path} changed under us; not overwriting`);
            return false;
        }
        // GLib.file_set_contents writes via a temp file + rename, so the write is atomic
        // and the watcher (which keys on the basename, incl. the rename destination) fires.
        return GLib.file_set_contents(path, `${JSON.stringify(raw, null, 2)}\n`);
    } catch (e) {
        logError(e, `[config] writeBarEdit failed for '${barId}'`);
        return false;
    }
}

// Remove a bar entirely from the on-disk config (the editor's "Delete bar"). Preserves all
// other config values. Returns true if the bar was present and the write succeeded.
export function deleteBar(path, barId) {
    if (!path || typeof barId !== 'string') return false;
    try {
        const mtime = fileMtime(path);
        const [ok, bytes] = GLib.file_get_contents(path);
        if (!ok) return false;
        const raw = JSON.parse(new TextDecoder().decode(bytes));
        if (typeof raw !== 'object' || raw === null || !Array.isArray(raw.bars)) return false;
        const before = raw.bars.length;
        raw.bars = raw.bars.filter((b) => !(b && typeof b === 'object' && b.id === barId));
        if (raw.bars.length === before) {
            log(`[config] deleteBar: no bar '${barId}' in ${path}`);
            return false;
        }
        if (fileMtime(path) !== mtime) {
            log(`[config] deleteBar: ${path} changed under us; not overwriting`);
            return false;
        }
        return GLib.file_set_contents(path, `${JSON.stringify(raw, null, 2)}\n`);
    } catch (e) {
        logError(e, `[config] deleteBar failed for '${barId}'`);
        return false;
    }
}

// length: 'fill' | 'fit' | '<n>%' | '<n>px' (anything else → 'fill').
function resolveLength(len) {
    if (len === 'fill' || len === 'fit') return len;
    if (typeof len === 'string' && /^\d+(%|px)$/.test(len)) return len;
    return 'fill';
}

// margin: int (all sides) or { top, right, bottom, left }; missing sides → 0.
function resolveMargin(m) {
    const side = (v) => (Number.isFinite(v) && v >= 0 ? Math.round(v) : 0);
    if (Number.isFinite(m)) {
        const v = side(m);
        return { top: v, right: v, bottom: v, left: v };
    }
    if (typeof m === 'object' && m !== null) {
        return { top: side(m.top), right: side(m.right), bottom: side(m.bottom), left: side(m.left) };
    }
    return { top: 0, right: 0, bottom: 0, left: 0 };
}

// exclusive: 'auto' | 'respect' | 'ignore' | int. CRITICAL coercion: wlr exclusive zones
// are inherently FULL-EDGE — a non-`fill` bar can't reserve only its own width, and
// smithay's anchor match reserves the PERPENDICULAR edge for a partial anchor (layer.rs
// matches LEFT before TOP). So a reserve request on a non-fill bar is structurally broken;
// coerce it to 'respect' (positioned in the free zone, reserves nothing) with a log.
function resolveExclusive(bar, mode) {
    let ex = bar.exclusive;
    if (ex !== 'auto' && ex !== 'respect' && ex !== 'ignore' && !Number.isInteger(ex)) {
        ex = MODES[mode].exclusive ?? 'auto';
    }
    const reserves = ex === 'auto' || (Number.isInteger(ex) && ex > 0);
    if (bar.length !== 'fill' && reserves) {
        log(
            `[config] bar '${bar.id}': exclusive reservation only works with length:'fill' ` +
                `(wlr zones are full-edge); using 'respect' instead`
        );
        return 'respect';
    }
    return ex;
}

// items: array of placed widget instances. Absent → null (host mounts all discovered
// extensions at their default slot — reproduces today's behaviour). Present → validated.
// Bounds for a fixed-size spacer (px along the bar axis). A grow spacer ignores this.
const SPACER_MIN = 1;
const SPACER_MAX = 4096;

function resolveItems(bar) {
    if (!Array.isArray(bar.items)) return null;
    const out = [];
    let spacerSeq = 0; // for synthesizing stable ids on unlabelled spacers
    for (const it of bar.items) {
        if (typeof it !== 'object' || it === null) {
            log(`[config] bar '${bar.id}': non-object item; skipping it`);
            continue;
        }
        // A spacer is empty flex/space — no uuid, doesn't mount an extension. Everything else
        // is an extension (the default) and still requires a uuid.
        if (it.type === 'spacer') {
            const grow = it.grow !== false; // default: grow to eat all slack
            const rawSize = Number.isFinite(it.size) ? it.size : 32;
            const hasId = typeof it.id === 'string' && it.id;
            const spacer = {
                type: 'spacer',
                slot: SLOTS.includes(it.slot) ? it.slot : 'start',
                order: Number.isInteger(it.order) ? it.order : 0,
                grow,
                size: Math.max(SPACER_MIN, Math.min(SPACER_MAX, Math.round(rawSize))),
            };
            // Synthesize a fallback id only for unnamed spacers, and only bump the counter
            // then — so adding/removing a NAMED spacer never shifts another's auto-id.
            // NON-ENUMERABLE: both editors write whole resolved items[] arrays back to the
            // raw config, and a persisted "spacer-N" would collide with the next unnamed
            // spacer's synthesized id. Hidden from JSON.stringify, readable as `.id`.
            if (hasId) spacer.id = it.id;
            else Object.defineProperty(spacer, 'id', { value: `spacer-${spacerSeq}`, enumerable: false });
            out.push(spacer);
            if (!hasId) spacerSeq += 1;
            continue;
        }
        if (typeof it.uuid !== 'string' || !it.uuid) {
            log(`[config] bar '${bar.id}': item without a uuid; skipping it`);
            continue;
        }
        const slot = SLOTS.includes(it.slot) ? it.slot : null; // null → manifest default
        out.push({
            type: 'extension',
            uuid: it.uuid,
            slot,
            // null → fall back to the manifest order (a slot-only override must NOT snap to 0).
            order: Number.isInteger(it.order) ? it.order : null,
            enabled: it.enabled !== false,
            instanceId: typeof it.instanceId === 'string' && it.instanceId ? it.instanceId : `${bar.id}::${it.uuid}`,
            settings: typeof it.settings === 'object' && it.settings !== null ? it.settings : {},
        });
    }
    return out;
}
