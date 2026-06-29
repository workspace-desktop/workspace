// the-bar config — load + resolve the shell config (bars/panels now; more settings later).
//
// The config is STRICT JSON (every consumer — this GJS bar, the Rust core, the bash
// supervisor via jq — parses it with zero extra deps). One file describes every Bar; a
// Bar is ONE layer-shell surface = one edge row. See ../CONFIG.md for the schema.
//
// Reliability (this is OS-grade): the session ALWAYS boots. A missing/empty/unparseable
// config, a too-new version, or a single malformed bar never kills the bar — we drop the
// bad part with a log and fall back to today's single top bar.

import GLib from 'gi://GLib';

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
        keyboard: 'none',
        layer: 'top',
    },
    // Free strip/widget, allowed to overlap (reserves nothing, ignores other bars).
    floating: { length: 'fit', exclusive: 'ignore', size: 0, keyboard: 'none', layer: 'top' },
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
    autohide: false,
    keyboard: 'none',
    stack: 0,
};

const EDGES = ['top', 'bottom', 'left', 'right'];
const ALIGNS = ['start', 'center', 'end'];
const LAYERS = ['background', 'bottom', 'top', 'overlay'];
const KEYBOARDS = ['none', 'on-demand', 'exclusive'];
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
        return builtinFallback();
    }
    if (typeof raw !== 'object' || raw === null) {
        log(`[config] ${path}: not an object; using the built-in default`);
        return builtinFallback();
    }
    // Version gate: a present-but-not-a-non-negative-integer version is suspect (a drifted
    // schema), and a version newer than we understand we must not risk mis-parsing — both
    // fall back rather than guess.
    let version = CONFIG_VERSION;
    if (raw.version !== undefined) {
        if (!Number.isInteger(raw.version) || raw.version < 0) {
            log(`[config] ${path}: invalid version ${JSON.stringify(raw.version)}; using the built-in default`);
            return builtinFallback();
        }
        version = raw.version;
    }
    if (version > CONFIG_VERSION) {
        log(`[config] ${path}: version ${version} > supported ${CONFIG_VERSION}; using the built-in default`);
        return builtinFallback();
    }

    const rawBars = Array.isArray(raw.bars) ? raw.bars : [];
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
    if (bars.length === 0) {
        log(`[config] ${path}: no valid bars; using the built-in default`);
        return builtinFallback();
    }
    tracing(`[config] loaded ${bars.length} bar(s) from ${path}`);
    return { version, bars };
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
    bar.edge = EDGES.includes(bar.edge) ? bar.edge : 'top';
    bar.align = ALIGNS.includes(bar.align) ? bar.align : 'center';
    bar.layer = LAYERS.includes(bar.layer) ? bar.layer : 'top';
    bar.keyboard = KEYBOARDS.includes(bar.keyboard) ? bar.keyboard : 'none';
    bar.size = Number.isFinite(bar.size) && bar.size >= 0 ? Math.round(bar.size) : 0;
    bar.stack = Number.isInteger(bar.stack) ? bar.stack : 0;
    bar.autohide = bar.autohide === true;
    bar.length = resolveLength(bar.length);
    bar.margin = resolveMargin(bar.margin);
    bar.exclusive = resolveExclusive(bar, mode);
    bar.items = resolveItems(bar);
    return bar;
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
function resolveItems(bar) {
    if (!Array.isArray(bar.items)) return null;
    const out = [];
    for (const it of bar.items) {
        if (typeof it !== 'object' || it === null || typeof it.uuid !== 'string' || !it.uuid) {
            log(`[config] bar '${bar.id}': item without a uuid; skipping it`);
            continue;
        }
        const slot = SLOTS.includes(it.slot) ? it.slot : null; // null → manifest default
        out.push({
            uuid: it.uuid,
            slot,
            order: Number.isInteger(it.order) ? it.order : 0,
            enabled: it.enabled !== false,
            instanceId: typeof it.instanceId === 'string' && it.instanceId ? it.instanceId : `${bar.id}::${it.uuid}`,
            settings: typeof it.settings === 'object' && it.settings !== null ? it.settings : {},
        });
    }
    return out;
}
