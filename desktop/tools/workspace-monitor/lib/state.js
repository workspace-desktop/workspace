// workspace-monitor/lib/state: live shell inspector showing component inventory,
// compositor frame timing and flags, live bars and extension health (Bar1.Inspect
// with config fallback), app grid state (Grid1.Inspect with state fallback),
// desktop widgets, active agent workspaces, plus workspaces, windows, and outputs.

import GObject from 'gi://GObject';
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { fmtMb } from './procs.js';
import {
    buildBarFallback,
    buildComponentInventory,
    buildGridFallback,
    createRefreshCoalescer,
    formatIdleStatus,
    isWidgetHostRunning,
    overviewStageName,
    parseAgentListText,
    parseBarInspectReply,
    parseGridInspectReply,
    readDesktopWidgets,
    readJsonSafe,
    summarizeAgentWorkspaces,
} from './state-data.js';
import { configCandidates, resolveConfigPath, userConfigPath, watchPaths } from '../../../workspace-theme/config-path.js';

const CORE_BUS = 'org.workspacedesktop.Core';
const BAR_BUS = 'org.workspacedesktop.Bar';
const GRID_BUS = 'org.workspacedesktop.Grid';
const STATE_POLL_MS = 5000;
const SELF_DIR = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
const BUILTIN_WIDGETS_DIR = GLib.build_filenamev([SELF_DIR, '..', '..', '..', 'workspace-widgets', 'examples']);
const UnixInputStream = (await import('gi://GioUnix').catch(() => null))?.default?.InputStream ?? Gio.UnixInputStream;

function callBus(bus, path, iface, method, args = null, timeoutMs = 2000) {
    return new Promise((resolve, reject) => {
        Gio.DBus.session.call(
            bus, path, iface, method, args, null,
            Gio.DBusCallFlags.NO_AUTO_START, timeoutMs, null,
            (conn, res) => {
                try { resolve(conn.call_finish(res)); } catch (e) { reject(e); }
            }
        );
    });
}

function callAgentFd(action, timeoutMs = 2000) {
    return new Promise((resolve, reject) => {
        Gio.DBus.session.call_with_unix_fd_list(
            CORE_BUS,
            '/org/workspacedesktop/AgentWorkspaces',
            'org.workspacedesktop.AgentWorkspaces1',
            'Request',
            new GLib.Variant('(sss)', [action, '', '']),
            new GLib.VariantType('(h)'),
            Gio.DBusCallFlags.NO_AUTO_START,
            timeoutMs,
            null,
            null,
            (conn, res) => {
                let fd = -1;
                try {
                    const [reply, list] = conn.call_with_unix_fd_list_finish(res);
                    const [handle] = reply.deepUnpack();
                    const fds = list ? list.steal_fds() : [];
                    fd = fds[handle] ?? -1;
                    fds.forEach((v, i) => { if (i !== handle && v >= 0) GLib.close(v); });
                    if (fd < 0) { resolve(''); return; }
                    const stream = new UnixInputStream({ fd, close_fd: true });
                    fd = -1;
                    try {
                        const bytes = stream.read_bytes(65536, null);
                        resolve(new TextDecoder('utf-8', { fatal: false }).decode(bytes.toArray()));
                    } finally {
                        stream.close(null);
                    }
                } catch (e) {
                    if (fd >= 0) {
                        try { GLib.close(fd); } catch (_) { /* ignore */ }
                    }
                    reject(e);
                }
            }
        );
    });
}

export async function readWindows() {
    const v = await callBus(CORE_BUS, '/org/workspacedesktop/Windows', 'org.freedesktop.DBus.Properties', 'Get', new GLib.Variant('(ss)', ['org.workspacedesktop.Windows1', 'Windows']));
    const [inner] = v.deep_unpack();
    return inner.deep_unpack().map((w) => {
        const o = {};
        for (const [k, val] of Object.entries(w)) o[k] = val.deep_unpack();
        return o;
    });
}

export async function readWorkspaces() {
    const v = await callBus(CORE_BUS, '/org/workspacedesktop/Workspaces', 'org.freedesktop.DBus.Properties', 'GetAll', new GLib.Variant('(s)', ['org.workspacedesktop.Workspaces1']));
    const [dict] = v.deep_unpack();
    const o = {};
    for (const [k, val] of Object.entries(dict)) o[k] = val.deep_unpack();
    return o;
}

export async function readOutputs() {
    const v = await callBus(CORE_BUS, '/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1', 'GetState', null);
    const [json] = v.deep_unpack();
    return JSON.parse(json);
}

export async function readCoreProps() {
    const v = await callBus(CORE_BUS, '/org/workspacedesktop/Core', 'org.freedesktop.DBus.Properties', 'GetAll', new GLib.Variant('(s)', ['org.workspacedesktop.Core1']));
    const [dict] = v.deep_unpack();
    const o = {};
    for (const [k, val] of Object.entries(dict)) o[k] = val.deep_unpack();
    return o;
}

export async function readDiagnostics() {
    const v = await callBus(CORE_BUS, '/org/workspacedesktop/Diagnostics', 'org.workspacedesktop.Diagnostics1', 'GetStats', null);
    const [json] = v.deep_unpack();
    return JSON.parse(json);
}

export async function readOverviewStage() {
    const v = await callBus(CORE_BUS, '/org/workspacedesktop/Overview', 'org.freedesktop.DBus.Properties', 'Get', new GLib.Variant('(ss)', ['org.workspacedesktop.Overview1', 'State']));
    const [inner] = v.deep_unpack();
    return inner.deep_unpack();
}

export async function readBusNames() {
    const v = await callBus('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ListNames', null);
    const [names] = v.deep_unpack();
    return names.filter((n) => !n.startsWith(':'));
}

export async function readBarInspect() {
    const v = await callBus(BAR_BUS, '/org/workspacedesktop/Bar', 'org.workspacedesktop.Bar1', 'Inspect', null);
    const [json] = v.deep_unpack();
    return parseBarInspectReply(json);
}

export async function readGridInspect() {
    const v = await callBus(GRID_BUS, '/org/workspacedesktop/Grid', 'org.workspacedesktop.Grid1', 'Inspect', null);
    const [json] = v.deep_unpack();
    return parseGridInspectReply(json);
}

export async function readAgentWorkspaces() {
    const [listRes, lockRes] = await Promise.allSettled([callAgentFd('list'), callAgentFd('lock-state')]);
    const runs = listRes.status === 'fulfilled' ? parseAgentListText(listRes.value) : null;
    const listError = listRes.status === 'rejected' ? (listRes.reason?.message ?? String(listRes.reason)) : null;
    let lockState = null;
    if (lockRes.status === 'fulfilled' && lockRes.value) {
        try { lockState = JSON.parse(lockRes.value); } catch (e) { lockState = null; }
    }
    if (runs === null && lockState === null) throw new Error('AgentWorkspaces1 unavailable');
    return { runs, listError, lockState };
}

function pill(text, tone = 'muted', tooltip = null) {
    const l = new Gtk.Label({ label: text, valign: Gtk.Align.CENTER });
    l.add_css_class('monitor-pill');
    l.add_css_class(`monitor-pill-${tone}`);
    if (tooltip) l.set_tooltip_text(tooltip);
    return l;
}

function kvChip(label, value, tone = null) {
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
    box.add_css_class('monitor-kv');
    const lbl = new Gtk.Label({ label, xalign: 0, css_classes: ['dim-label', 'monitor-kv-label'] });
    const val = new Gtk.Label({ label: String(value), xalign: 0, selectable: true, ellipsize: 3, max_width_chars: 36, css_classes: ['monitor-kv-value'] });
    if (tone) val.add_css_class(`monitor-text-${tone}`);
    box.append(lbl);
    box.append(val);
    return box;
}

function table(columns, rows) {
    const grid = new Gtk.Grid({ column_spacing: 14, row_spacing: 4 });
    grid.add_css_class('monitor-table');
    columns.forEach((c, i) => grid.attach(new Gtk.Label({ label: c, xalign: 0, css_classes: ['dim-label', 'monitor-th'] }), i, 0, 1, 1));
    rows.forEach((r, ri) => r.forEach((cell, ci) => {
        if (cell instanceof Gtk.Widget) {
            grid.attach(cell, ci, ri + 1, 1, 1);
            return;
        }
        const l = new Gtk.Label({ label: String(cell ?? ''), xalign: 0, selectable: true, ellipsize: 3, max_width_chars: 48 });
        grid.attach(l, ci, ri + 1, 1, 1);
    }));
    return grid;
}

function formatJsonSafe(data) {
    try {
        return JSON.stringify(data, null, 2);
    } catch (e) {
        return String(data);
    }
}

function scheduleScrollRestore(entry, vVal, hVal) {
    if (entry.restoreIdle) {
        GLib.source_remove(entry.restoreIdle);
        entry.restoreIdle = 0;
    }
    const apply = () => {
        const vadj = entry.scroller.get_vadjustment();
        const hadj = entry.scroller.get_hadjustment();
        if (vadj) {
            const vMax = Math.max(0, vadj.get_upper() - vadj.get_page_size());
            vadj.set_value(Math.min(vVal, vMax));
        }
        if (hadj) {
            const hMax = Math.max(0, hadj.get_upper() - hadj.get_page_size());
            hadj.set_value(Math.min(hVal, hMax));
        }
    };
    apply();
    entry.restoreIdle = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
        entry.restoreIdle = 0;
        if (!entry.torn && entry.exp.get_parent()) apply();
        return GLib.SOURCE_REMOVE;
    });
}

function jsonExpander(key, title, data, openSet, cache) {
    const syncText = (entry) => {
        const nextText = formatJsonSafe(entry.data);
        if (entry.filled && entry.text === nextText) return false;
        const hadText = entry.filled;
        const vVal = hadText ? entry.scroller.get_vadjustment().get_value() : 0;
        const hVal = hadText ? entry.scroller.get_hadjustment().get_value() : 0;
        entry.filled = true;
        entry.text = nextText;
        entry.tv.get_buffer().set_text(nextText, -1);
        if (hadText && (vVal > 0 || hVal > 0)) scheduleScrollRestore(entry, vVal, hVal);
        return true;
    };

    const existing = cache?.get(key);
    if (existing) {
        const vVal = existing.savedV ?? existing.scroller.get_vadjustment().get_value();
        const hVal = existing.savedH ?? existing.scroller.get_hadjustment().get_value();
        existing.savedV = null;
        existing.savedH = null;
        const parent = existing.exp.get_parent();
        if (parent) parent.remove(existing.exp);
        existing.exp.set_label(title);
        existing.data = data;
        if (existing.exp.get_expanded()) {
            syncText(existing);
            if (vVal > 0 || hVal > 0) scheduleScrollRestore(existing, vVal, hVal);
        } else {
            existing.filled = false;
        }
        return existing.exp;
    }

    const exp = new Gtk.Expander({ label: title, expanded: openSet.has(key) });
    exp.add_css_class('monitor-expander');
    const tv = new Gtk.TextView({
        editable: false,
        cursor_visible: false,
        monospace: true,
        wrap_mode: Gtk.WrapMode.NONE,
        left_margin: 8,
        right_margin: 8,
        top_margin: 6,
        bottom_margin: 6,
    });
    tv.add_css_class('monitor-json-preview');
    const scroller = new Gtk.ScrolledWindow({
        child: tv,
        hexpand: true,
        min_content_height: 120,
        max_content_height: 260,
        propagate_natural_height: true,
    });
    exp.set_child(scroller);
    const entry = { exp, tv, scroller, data, text: null, filled: false, restoreIdle: 0, savedV: null, savedH: null, torn: false };
    if (openSet.has(key)) syncText(entry);
    exp.connect('notify::expanded', () => {
        if (exp.get_expanded()) {
            openSet.add(key);
            syncText(entry);
        } else {
            openSet.delete(key);
        }
    });
    cache?.set(key, entry);
    return exp;
}

function makeCard(title, badgeWidget = null) {
    const card = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10 });
    card.add_css_class('monitor-card');
    const head = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 8 });
    const heading = new Gtk.Label({ label: title, xalign: 0, hexpand: true, css_classes: ['monitor-card-title'] });
    head.append(heading);
    if (badgeWidget) head.append(badgeWidget);
    card.append(head);
    return card;
}

function fmtMargin(m) {
    if (!m || typeof m !== 'object') return `${Number.isFinite(m) ? m : 0}`;
    if (m.top === m.right && m.top === m.bottom && m.top === m.left) return `${m.top}`;
    return `${m.top}/${m.right}/${m.bottom}/${m.left}`;
}

export const StateView = GObject.registerClass(
    class StateView extends Gtk.Box {
        _init() {
            super._init({ orientation: Gtk.Orientation.VERTICAL, spacing: 0 });
            this.torn = false;
            this.active = false;
            this.dirty = true;
            this.latestSample = null;
            this.lastSnapshot = null;
            this.lastBusNames = [];
            this.lastGridData = null;
            this._compStructSig = '';
            this._compRowCells = new Map();
            this.pollTimer = 0;
            this.openExpanders = new Set();
            this.jsonExpanders = new Map();
            this.pathWatcher = null;
            this.refresher = createRefreshCoalescer(
                (isCurrent) => this._runRefresh(isCurrent),
                () => this.scheduleRefresh()
            );

            const bar = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 6 });
            bar.add_css_class('monitor-toolbar');
            const refresh = new Gtk.Button({ icon_name: 'view-refresh-symbolic', tooltip_text: 'Refresh live shell state now' });
            refresh.add_css_class('monitor-tool-btn');
            refresh.connect('clicked', () => this.refresh());
            bar.append(refresh);

            this.stamp = new Gtk.Label({ xalign: 0, css_classes: ['dim-label'], hexpand: true });
            bar.append(this.stamp);

            const copySnap = new Gtk.Button({ label: 'Copy JSON snapshot', tooltip_text: 'Copy the complete live state snapshot as JSON' });
            copySnap.add_css_class('monitor-tool-btn');
            copySnap.connect('clicked', () => this.copySnapshot());
            bar.append(copySnap);

            const inspector = new Gtk.Button({
                label: 'GTK Inspector',
                tooltip_text: 'Open the live GTK Inspector for Workspace Monitor. For another JS component, launch it with GTK_DEBUG=interactive.',
            });
            inspector.add_css_class('monitor-tool-btn');
            inspector.connect('clicked', () => Gtk.Window.set_interactive_debugging(true));
            bar.append(inspector);
            this.append(bar);

            this.content = new Gtk.Box({
                orientation: Gtk.Orientation.VERTICAL,
                spacing: 12,
                margin_top: 10,
                margin_bottom: 14,
                margin_start: 12,
                margin_end: 12,
            });
            this.componentsSlot = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 0 });
            this.dynamicSlot = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
            this.content.append(this.componentsSlot);
            this.content.append(this.dynamicSlot);
            this.append(new Gtk.ScrolledWindow({ vexpand: true, child: this.content }));

            this.subs = [];
            for (const [path, iface, member] of [
                ['/org/workspacedesktop/Windows', 'org.workspacedesktop.Windows1', 'Changed'],
                ['/org/workspacedesktop/Windows', 'org.workspacedesktop.Windows1', 'FocusChanged'],
                ['/org/workspacedesktop/Workspaces', 'org.workspacedesktop.Workspaces1', 'ActiveChanged'],
                ['/org/workspacedesktop/Workspaces', 'org.workspacedesktop.Workspaces1', 'WorkspacesChanged'],
                ['/org/workspacedesktop/Workspaces', 'org.workspacedesktop.Workspaces1', 'LayoutsChanged'],
                ['/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1', 'Changed'],
                ['/org/workspacedesktop/Core', 'org.freedesktop.DBus.Properties', 'PropertiesChanged'],
                ['/org/workspacedesktop/Overview', 'org.workspacedesktop.Overview1', 'StateChanged'],
                ['/org/workspacedesktop/AgentWorkspaces', 'org.workspacedesktop.AgentWorkspaces1', 'Changed'],
            ]) {
                this.subs.push(Gio.DBus.session.signal_subscribe(
                    CORE_BUS, iface, member, path, null,
                    Gio.DBusSignalFlags.NONE, () => this.scheduleRefresh()
                ));
            }

            const stateRoot = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace']);
            this.pathWatcher = watchPaths(
                () => [
                    ...configCandidates(),
                    GLib.build_filenamev([stateRoot, 'bar', 'faults.json']),
                    GLib.build_filenamev([stateRoot, 'grid', 'layout.json']),
                ],
                () => this.scheduleRefresh(),
                { delayMs: 250 }
            );
        }

        /** Only perform D-Bus queries and widget rebuilds while the State page is visible. */
        setActive(on) {
            const next = Boolean(on);
            if (next === this.active) return;
            this.active = next;
            if (next) {
                this.renderComponents(true);
                this.refresh();
                if (!this.pollTimer) {
                    this.pollTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, STATE_POLL_MS, () => {
                        if (this.torn || !this.active) { this.pollTimer = 0; return GLib.SOURCE_REMOVE; }
                        this.refresh();
                        return GLib.SOURCE_CONTINUE;
                    });
                }
            } else {
                // Invalidate any in-flight async refresh so hidden pages never rebuild widgets.
                this.refresher.cancel();
                this.dirty = true;
                if (this.pendingRefresh) {
                    GLib.source_remove(this.pendingRefresh);
                    this.pendingRefresh = 0;
                }
                if (this.pollTimer) {
                    GLib.source_remove(this.pollTimer);
                    this.pollTimer = 0;
                }
            }
        }

        setProcessSample(sample) {
            this.latestSample = sample;
            if (this.active) this.renderComponents(false);
        }

        copySnapshot() {
            if (!this.lastSnapshot) return;
            try {
                Gdk.Display.get_default()?.get_clipboard()?.set(JSON.stringify(this.lastSnapshot, null, 2));
                this.stamp.set_label(`Copied JSON snapshot · ${new Date().toLocaleTimeString()}`);
            } catch (e) { /* clipboard unavailable */ }
        }

        scheduleRefresh() {
            if (this.torn) return;
            this.dirty = true;
            if (!this.active || this.pendingRefresh) return;
            this.pendingRefresh = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 250, () => {
                this.pendingRefresh = 0;
                if (!this.torn && this.active) this.refresh();
                return GLib.SOURCE_REMOVE;
            });
        }

        renderComponents(force = false) {
            const procs = this.latestSample?.procs ?? [];
            const inv = buildComponentInventory(procs, this.lastBusNames, { gridData: this.lastGridData });
            const structSig = inv.map((r) => `${r.name}:${r.status}:${r.busOwned}:${r.unit}`).join('|');

            // Fast path: update live PID and PSS labels in place so text selection is preserved.
            if (!force && structSig === this._compStructSig && this._compRowCells.size === inv.length) {
                for (const r of inv) {
                    const cells = this._compRowCells.get(r.name);
                    if (!cells) continue;
                    const pidText = r.pids.length > 1 ? `${r.pids[0]} (+${r.pids.length - 1})` : (r.pids[0] ? String(r.pids[0]) : '-');
                    if (cells.pidLabel.get_label() !== pidText) cells.pidLabel.set_label(pidText);
                    cells.pidLabel.set_tooltip_text(r.pids.length > 1 ? `PIDs: ${r.pids.join(', ')}` : null);
                    const pssText = r.pssKb !== null ? fmtMb(r.pssKb) : '-';
                    if (cells.pssLabel.get_label() !== pssText) cells.pssLabel.set_label(pssText);
                }
                return;
            }
            this._compStructSig = structSig;
            this._compRowCells.clear();

            for (let c = this.componentsSlot.get_first_child(); c; c = this.componentsSlot.get_first_child()) {
                this.componentsSlot.remove(c);
            }
            const loadedCount = inv.filter((r) => r.status === 'loaded').length;
            const prewarmCount = inv.filter((r) => r.status === 'pre-warmed').length;
            const summaryText = prewarmCount > 0
                ? `${loadedCount} loaded, ${prewarmCount} pre-warmed`
                : `${loadedCount} loaded`;
            const card = makeCard('Shell components', pill(summaryText, loadedCount > 0 ? 'ok' : 'muted'));

            const rows = inv.map((r) => {
                const tone = r.status === 'loaded' ? 'ok' : (r.status === 'pre-warmed' ? 'info' : 'muted');
                const statusText = r.status === 'loaded' ? 'Loaded' : (r.status === 'pre-warmed' ? 'Pre-warmed' : 'Not loaded');
                const pidLabel = new Gtk.Label({
                    label: r.pids.length > 1 ? `${r.pids[0]} (+${r.pids.length - 1})` : (r.pids[0] ? String(r.pids[0]) : '-'),
                    xalign: 0,
                    selectable: true,
                });
                if (r.pids.length > 1) pidLabel.set_tooltip_text(`PIDs: ${r.pids.join(', ')}`);
                const pssLabel = new Gtk.Label({
                    label: r.pssKb !== null ? fmtMb(r.pssKb) : '-',
                    xalign: 0,
                    selectable: true,
                });
                this._compRowCells.set(r.name, { pidLabel, pssLabel });
                const busCell = r.busName
                    ? pill(r.busOwned ? 'Online' : 'Offline', r.busOwned ? 'ok' : 'muted', r.busName)
                    : '-';
                return [
                    r.name,
                    r.label,
                    pill(statusText, tone),
                    pidLabel,
                    pssLabel,
                    busCell,
                    r.unit,
                ];
            });
            card.append(table(['Component', 'Role', 'Status', 'PID', 'PSS', 'D-Bus', 'Unit'], rows));
            this.componentsSlot.append(card);
        }

        refresh() {
            if (this.torn || !this.active) return;
            return this.refresher.trigger();
        }

        async _runRefresh(isCurrent) {
            if (this.torn || !this.active || !isCurrent()) return;
            this.dirty = false;
            const attempt = (p) => p.then((v) => ({ ok: true, v }), (e) => ({ ok: false, message: e?.message ?? String(e) }));

            const [busRes, coreRes, diagRes, ovRes, barRes, gridRes, agentRes, wsRes, winsRes, outRes] = await Promise.all([
                attempt(readBusNames()),
                attempt(readCoreProps()),
                attempt(readDiagnostics()),
                attempt(readOverviewStage()),
                attempt(readBarInspect()),
                attempt(readGridInspect()),
                attempt(readAgentWorkspaces()),
                attempt(readWorkspaces()),
                attempt(readWindows()),
                attempt(readOutputs()),
            ]);
            if (!isCurrent() || this.torn || !this.active) return;

            this.lastBusNames = busRes.ok ? busRes.v : [];
            const busSet = new Set(this.lastBusNames);
            const procs = this.latestSample?.procs ?? [];

            const cfgPath = resolveConfigPath() ?? userConfigPath();
            const faultsPath = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'bar', 'faults.json']);
            const gridLayoutPath = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'grid', 'layout.json']);

            const barData = barRes.ok
                ? barRes.v
                : buildBarFallback(readJsonSafe(cfgPath), readJsonSafe(faultsPath), busSet.has(BAR_BUS));
            const gridProc = procs.find((p) => p.name === 'workspace-grid') ?? null;
            const gridData = gridRes.ok
                ? gridRes.v
                : buildGridFallback(readJsonSafe(gridLayoutPath), gridProc, busSet.has(GRID_BUS));
            this.lastGridData = gridData;

            const widgets = readDesktopWidgets(
                GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'widgets']),
                GLib.build_filenamev([GLib.get_user_data_dir(), 'workspace', 'widgets']),
                BUILTIN_WIDGETS_DIR
            );
            const widgetsRunning = isWidgetHostRunning(procs);

            this.lastSnapshot = {
                capturedAt: new Date().toISOString(),
                components: buildComponentInventory(procs, this.lastBusNames, { gridData }),
                compositor: {
                    diagnostics: diagRes.ok ? diagRes.v : { error: diagRes.message },
                    overview: ovRes.ok ? ovRes.v : null,
                    core: coreRes.ok ? coreRes.v : { error: coreRes.message },
                },
                bars: barData,
                grid: gridData,
                desktopWidgets: { hostRunning: widgetsRunning, widgets },
                agentWorkspaces: agentRes.ok ? agentRes.v : { error: agentRes.message },
                workspaces: wsRes.ok ? wsRes.v : { error: wsRes.message },
                windows: winsRes.ok ? winsRes.v : { error: winsRes.message },
                outputs: outRes.ok ? outRes.v : { error: outRes.message },
            };

            this.renderComponents(false);
            // Save scroll offsets and detach cached JSON expanders before
            // rebuilding cards so selection and scroll survive unchanged polls.
            for (const entry of this.jsonExpanders.values()) {
                entry.savedV = entry.scroller.get_vadjustment().get_value();
                entry.savedH = entry.scroller.get_hadjustment().get_value();
                const parent = entry.exp.get_parent();
                if (parent) parent.remove(entry.exp);
            }
            for (let c = this.dynamicSlot.get_first_child(); c; c = this.dynamicSlot.get_first_child()) {
                this.dynamicSlot.remove(c);
            }

            this.dynamicSlot.append(this._buildCompositorCard(coreRes, diagRes, ovRes));
            this.dynamicSlot.append(this._buildBarsCard(barData));

            const midRow = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 12, homogeneous: true });
            midRow.append(this._buildGridCard(gridData));
            midRow.append(this._buildWidgetsCard(widgets, widgetsRunning));
            this.dynamicSlot.append(midRow);

            this.dynamicSlot.append(this._buildAgentCard(agentRes));
            this.dynamicSlot.append(this._buildCompositorTablesCard(wsRes, winsRes, outRes));

            // Prune cached expanders whose cards were not rendered in this snapshot.
            for (const [k, entry] of [...this.jsonExpanders.entries()]) {
                if (!entry.exp.get_parent()) {
                    entry.torn = true;
                    if (entry.restoreIdle) {
                        GLib.source_remove(entry.restoreIdle);
                        entry.restoreIdle = 0;
                    }
                    this.jsonExpanders.delete(k);
                }
            }

            this.stamp.set_label(`Updated ${new Date().toLocaleTimeString()}`);
        }

        _buildCompositorCard(coreRes, diagRes, ovRes) {
            const d = diagRes.ok ? diagRes.v : null;
            const c = coreRes.ok ? coreRes.v : null;
            const badge = d
                ? pill(`${d.backend ?? 'unknown'} · ${Number(d.fps ?? 0).toFixed(1)} fps`, (d.frame_ms_avg ?? 0) > 16 ? 'warn' : 'ok')
                : pill('Compositor offline', 'bad');
            const card = makeCard('Compositor & frame timing', badge);

            const flow = new Gtk.FlowBox({
                selection_mode: Gtk.SelectionMode.NONE,
                homogeneous: false,
                column_spacing: 10,
                row_spacing: 8,
                max_children_per_line: 6,
                min_children_per_line: 2,
            });
            if (d) {
                const avgMs = Number(d.frame_ms_avg ?? 0);
                const maxMs = Number(d.frame_ms_max ?? 0);
                flow.append(kvChip('Frame avg / max', `${avgMs.toFixed(2)} ms / ${maxMs.toFixed(2)} ms`, maxMs > 16 ? 'warn' : 'ok'));
                flow.append(kvChip('Frames / skips', `${d.frames_total ?? 0} / ${d.damage_skips ?? 0} skipped`));
                const blurVram = Number.isFinite(d.blur_kib) ? fmtMb(d.blur_kib) : '-';
                const blurOps = d.backdrop_blurs ?? 0;
                flow.append(kvChip('Backdrop blur', `${c?.BlurActive ? 'Active' : 'Off'} · ${blurOps} total blur ${blurOps === 1 ? 'op' : 'ops'} · ${blurVram}`));
            } else {
                flow.append(kvChip('Diagnostics1', diagRes.message, 'warn'));
            }
            if (ovRes.ok) {
                flow.append(kvChip('Overview', overviewStageName(ovRes.v)));
            }
            if (c) {
                const panels = Array.isArray(c.Panels) && c.Panels.length ? c.Panels.join(', ') : 'None';
                flow.append(kvChip('Open panels', panels));
                let nightText = 'Off';
                try {
                    const nl = JSON.parse(c.NightLight || '{}');
                    if (nl.enabled) nightText = `${nl.warm ? 'Warm' : 'Scheduled'} (${nl.temperature ?? '?'}K)`;
                } catch (_) { /* ignore */ }
                flow.append(kvChip('Night light', nightText));
                const idle = Array.isArray(c.IdleStatus) ? c.IdleStatus : null;
                if (idle) {
                    flow.append(kvChip('Idle / awake', formatIdleStatus(idle)));
                }
                const flags = [];
                if (c.ReducedAnimations) flags.push('Reduced animations');
                if (c.ScreencastActive) flags.push('Screencast active');
                if (c.VoiceLooking) flags.push('Voice looking');
                if (c.Voice && c.Voice !== 'unavailable') flags.push(`Voice: ${c.Voice}`);
                flow.append(kvChip('Session flags', flags.length ? flags.join(', ') : 'Normal'));
            }
            card.append(flow);
            card.append(jsonExpander('compositor-json', 'Raw compositor JSON', {
                diagnostics: diagRes.ok ? diagRes.v : diagRes.message,
                overview: ovRes.ok ? ovRes.v : ovRes.message,
                core: coreRes.ok ? coreRes.v : coreRes.message,
            }, this.openExpanders, this.jsonExpanders));
            return card;
        }

        _buildBarsCard(barData) {
            const sourceLabel = barData.source === 'live'
                ? `Live (Bar1) · ${barData.barCount} bar${barData.barCount === 1 ? '' : 's'}`
                : (barData.source === 'config-fallback'
                    ? `Config fallback · ${barData.barCount} bar${barData.barCount === 1 ? '' : 's'}`
                    : 'Not running');
            const badgeTone = barData.source === 'live' ? 'ok' : (barData.source === 'config-fallback' ? 'info' : 'muted');
            const card = makeCard('Bars & loaded extensions', pill(sourceLabel, badgeTone));

            if (barData.source === 'config-fallback') {
                card.append(new Gtk.Label({
                    label: 'Showing bars from config.json. Relog or restart workspace-bar with this build for live Bar1 extension health.',
                    xalign: 0,
                    wrap: true,
                    css_classes: ['dim-label'],
                }));
            }

            if (Array.isArray(barData.quarantined) && barData.quarantined.length > 0) {
                const warn = new Gtk.Label({
                    label: `Quarantined extensions (${barData.quarantined.length}): ${barData.quarantined.map((q) => `${q.uuid}${q.code ? ` (${q.code})` : ''}`).join(', ')}`,
                    xalign: 0,
                    wrap: true,
                    css_classes: ['monitor-badge-stale'],
                });
                card.append(warn);
            }

            if (!barData.bars || barData.bars.length === 0) {
                card.append(new Gtk.Label({ label: 'No enabled bars found.', xalign: 0, css_classes: ['dim-label'] }));
            } else {
                for (const b of barData.bars) {
                    const sub = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
                    sub.add_css_class('monitor-subcard');
                    const head = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 8 });
                    const screenText = b.orphanOf
                        ? `${b.connector ?? 'screen'} (orphan of ${b.orphanOf})`
                        : (b.connector ?? 'primary');
                    head.append(new Gtk.Label({
                        label: `${b.id} on ${screenText}`,
                        xalign: 0,
                        hexpand: true,
                        css_classes: ['monitor-subcard-title'],
                    }));
                    head.append(pill(`${b.edge} · ${b.mode} · ${b.length}`, 'info'));
                    head.append(pill(`${b.size ? `${b.size} px` : 'auto'} · margin ${fmtMargin(b.margin)} · reveal: ${b.reveal}`, 'muted'));
                    sub.append(head);

                    const bySlot = { start: [], center: [], end: [], default: [] };
                    for (const ext of (b.extensions ?? [])) {
                        const slotKey = ext.slot === 'start' || ext.slot === 'center' || ext.slot === 'end'
                            ? ext.slot
                            : 'default';
                        bySlot[slotKey].push(ext);
                    }
                    const slotGrid = new Gtk.Grid({ column_spacing: 12, row_spacing: 4 });
                    let rowIdx = 0;
                    for (const [slotKey, slotTitle] of [['start', 'Start'], ['center', 'Center'], ['end', 'End'], ['default', 'Manifest default']]) {
                        const list = bySlot[slotKey];
                        if (!list.length) continue;
                        slotGrid.attach(new Gtk.Label({
                            label: slotTitle,
                            xalign: 0,
                            valign: Gtk.Align.START,
                            css_classes: ['dim-label', 'monitor-th'],
                        }), 0, rowIdx, 1, 1);

                        const flow = new Gtk.FlowBox({
                            selection_mode: Gtk.SelectionMode.NONE,
                            homogeneous: false,
                            column_spacing: 6,
                            row_spacing: 4,
                            hexpand: true,
                            max_children_per_line: 8,
                        });
                        for (const ext of list) {
                            const tone = ext.quarantined ? 'bad'
                                : (ext.state === 'mounted' || ext.state === 'configured' ? 'ok'
                                    : (ext.state === 'loading' || ext.state === 'pending' ? 'info' : 'muted'));
                            const strikes = (ext.hardStrikes || ext.softStrikes)
                                ? ` [${ext.hardStrikes}h/${ext.softStrikes}s]` : '';
                            const label = `${ext.name}${ext.quarantined ? ' (quarantined)' : (!ext.enabled ? ' (hidden)' : '')}${strikes}`;
                            const code = ext.quarantineCode ? ` · ${ext.quarantineCode}` : '';
                            const tip = `${ext.uuid} · state: ${ext.state} · source: ${ext.source}${code}`;
                            flow.append(pill(label, tone, tip));
                        }
                        slotGrid.attach(flow, 1, rowIdx, 1, 1);
                        rowIdx += 1;
                    }
                    if (rowIdx === 0) {
                        sub.append(new Gtk.Label({ label: 'No extensions reported for this bar.', xalign: 0, css_classes: ['dim-label'] }));
                    } else {
                        sub.append(slotGrid);
                    }
                    card.append(sub);
                }
            }

            card.append(jsonExpander('bars-json', 'Raw bars JSON', barData, this.openExpanders, this.jsonExpanders));
            return card;
        }

        _buildGridCard(gridData) {
            const phase = gridData.phase ?? (gridData.loaded ? 'running' : 'not-loaded');
            const tone = phase === 'visible' ? 'ok'
                : (phase === 'pre-warmed' || phase === 'cached' || phase === 'running' ? 'info' : 'muted');
            const badgeText = gridData.source === 'live' ? `Live · ${phase}` : phase;
            const card = makeCard('App grid', pill(badgeText, tone));

            const flow = new Gtk.FlowBox({
                selection_mode: Gtk.SelectionMode.NONE,
                homogeneous: false,
                column_spacing: 10,
                row_spacing: 8,
                max_children_per_line: 3,
                min_children_per_line: 2,
            });
            flow.append(kvChip('Sort mode', gridData.sort ?? '-'));
            const folderSummary = gridData.folderAppTotal > 0
                ? `${gridData.folderCount ?? 0} (${gridData.folderAppTotal} apps)`
                : `${gridData.folderCount ?? 0}`;
            flow.append(kvChip('Apps / Folders', `${gridData.appCount ?? '-'} / ${folderSummary}`));
            if (gridData.searchActive) {
                flow.append(kvChip('View', 'Search results'));
            } else if (gridData.pageCount > 0 && gridData.currentPage !== null && gridData.currentPage !== undefined) {
                flow.append(kvChip('Pages', `${gridData.currentPage + 1} of ${gridData.pageCount}`));
            }
            if (gridData.shape && gridData.shape.cols > 0) {
                flow.append(kvChip('Layout', `${gridData.shape.cols}x${gridData.shape.rows} (${gridData.shape.iconPx}px)`));
            }
            if (gridData.idleExitScheduled !== null && gridData.idleExitScheduled !== undefined) {
                const policy = gridData.keepLoaded ? 'Keep loaded'
                    : (gridData.lowMemory ? 'Low memory' : (gridData.idleExitScheduled ? 'Idle exit armed' : 'Active'));
                flow.append(kvChip('Lifecycle', policy));
            }
            card.append(flow);

            card.append(jsonExpander('grid-json', 'Raw app grid JSON', gridData, this.openExpanders, this.jsonExpanders));
            return card;
        }

        _buildWidgetsCard(widgets, hostRunning) {
            const badge = pill(
                hostRunning ? `Running · ${widgets.length} placed` : `Stopped · ${widgets.length} placed`,
                hostRunning ? 'ok' : 'muted'
            );
            const card = makeCard('Desktop widgets', badge);

            if (!widgets.length) {
                card.append(new Gtk.Label({ label: 'No desktop widgets placed.', xalign: 0, css_classes: ['dim-label'] }));
            } else {
                const rows = widgets.map((w) => [
                    w.name,
                    w.output,
                    w.columns !== null && w.rows !== null ? `${w.columns}x${w.rows} cells` : '-',
                    w.column !== null && w.row !== null ? `col ${w.column}, row ${w.row}` : '-',
                ]);
                card.append(table(['Widget', 'Screen', 'Size', 'Grid cell'], rows));
            }

            card.append(jsonExpander('widgets-json', 'Raw widgets JSON', { hostRunning, widgets }, this.openExpanders, this.jsonExpanders));
            return card;
        }

        _buildAgentCard(agentRes) {
            if (!agentRes.ok) {
                const card = makeCard('Agent workspaces', pill('Unavailable', 'muted'));
                card.append(new Gtk.Label({ label: agentRes.message, xalign: 0, css_classes: ['dim-label'] }));
                return card;
            }
            const { runs } = agentRes.v;
            const info = summarizeAgentWorkspaces(agentRes.v);
            const card = makeCard('Agent workspaces (excluded from shell RAM/CPU)', pill(info.badgeText, info.tone));

            if (!info.hasRuns || !runs.length) {
                card.append(new Gtk.Label({ label: info.emptyText, xalign: 0, css_classes: ['dim-label'] }));
            } else {
                const rows = runs.map((r) => [
                    r.id.length > 12 ? `${r.id.slice(0, 12)}...` : r.id,
                    r.size || '-',
                    pill(r.state, r.state === 'live' ? 'ok' : (r.state === 'cleanup-failed' ? 'bad' : 'info')),
                ]);
                card.append(table(['Run ID', 'Screen', 'State'], rows));
            }
            card.append(jsonExpander('agents-json', 'Raw agent workspaces JSON', agentRes.v, this.openExpanders, this.jsonExpanders));
            return card;
        }

        _buildCompositorTablesCard(wsRes, winsRes, outRes) {
            const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });

            const wsCard = makeCard(
                'Workspaces',
                wsRes.ok ? pill(`${wsRes.v.WorkspaceCount} total · active #${wsRes.v.ActiveWorkspace}`, 'info') : pill('Unavailable', 'bad')
            );
            if (!wsRes.ok) {
                wsCard.append(new Gtk.Label({ label: wsRes.message, xalign: 0, css_classes: ['dim-label'] }));
            } else {
                const flow = new Gtk.FlowBox({ selection_mode: Gtk.SelectionMode.NONE, column_spacing: 10, row_spacing: 6, max_children_per_line: 4 });
                flow.append(kvChip('Policy', wsRes.v.Policy ?? '-'));
                flow.append(kvChip('Layouts', wsRes.v.Layouts ?? '-'));
                wsCard.append(flow);
            }
            box.append(wsCard);

            const winList = winsRes.ok && Array.isArray(winsRes.v) ? winsRes.v : null;
            const winCard = makeCard('Windows', winList ? pill(`${winList.length} open`, 'info') : pill('Unavailable', 'bad'));
            if (!winList) {
                winCard.append(new Gtk.Label({ label: winsRes.ok ? 'Unexpected reply' : winsRes.message, xalign: 0, css_classes: ['dim-label'] }));
            } else if (!winList.length) {
                winCard.append(new Gtk.Label({ label: 'No open windows.', xalign: 0, css_classes: ['dim-label'] }));
            } else {
                winCard.append(table(
                    ['ID', 'App', 'Title', 'WS', 'Output', 'Geometry', 'States', 'PID'],
                    winList.map((w) => [
                        w.id,
                        w.app_id,
                        w.title,
                        w.workspace,
                        w.output || '(primary)',
                        Array.isArray(w.geometry) ? `${w.geometry[2]}x${w.geometry[3]} @ ${w.geometry[0]},${w.geometry[1]}` : '',
                        `${(w.states ?? []).join(' ')}${w.focused ? ' [focused]' : ''}`.trim(),
                        w.pid,
                    ])
                ));
            }
            if (winList) winCard.append(jsonExpander('windows-json', 'Raw windows JSON', winList, this.openExpanders, this.jsonExpanders));
            box.append(winCard);

            const outCard = makeCard(
                'Outputs',
                outRes.ok ? pill(`${(outRes.v.outputs ?? []).length} screen${(outRes.v.outputs ?? []).length === 1 ? '' : 's'} · ${outRes.v.backend ?? '?'}`, 'info') : pill('Unavailable', 'bad')
            );
            if (!outRes.ok) {
                outCard.append(new Gtk.Label({ label: outRes.message, xalign: 0, css_classes: ['dim-label'] }));
            } else {
                outCard.append(table(
                    ['Name', 'Make / Model', 'Logical', 'Position', 'Rotation', 'Scale', 'Primary'],
                    (outRes.v.outputs ?? []).map((o) => [
                        o.name,
                        `${o.make ?? ''} ${o.model ?? ''}`.trim(),
                        `${o.width}x${o.height}`,
                        `${o.x},${o.y}`,
                        o.orientation,
                        o.scale,
                        o.primary ? pill('Primary', 'ok') : '',
                    ])
                ));
                outCard.append(jsonExpander('outputs-json', 'Raw outputs JSON', outRes.v, this.openExpanders, this.jsonExpanders));
            }
            box.append(outCard);

            return box;
        }

        teardown() {
            this.torn = true;
            this.active = false;
            this.refresher.cancel();
            if (this.pendingRefresh) {
                GLib.source_remove(this.pendingRefresh);
                this.pendingRefresh = 0;
            }
            if (this.pollTimer) {
                GLib.source_remove(this.pollTimer);
                this.pollTimer = 0;
            }
            for (const entry of this.jsonExpanders.values()) {
                entry.torn = true;
                if (entry.restoreIdle) {
                    GLib.source_remove(entry.restoreIdle);
                    entry.restoreIdle = 0;
                }
            }
            this.jsonExpanders.clear();
            for (const id of this.subs) Gio.DBus.session.signal_unsubscribe(id);
            this.subs = [];
            try { this.pathWatcher?.cancel(); } catch (e) { /* already cancelled */ }
            this.pathWatcher = null;
        }
    });
