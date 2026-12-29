// workspace-monitor/lib/state-data: pure builders, parsers, and fallbacks for
// the State page. Kept GTK-free so tests can exercise every branch headlessly.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { resolveBar } from '../../../workspace-bar/config.js';
import { classifyQuarantineCode, normalizeMargin } from '../../../workspace-bar/inspect.js';
import { configCandidates, resolveConfigPath, userConfigPath } from '../../../workspace-theme/config-path.js';

/** Core shell components displayed in the inventory even when currently stopped. */
export const KNOWN_COMPONENTS = [
    { name: 'workspace-core', label: 'Compositor', kind: 'rust', busName: 'org.workspacedesktop.Core', unit: 'workspace-compositor.service' },
    { name: 'workspace-bar', label: 'Bars & Docks', kind: 'js', busName: 'org.workspacedesktop.Bar', unit: 'workspace-bar.service' },
    { name: 'workspace-grid', label: 'App Grid', kind: 'js', busName: 'org.workspacedesktop.Grid', unit: 'on-demand' },
    { name: 'workspace-wallpaper', label: 'Wallpaper', kind: 'js', busName: 'org.workspacedesktop.Wallpaper', unit: 'workspace-wallpaper.service' },
    { name: 'workspace-widgets', label: 'Desktop Widgets', kind: 'js', busName: null, unit: 'workspace-widgets.service' },
    { name: 'workspace-notifications', label: 'Notifications', kind: 'js', busName: 'org.workspacedesktop.Notifications', unit: 'workspace-notifications.service' },
    { name: 'workspace-shot', label: 'Screenshot & Record', kind: 'js', busName: 'org.workspacedesktop.Shot', unit: 'on-demand' },
    { name: 'workspace-portal', label: 'Desktop Portal', kind: 'js', busName: 'org.freedesktop.impl.portal.desktop.workspace', unit: 'on-demand' },
    { name: 'workspace-xsettings', label: 'XSettings', kind: 'rust', busName: null, unit: 'workspace-xsettings.service' },
    { name: 'xwayland-satellite', label: 'X11 Bridge', kind: 'x11', busName: null, unit: 'workspace-xwayland.service' },
    { name: 'Xwayland', label: 'X Server', kind: 'x11', busName: null, unit: 'workspace-xwayland.service' },
    { name: 'workspace-resolver', label: 'DNS Forwarder', kind: 'rust', busName: null, unit: 'system' },
];

/**
 * Build a UTF-16 code-unit index -> Unicode code-point offset lookup function
 * for GTK TextBuffer iterators. Fast-paths to identity when no surrogate pairs
 * exist in `text`.
 */
export function utf16ToCharMapper(text) {
    if (!text || !/[\uD800-\uDFFF]/.test(text)) return (idx) => idx;
    const map = new Int32Array(text.length + 1);
    let cp = 0;
    for (let i = 0; i < text.length; ) {
        map[i] = cp;
        const code = text.charCodeAt(i);
        if (code >= 0xD800 && code <= 0xDBFF && i + 1 < text.length) {
            const low = text.charCodeAt(i + 1);
            if (low >= 0xDC00 && low <= 0xDFFF) {
                map[i + 1] = cp;
                i += 2;
                cp += 1;
                continue;
            }
        }
        i += 1;
        cp += 1;
    }
    map[text.length] = cp;
    return (idx) => {
        if (idx <= 0) return 0;
        if (idx >= text.length) return cp;
        return map[idx];
    };
}

/**
 * Read a bounded regular UTF-8 file, returning null on missing, non-regular, or
 * oversized files.
 */
export function readBoundedText(path, maxBytes = 512 * 1024) {
    try {
        const file = Gio.File.new_for_path(path);
        const info = file.query_info('standard::type,standard::size', Gio.FileQueryInfoFlags.NONE, null);
        if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_size() > maxBytes) return null;
        const [ok, bytes] = GLib.file_get_contents(path);
        return ok ? new TextDecoder('utf-8', { fatal: false }).decode(bytes) : null;
    } catch (e) {
        return null;
    }
}

export function readJsonSafe(path, maxBytes = 512 * 1024) {
    const text = readBoundedText(path, maxBytes);
    if (text === null) return null;
    try {
        return JSON.parse(text);
    } catch (e) {
        return null;
    }
}

/** Whether a sampled process is the desktop widget host (`widgets.js`, not preview `render.js` or `cli.js`). */
export function isWidgetHostProcess(proc) {
    if (!proc || proc.name !== 'workspace-widgets') return false;
    if (!Array.isArray(proc.argv) || proc.argv.length === 0) return false;
    return proc.argv.some((a) => typeof a === 'string' && /(?:^|\/)workspace-widgets\/widgets\.js$/.test(a));
}

/** Whether the desktop widget host process is running. */
export function isWidgetHostRunning(procs = []) {
    return procs.some(isWidgetHostProcess);
}

/** Text that is the same for the same data. D-Bus dictionaries come with their keys in any order. */
export function sameText(data) {
    return JSON.stringify(data, (_key, v) => (v && typeof v === 'object' && !Array.isArray(v)
        ? Object.fromEntries(Object.keys(v).sort().map((k) => [k, v[k]])) : v));
}

/**
 * Merge live sampled processes with owned session D-Bus names into a complete
 * shell component inventory. Uses live Grid1 phase when available so an opened
 * pre-warmed grid no longer stays marked pre-warmed.
 */
export function buildComponentInventory(procs = [], busNames = [], { gridData = null } = {}) {
    const busSet = new Set(busNames);
    const byName = new Map();
    for (const p of procs) {
        // The Core's helpers live for a moment. They are no components, and a row
        // that comes and goes would rebuild the card each time.
        if (!p || p.isShared || p.helper) continue;
        const list = byName.get(p.name) ?? [];
        list.push(p);
        byName.set(p.name, list);
    }

    const knownNames = new Set(KNOWN_COMPONENTS.map((c) => c.name));
    const rows = [];

    const sumReadablePss = (matches) => {
        const readable = matches.filter((m) => m.pssKb !== null && m.pssKb !== undefined);
        return readable.length > 0 ? readable.reduce((s, m) => s + m.pssKb, 0) : null;
    };
    const sumReadablePrivate = (matches) => {
        const readable = matches.filter((m) => m.privateKb !== null && m.privateKb !== undefined);
        return readable.length > 0 ? readable.reduce((s, m) => s + m.privateKb, 0) : null;
    };

    for (const spec of KNOWN_COMPONENTS) {
        const rawMatches = byName.get(spec.name) ?? [];
        const matches = spec.name === 'workspace-widgets' ? rawMatches.filter(isWidgetHostProcess) : rawMatches;
        const busOwned = spec.busName ? busSet.has(spec.busName) : null;
        if (matches.length > 0) {
            let status = matches.every((m) => m.role === 'pre-warmed') ? 'pre-warmed' : 'loaded';
            if (spec.name === 'workspace-grid' && gridData?.source === 'live') {
                status = gridData.phase === 'pre-warmed' ? 'pre-warmed' : 'loaded';
            }
            rows.push({
                name: spec.name,
                label: spec.label,
                kind: spec.kind,
                status,
                pids: matches.map((m) => m.pid),
                busName: spec.busName,
                busOwned,
                pssKb: sumReadablePss(matches),
                privateKb: sumReadablePrivate(matches),
                unit: matches[0].unit || spec.unit,
                stale: matches.some((m) => m.stale),
            });
        } else {
            rows.push({
                name: spec.name,
                label: spec.label,
                kind: spec.kind,
                status: busOwned ? 'loaded' : 'stopped',
                pids: [],
                busName: spec.busName,
                busOwned,
                pssKb: null,
                privateKb: null,
                unit: spec.unit,
                stale: false,
            });
        }
    }

    // Include any active on-demand components (for example workspace-settings, workspace-scratch).
    for (const [name, matches] of byName.entries()) {
        if (knownNames.has(name)) continue;
        rows.push({
            name,
            label: matches[0].role || 'active',
            kind: matches[0].kind || 'other',
            status: matches.every((m) => m.role === 'pre-warmed') ? 'pre-warmed' : 'loaded',
            pids: matches.map((m) => m.pid),
            busName: null,
            busOwned: null,
            pssKb: sumReadablePss(matches),
            privateKb: sumReadablePrivate(matches),
            unit: matches[0].unit || 'on-demand',
            stale: matches.some((m) => m.stale),
        });
    }

    return rows;
}

const VALID_BAR_SLOTS = new Set(['start', 'center', 'end']);

/**
 * Fallback bar summary built from config.json and faults.json when the running
 * workspace-bar predates org.workspacedesktop.Bar1.Inspect or is stopped.
 */
export function buildBarFallback(configObj, faultsObj, busOwned = false) {
    const faultExt = (faultsObj && typeof faultsObj.ext === 'object' && faultsObj.ext) || {};
    const quarantined = [];
    for (const [uuid, rec] of Object.entries(faultExt)) {
        if (rec && rec.quarantined) {
            quarantined.push({
                uuid,
                name: uuid,
                code: classifyQuarantineCode(rec.lastReason),
                hardStrikes: Number.isFinite(rec.hard) ? rec.hard : 0,
                softStrikes: Number.isFinite(rec.soft) ? rec.soft : 0,
            });
        }
    }

    const rawBars = Array.isArray(configObj?.bars) ? configObj.bars : [];
    const bars = [];
    for (const rb of rawBars) {
        const b = resolveBar(rb);
        if (!b || !b.enabled) continue;
        const items = Array.isArray(b.items) ? b.items : [];
        let spacers = 0;
        const extensions = [];
        for (const it of items) {
            if (!it || typeof it !== 'object') continue;
            if (it.type === 'spacer') {
                spacers += 1;
                continue;
            }
            if (typeof it.uuid !== 'string' || !it.uuid) continue;
            const rec = Object.hasOwn(faultExt, it.uuid) ? faultExt[it.uuid] : null;
            const q = !!(rec && rec.quarantined);
            const enabled = it.enabled !== false;
            extensions.push({
                uuid: it.uuid,
                name: it.uuid.replace(/@workspace$/, ''),
                slot: typeof it.slot === 'string' && VALID_BAR_SLOTS.has(it.slot) ? it.slot : null,
                order: Number.isFinite(it.order) ? it.order : null,
                state: q ? 'quarantined' : (enabled ? (busOwned ? 'configured' : 'stopped') : 'disabled'),
                mounted: false,
                enabled,
                source: 'config',
                quarantined: q,
                quarantineCode: q ? classifyQuarantineCode(rec.lastReason) : '',
                hardStrikes: Number.isFinite(rec?.hard) ? rec.hard : 0,
                softStrikes: Number.isFinite(rec?.soft) ? rec.soft : 0,
            });
        }
        bars.push({
            key: `${b.id}@${b.output || 'primary'}`,
            id: b.id,
            connector: b.output || 'primary',
            orphanOf: null,
            edge: b.edge,
            mode: b.mode,
            length: b.length,
            reveal: b.reveal,
            size: b.size,
            margin: normalizeMargin(b.margin),
            autoMount: b.autoMount,
            visible: busOwned,
            spacers,
            // Config fallback cannot prove runtime mounting; stopped bars mount 0.
            mountedCount: 0,
            configuredCount: extensions.filter((e) => e.enabled && !e.quarantined).length,
            extensions,
        });
    }

    return {
        version: 1,
        source: busOwned ? 'config-fallback' : 'stopped',
        barCount: bars.length,
        bars,
        quarantined,
        orphanChoices: {},
    };
}

/**
 * Fallback app-grid summary when Grid1.Inspect is unavailable (stopped or older build).
 */
export function buildGridFallback(layoutObj, proc = null, busOwned = false) {
    let folderCount = 0;
    let folderAppTotal = 0;
    if (layoutObj && typeof layoutObj.folders === 'object' && layoutObj.folders) {
        for (const f of Object.values(layoutObj.folders)) {
            if (!f || typeof f !== 'object') continue;
            folderCount += 1;
            if (Array.isArray(f.apps)) folderAppTotal += f.apps.length;
        }
    }
    const loaded = Boolean(proc || busOwned);
    const phase = !loaded ? 'not-loaded' : (proc?.role === 'pre-warmed' ? 'pre-warmed' : 'running');
    return {
        version: 1,
        source: loaded ? 'state-fallback' : 'stopped',
        loaded,
        phase,
        visible: false,
        sort: typeof layoutObj?.sort === 'string' ? layoutObj.sort : 'alpha',
        appCount: null,
        folderCount,
        folderAppTotal,
        pageCount: null,
        currentPage: null,
        shape: null,
        keepLoaded: null,
        lowMemory: null,
        idleExitScheduled: null,
    };
}

/**
 * Parse `AgentWorkspaces1.Request('list', '', '')` TSV lines (`id\tWxH\tstate`).
 */
export function parseAgentListText(text) {
    if (!text || typeof text !== 'string') return [];
    const out = [];
    for (const raw of text.split('\n')) {
        const line = raw.trim();
        if (!line) continue;
        const [id, size, state] = line.split('\t');
        if (!id) continue;
        out.push({
            id: id.trim(),
            size: (size ?? '').trim(),
            state: (state ?? '').trim() || 'unknown',
        });
    }
    return out;
}

/**
 * Read placed desktop widgets from `$XDG_CONFIG_HOME/workspace/widgets/desktop`.
 * Placement files written by workspace-widgets use grid coordinates:
 * `{ output, monitor?, column, row, columns, rows }`.
 */
export function readDesktopWidgets(
    configRoot = GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'widgets']),
    dataRoot = GLib.build_filenamev([GLib.get_user_data_dir(), 'workspace', 'widgets']),
    builtinRoot = null
) {
    const desktopDir = GLib.build_filenamev([configRoot, 'desktop']);
    const out = [];
    let dir;
    try {
        dir = GLib.Dir.open(desktopDir, 0);
    } catch (e) {
        return out;
    }
    try {
        let name;
        while ((name = dir.read_name()) !== null) {
            if (!name.endsWith('.json')) continue;
            const id = name.slice(0, -5);
            const place = readJsonSafe(GLib.build_filenamev([desktopDir, name]), 64 * 1024);
            if (!place || typeof place !== 'object') continue;
            const manifest = readJsonSafe(GLib.build_filenamev([dataRoot, id, 'widget.json']), 64 * 1024)
                ?? (builtinRoot ? readJsonSafe(GLib.build_filenamev([builtinRoot, id, 'widget.json']), 64 * 1024) : null);
            out.push({
                id,
                name: typeof manifest?.name === 'string' && manifest.name ? manifest.name : id,
                output: typeof place.output === 'string' && place.output ? place.output : 'primary',
                monitor: typeof place.monitor === 'string' && place.monitor ? place.monitor : null,
                column: Number.isInteger(place.column) ? place.column : null,
                row: Number.isInteger(place.row) ? place.row : null,
                columns: Number.isInteger(place.columns) ? place.columns : null,
                rows: Number.isInteger(place.rows) ? place.rows : null,
            });
        }
    } finally {
        dir.close();
    }
    out.sort((a, b) => a.name.localeCompare(b.name));
    return out;
}

/** Overview1 numeric stage to readable label. */
export function overviewStageName(stage) {
    if (stage === 0) return 'Hidden';
    if (stage === 1) return 'Window Picker';
    if (stage === 2) return 'App Grid';
    return stage === null || stage === undefined ? 'Unknown' : `Stage ${stage}`;
}

/**
 * Prepare a config or state document for display and clipboard copy.
 * JSON files are pretty-printed for display while copyText preserves raw bytes
 * decoded from disk so large integers and duplicate keys stay intact.
 */
export function prepareConfigDocument(raw, kind) {
    if (kind === 'json') {
        try {
            const parsed = JSON.parse(raw);
            return { ok: true, displayText: `${JSON.stringify(parsed, null, 2)}\n`, copyText: raw, error: null };
        } catch (e) {
            return { ok: false, displayText: raw, copyText: raw, error: e?.message ?? 'Invalid JSON' };
        }
    }
    return { ok: true, displayText: raw, copyText: raw, error: null };
}

/** Format Core1.IdleStatus (`[screenApp, canSuspend, sleepBlocker, inactive]`) for display. */
export function formatIdleStatus(idle) {
    if (!Array.isArray(idle)) return 'No wake blocker';
    const parts = [];
    if (idle[0]) parts.push(`Screen awake (${String(idle[0])})`);
    if (idle[2]) parts.push(String(idle[2]));
    return parts.length ? parts.join(' · ') : 'No wake blocker';
}

/** Extension strikes in words: '1 crash, 2 slow', or '' without any. */
export function formatStrikes(crashes, slow) {
    const parts = [];
    if (crashes > 0) parts.push(`${crashes} ${crashes === 1 ? 'crash' : 'crashes'}`);
    if (slow > 0) parts.push(`${slow} slow`);
    return parts.join(', ');
}

/**
 * The frame rate for the State page. The Core publishes its figures only while it
 * draws, so on a still screen the last rate would stay forever. 'idle' when no frame
 * came between two looks at least a second apart. A signal can cause a look sooner,
 * and the Core publishes four times a second at most.
 */
export function createFrameRate(now = () => GLib.get_monotonic_time() / 1e6) {
    let frames = null;
    let since = 0;
    return (stats) => {
        if (stats.frames_total !== frames) {
            frames = stats.frames_total;
            since = now();
        }
        return now() - since >= 1 ? 'idle' : `${Number(stats.fps ?? 0).toFixed(1)} fps`;
    };
}

/**
 * Resolve Workspace's config and state file paths, honoring the documented
 * WORKSPACE_CONFIG, WORKSPACE_THEME, WORKSPACE_DISPLAYS, and WORKSPACE_WORKSPACES
 * environment overrides.
 */
export function workspaceFileEntries({
    getenv = (k) => GLib.getenv(k),
    configDir = GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace']),
    stateDir = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace']),
    resolveConfig = () => resolveConfigPath(),
    fallbackConfig = () => userConfigPath(),
} = {}) {
    const rawConfigPath = resolveConfig() || fallbackConfig();
    const configPath = rawConfigPath ? Gio.File.new_for_path(rawConfigPath).get_path() : rawConfigPath;
    const displaysPath = getenv('WORKSPACE_DISPLAYS') || GLib.build_filenamev([configDir, 'displays.json']);
    const workspacesPath = getenv('WORKSPACE_WORKSPACES') || GLib.build_filenamev([configDir, 'workspaces.json']);
    const scratchPath = GLib.build_filenamev([configDir, 'scratch.json']);
    const themePath = getenv('WORKSPACE_THEME') || GLib.build_filenamev([configDir, 'theme.css']);
    return [
        { id: 'config', name: 'config.json', group: 'Config', kind: 'json', path: configPath, desc: 'Shell, bars, input, appearance' },
        { id: 'displays', name: 'displays.json', group: 'Config', kind: 'json', path: displaysPath, desc: 'Monitor layout, scale, primary' },
        { id: 'workspaces', name: 'workspaces.json', group: 'Config', kind: 'json', path: workspacesPath, desc: 'Workspace policy and layouts' },
        { id: 'scratch', name: 'scratch.json', group: 'Config', kind: 'json', path: scratchPath, desc: 'Scratch cleanup folders and timers' },
        { id: 'theme', name: 'theme.css', group: 'Config', kind: 'css', path: themePath, desc: 'Active user CSS theme' },
        { id: 'bar-faults', name: 'bar/faults.json', group: 'State', kind: 'json', path: GLib.build_filenamev([stateDir, 'bar', 'faults.json']), desc: 'Bar extension strikes and quarantines' },
        { id: 'grid-layout', name: 'grid/layout.json', group: 'State', kind: 'json', path: GLib.build_filenamev([stateDir, 'grid', 'layout.json']), desc: 'App grid sort, order, folders' },
    ];
}

/** Paths to watch for live config/state reloads (includes all config.json candidates). */
export function workspaceWatchList(entries, candidates = configCandidates()) {
    return [...new Set([...candidates, ...entries.map((e) => e.path)].filter(Boolean))];
}

/** Validate a Bar1.Inspect JSON reply, rejecting inspector error payloads before marking live. */
export function parseBarInspectReply(json) {
    const data = JSON.parse(json);
    if (!data || typeof data !== 'object' || Array.isArray(data) || data.error || !Array.isArray(data.bars)) {
        throw new Error(data?.error ? `Bar1.Inspect: ${data.error}` : 'Bar1.Inspect: invalid reply');
    }
    return { ...data, source: 'live' };
}

/** Validate a Grid1.Inspect JSON reply, rejecting inspector error payloads before marking live. */
export function parseGridInspectReply(json) {
    const data = JSON.parse(json);
    if (!data || typeof data !== 'object' || Array.isArray(data) || data.error || typeof data.phase !== 'string') {
        throw new Error(data?.error ? `Grid1.Inspect: ${data.error}` : 'Grid1.Inspect: invalid reply');
    }
    return { ...data, source: 'live' };
}

/** Summarize agent workspace list + lock state without turning an unavailable list into 0 runs. */
export function summarizeAgentWorkspaces({ runs, lockState, listError = null }) {
    const locked = Boolean(lockState?.locked);
    const hasRuns = Array.isArray(runs);
    if (!hasRuns) {
        return {
            hasRuns: false,
            locked,
            liveCount: 0,
            totalCount: 0,
            badgeText: locked ? 'Locked · list unavailable' : 'List unavailable',
            tone: locked ? 'warn' : 'muted',
            emptyText: listError ? `Agent run list unavailable (${listError}).` : 'Agent run list unavailable.',
        };
    }
    const totalCount = runs.length;
    const liveCount = runs.filter((r) => r?.state === 'live').length;
    const hasFailed = runs.some((r) => r?.state === 'cleanup-failed');
    let badgeText;
    if (locked) {
        badgeText = `Locked · ${totalCount} run${totalCount === 1 ? '' : 's'}`;
    } else if (totalCount === 0) {
        badgeText = '0 live runs';
    } else if (liveCount === totalCount) {
        badgeText = `${liveCount} live run${liveCount === 1 ? '' : 's'}`;
    } else if (liveCount > 0) {
        badgeText = `${liveCount} live · ${totalCount} run${totalCount === 1 ? '' : 's'}`;
    } else {
        badgeText = `${totalCount} run${totalCount === 1 ? '' : 's'} (0 live)`;
    }
    const tone = locked || hasFailed ? 'warn' : (totalCount > 0 ? 'info' : 'muted');
    return {
        hasRuns: true,
        locked,
        liveCount,
        totalCount,
        badgeText,
        tone,
        emptyText: 'No active hidden agent screens.',
    };
}

/**
 * Coalesce async refreshes so at most one refresh runs for the current active
 * session and bursts of triggers queue a single follow-up instead of cancelling
 * the in-flight batch forever. Calling `cancel()` invalidates any in-flight
 * result when the view hides or tears down.
 */
export function createRefreshCoalescer(runFn, scheduleFollowUp) {
    let session = 0;
    let inFlightSession = null;
    let queued = false;

    const trigger = () => {
        if (inFlightSession === session) {
            queued = true;
            return null;
        }
        const mySession = session;
        inFlightSession = mySession;
        queued = false;
        const isCurrent = () => mySession === session;
        let result;
        try {
            result = Promise.resolve(runFn(isCurrent));
        } catch (e) {
            result = Promise.reject(e);
        }
        return result.finally(() => {
            if (inFlightSession !== mySession) return;
            inFlightSession = null;
            if (queued && mySession === session) {
                queued = false;
                scheduleFollowUp();
            }
        });
    };

    const cancel = () => {
        session += 1;
        queued = false;
    };

    return {
        trigger,
        cancel,
        isInFlight: () => inFlightSession === session,
        hasQueued: () => queued,
    };
}
