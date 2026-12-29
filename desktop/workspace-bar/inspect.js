// Read-only D-Bus inspection for workspace-bar (`org.workspacedesktop.Bar1`).
//
// Exposes live bar instances, their mounted/disabled/quarantined extensions,
// and fault-ledger strike counts. Extension `settings` blobs and raw exception
// strings are omitted so private configuration and paths never cross D-Bus.

import Gio from 'gi://Gio';

export const BAR_INSPECT_PATH = '/org/workspacedesktop/Bar';
export const BAR_INSPECT_IFACE = 'org.workspacedesktop.Bar1';

export const BAR_INSPECT_XML = `
<node>
  <interface name="org.workspacedesktop.Bar1">
    <method name="Inspect">
      <arg type="s" direction="out" name="json"/>
    </method>
  </interface>
</node>`;

const SLOT_ORDER = { start: 0, center: 1, end: 2 };
const VALID_SLOTS = new Set(['start', 'center', 'end']);
const VALID_CODES = new Set(['crashed', 'slow', 'load-failed', 'quarantined']);
const VALID_MODES = new Set(['bar', 'dock', 'floating', 'free']);

/**
 * Map a raw fault-ledger reason string to a fixed non-sensitive status code.
 */
export function classifyQuarantineCode(reason) {
    if (!reason || typeof reason !== 'string') return 'quarantined';
    const r = reason.trim().toLowerCase();
    if (VALID_CODES.has(r)) return r;
    // Match structured prefixes produced by extensions.js before scanning
    // arbitrary exception messages, which may contain words like "callback".
    if (r === 'load failed' || r.startsWith('load failed:')
        || r === 're-enable failed' || r.startsWith('re-enable failed:')) {
        return 'load-failed';
    }
    if (r.startsWith('crashed')) return 'crashed';
    if (r.includes('crash')) return 'crashed';
    if (r.includes('slow') || r.includes('jank') || r.includes('block') || r.includes('hang') || r.includes('held') || r.includes('callback')) return 'slow';
    if (r.includes('load') || r.includes('re-enable')) return 'load-failed';
    return 'quarantined';
}

/**
 * Preserve resolved `{ top, right, bottom, left }` margin objects or numeric shorthand.
 */
export function normalizeMargin(margin) {
    if (margin && typeof margin === 'object') {
        return {
            top: Number.isFinite(margin.top) ? margin.top : 0,
            right: Number.isFinite(margin.right) ? margin.right : 0,
            bottom: Number.isFinite(margin.bottom) ? margin.bottom : 0,
            left: Number.isFinite(margin.left) ? margin.left : 0,
        };
    }
    const n = Number.isFinite(margin) ? margin : 0;
    return { top: n, right: n, bottom: n, left: n };
}

export const EXTENSION_SOURCES = new Set(['builtin', 'system', 'extra', 'user', 'unknown']);

/**
 * Classify an extension directory into its root provenance category using the
 * host's precedence order (builtin < system < extra < user), or 'unknown' when
 * no directory exists or it falls outside every configured root.
 */
export function classifyExtensionSource(dir, { builtinDir = '', systemDirs = [], extraRoots = [], userDir = '' } = {}) {
    if (typeof dir !== 'string' || !dir) return 'unknown';
    const roots = [];
    if (builtinDir) roots.push([builtinDir, 'builtin']);
    for (const r of systemDirs) if (r) roots.push([r, 'system']);
    for (const r of extraRoots) if (r) roots.push([r, 'extra']);
    if (userDir) roots.push([userDir, 'user']);
    for (let i = roots.length - 1; i >= 0; i--) {
        const [root, kind] = roots[i];
        if (dir === root || dir.startsWith(`${root}/`)) return kind;
    }
    return 'unknown';
}

/**
 * Every extension a bar knows: mounted, on disk but hidden, or only placed in the
 * config. `slot` and `order` say where it is, else where the config or its manifest
 * wants it, else null. The bar's editor (listExtensions) and Bar1.Inspect both use this.
 */
export function hostExtensions({ exts, knownDirs, placement, names, optIn, autoMount }) {
    return [...new Set([...exts.keys(), ...knownDirs.keys(), ...placement.keys()])].map((uuid) => {
        const e = exts.get(uuid);
        const p = placement.get(uuid);
        return {
            uuid,
            name: e?.manifest.name || names.get(uuid) || uuid,
            mounted: !!e,
            // An unlisted extension that doesn't auto-mount here (opt-in bar, or
            // opt-in manifest) reads as NOT on the bar, so the "+ Add extension"
            // palette offers it.
            enabled: p ? p.enabled : (autoMount && !optIn.has(uuid)) || !!e,
            slot: e?.mountedSlot || p?.slot || e?.manifest.position || null,
            order: e?.widget._barOrder ?? p?.order ?? e?.manifest.order ?? null,
        };
    });
}

/**
 * Read-only records for Bar1.Inspect. An extension without a place keeps null
 * there instead of a made-up default.
 */
export function collectHostExtensionInspect(host, { loading, ledger, roots }) {
    return hostExtensions(host).map((ext) => {
        const { uuid } = ext;
        const st = ledger ? ledger.strikes(uuid) : { hard: 0, soft: 0, quarantined: false, reason: '' };
        return {
            ...ext,
            loading: loading.has(uuid),
            source: classifyExtensionSource(host.exts.get(uuid)?.dir ?? host.knownDirs.get(uuid) ?? '', roots),
            quarantined: st.quarantined,
            quarantineCode: st.quarantined ? classifyQuarantineCode(st.reason) : '',
            hardStrikes: st.hard,
            softStrikes: st.soft,
        };
    });
}

/** One live bar for buildBarInspection. */
export function inspectBar({ key, cfg, home, win, host }) {
    return {
        key,
        id: cfg.id,
        connector: home.connector,
        orphanOf: home.orphanOf,
        edge: cfg.edge,
        mode: cfg.mode,
        length: cfg.length,
        reveal: cfg.reveal,
        size: Number.isFinite(cfg.size) ? cfg.size : 0,
        margin: cfg.margin,
        visible: win.get_visible(),
        ...host.inspectState(),
    };
}

/**
 * Normalize a single extension inspection record into a stable, JSON-safe shape.
 */
export function normalizeExtension(ext) {
    const quarantined = Boolean(ext?.quarantined);
    const mounted = Boolean(ext?.mounted);
    const loading = Boolean(ext?.loading);
    const enabled = ext?.enabled !== false;
    let state = 'disabled';
    if (quarantined) state = 'quarantined';
    else if (mounted) state = 'mounted';
    else if (loading) state = 'loading';
    else if (enabled) state = 'pending';

    return {
        uuid: typeof ext?.uuid === 'string' ? ext.uuid : '',
        name: typeof ext?.name === 'string' && ext.name ? ext.name : (ext?.uuid ?? ''),
        slot: typeof ext?.slot === 'string' && VALID_SLOTS.has(ext.slot) ? ext.slot : null,
        order: Number.isFinite(ext?.order) ? ext.order : null,
        state,
        mounted,
        enabled,
        source: EXTENSION_SOURCES.has(ext?.source) ? ext.source : 'unknown',
        quarantined,
        quarantineCode: quarantined ? classifyQuarantineCode(ext?.quarantineCode ?? ext?.quarantineReason) : '',
        hardStrikes: Number.isFinite(ext?.hardStrikes) ? Math.max(0, ext.hardStrikes) : 0,
        softStrikes: Number.isFinite(ext?.softStrikes) ? Math.max(0, ext.softStrikes) : 0,
    };
}

/**
 * Build a read-only inspection snapshot for the running bar process.
 * Pure function: tested directly without GTK or D-Bus.
 */
export function buildBarInspection(barEntries = [], extras = {}) {
    const bars = [];
    const quarantinedMap = new Map();
    const slotRank = (s) => (s !== null && Object.hasOwn(SLOT_ORDER, s) ? SLOT_ORDER[s] : 9);
    const orderRank = (o) => (Number.isFinite(o) ? o : Number.MAX_SAFE_INTEGER);

    for (const b of barEntries) {
        if (!b || typeof b !== 'object') continue;
        const exts = Array.isArray(b.extensions)
            ? b.extensions.map(normalizeExtension).sort((a, c) =>
                slotRank(a.slot) - slotRank(c.slot)
                || orderRank(a.order) - orderRank(c.order)
                || a.uuid.localeCompare(c.uuid))
            : [];

        for (const e of exts) {
            if (e.quarantined && e.uuid && !quarantinedMap.has(e.uuid)) {
                quarantinedMap.set(e.uuid, {
                    uuid: e.uuid,
                    name: e.name,
                    code: e.quarantineCode,
                    hardStrikes: e.hardStrikes,
                    softStrikes: e.softStrikes,
                });
            }
        }

        bars.push({
            key: String(b.key ?? ''),
            id: String(b.id ?? ''),
            connector: b.connector ? String(b.connector) : null,
            orphanOf: b.orphanOf ? String(b.orphanOf) : null,
            edge: String(b.edge ?? 'top'),
            mode: VALID_MODES.has(b.mode) ? b.mode : 'bar',
            length: String(b.length ?? 'fill'),
            reveal: String(b.reveal ?? 'always'),
            size: Number.isFinite(b.size) ? b.size : 0,
            margin: normalizeMargin(b.margin),
            autoMount: b.autoMount !== false,
            visible: b.visible !== false,
            spacers: Number.isFinite(b.spacers) ? Math.max(0, b.spacers) : 0,
            mountedCount: exts.filter((e) => e.mounted).length,
            extensions: exts,
        });
    }

    if (Array.isArray(extras.quarantined)) {
        for (const q of extras.quarantined) {
            if (!q || typeof q.uuid !== 'string' || !q.uuid) continue;
            if (!quarantinedMap.has(q.uuid)) {
                quarantinedMap.set(q.uuid, {
                    uuid: q.uuid,
                    name: typeof q.name === 'string' && q.name ? q.name : q.uuid,
                    code: classifyQuarantineCode(q.code ?? q.reason),
                    hardStrikes: Number.isFinite(q.hardStrikes) ? Math.max(0, q.hardStrikes) : 0,
                    softStrikes: Number.isFinite(q.softStrikes) ? Math.max(0, q.softStrikes) : 0,
                });
            }
        }
    }

    const orphanChoices = {};
    if (extras.orphanChoices && typeof extras.orphanChoices === 'object') {
        const entries = extras.orphanChoices instanceof Map
            ? [...extras.orphanChoices.entries()]
            : Object.entries(extras.orphanChoices);
        for (const [conn, choice] of entries) {
            if (typeof conn === 'string' && typeof choice === 'string') {
                orphanChoices[conn] = choice;
            }
        }
    }

    return {
        version: 1,
        barCount: bars.length,
        bars,
        quarantined: [...quarantinedMap.values()].sort((a, b) => a.uuid.localeCompare(b.uuid)),
        orphanChoices,
    };
}

/**
 * Export `org.workspacedesktop.Bar1` on the application's session D-Bus connection.
 * Returns a cleanup callback that unexports the object.
 */
export function exportBarInspector(app, getSnapshot) {
    const conn = app?.get_dbus_connection?.();
    if (!conn) return () => {};
    const path = app.get_dbus_object_path?.() || BAR_INSPECT_PATH;
    const service = {
        Inspect() {
            try {
                return JSON.stringify(getSnapshot());
            } catch (e) {
                logError(e, 'workspace-bar: Bar1.Inspect failed');
                return JSON.stringify({ version: 1, error: 'inspect failed', barCount: 0, bars: [], quarantined: [] });
            }
        },
    };
    const exported = Gio.DBusExportedObject.wrapJSObject(BAR_INSPECT_XML, service);
    try {
        exported.export(conn, path);
    } catch (e) {
        logError(e, `workspace-bar: failed to export ${BAR_INSPECT_IFACE} at ${path}`);
        return () => {};
    }
    return () => {
        try { exported.unexport(); } catch (e) { /* already unexported */ }
    };
}
