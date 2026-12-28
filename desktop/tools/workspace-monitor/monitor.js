// Workspace Monitor: live debugging and inspection window for the shell.
//
//   Processes: shell processes named by component, CPU (of 1 core) with expected
//              usage warnings, real physical RAM (Private per process + Shared
//              row summing to total PSS, with PSS and RSS columns for reference),
//              and 2-minute peak/exit attribution.
//   State:     live component inventory, compositor frame timing and flags,
//              loaded bars and extensions (Bar1.Inspect), app grid (Grid1.Inspect),
//              desktop widgets, agent workspaces, workspaces, windows, and outputs.
//   Config:    read-only live viewer for Workspace JSON configs, state files,
//              and theme.css with search, copy, and external editor launch.
//   Logs:      live session.log tailer with filtering, level toggles, and copy.
//
//   run-monitor.sh [--page processes|state|config|logs] [--compact] [--screenshot PATH]

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GObject from 'gi://GObject';
import system from 'system';

import { Sampler, fmtMb, fmtUptime } from './lib/procs.js';
import { TimeSeriesChart, LegendItem, PALETTE } from './lib/chart.js';
import { LogsView } from './lib/logs.js';
import { StateView } from './lib/state.js';
import { ConfigView } from './lib/config-view.js';

const SELF_DIR = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
const THEME_JS = GLib.build_filenamev([SELF_DIR, '..', '..', 'workspace-theme', 'theme.js']);
const theme = await import(GLib.filename_to_uri(THEME_JS, null)).catch(() => null);

const KIND_LABEL = { rust: 'Rust', js: 'JS', x11: 'X11', other: 'Helper', shared: 'Shared' };
const CPU_KINDS = ['rust', 'js', 'x11', 'other'];
const MEM_BUCKETS = ['rust', 'js', 'x11', 'other', 'shared'];
const EXPECTED_LABEL = { low: 'Low', medium: 'Medium', burst: 'Burst', shared: 'Shared' };
const EXPECTED_RANK = { low: 1, medium: 2, burst: 3, shared: 0 };
const COMPACT = 340;

const ProcRow = GObject.registerClass({ Signals: { changed: {} } },
    class ProcRow extends GObject.Object {
        _init(p) { super._init(); Object.assign(this, p); }
        update(p) { Object.assign(this, p); this.emit('changed'); }
    });

function badge(kind) {
    const l = new Gtk.Label({ label: KIND_LABEL[kind] ?? kind, valign: Gtk.Align.CENTER });
    l.add_css_class(`monitor-badge-${kind in KIND_LABEL ? kind : 'other'}`);
    return l;
}

function expectedBadge(p) {
    const level = p.expected ?? 'low';
    const text = p.aboveExpected ? `${EXPECTED_LABEL[level] ?? level} !` : (EXPECTED_LABEL[level] ?? level);
    const l = new Gtk.Label({ label: text, valign: Gtk.Align.CENTER });
    l.add_css_class(p.aboveExpected ? 'monitor-expected-hot' : `monitor-expected-${level}`);
    if (p.aboveExpected) {
        l.set_tooltip_text(`CPU ${p.cpu.toFixed(1)}% exceeds expected ${level} budget (${p.warnCpu}% threshold)`);
    } else if (p.isShared) {
        l.set_tooltip_text('Combined share of shared memory split across readable shell processes');
    } else {
        l.set_tooltip_text(`Expected CPU usage: ${EXPECTED_LABEL[level] ?? level} (alerts above ${p.warnCpu}% of one core)`);
    }
    return l;
}

function tile(label) {
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2, hexpand: true });
    box.add_css_class('monitor-tile');
    const value = new Gtk.Label({ label: '-', xalign: 0, css_classes: ['monitor-tile-value'] });
    const sub = new Gtk.Label({ label, xalign: 0, ellipsize: 3, css_classes: ['monitor-tile-label'] });
    const detail = new Gtk.Label({ label: '', xalign: 0, ellipsize: 3, css_classes: ['monitor-tile-detail'], visible: false });
    const warn = new Gtk.Label({ label: '', xalign: 0, wrap: true, css_classes: ['monitor-tile-warn'], visible: false });
    box.append(value);
    box.append(sub);
    box.append(detail);
    box.append(warn);
    box.value = value;
    box.sub = sub;
    box.detail = detail;
    box.warn = warn;
    return box;
}

// ---- Processes page -------------------------------------------------------------
class ProcessesPage {
    constructor(sampler) {
        this.sampler = sampler;
        this.hist = {
            cpu: Object.fromEntries(CPU_KINDS.map((k) => [k, []])),
            mem: Object.fromEntries(MEM_BUCKETS.map((k) => [k, []])),
        };
        this.widget = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 10,
            margin_top: 10,
            margin_bottom: 10,
            margin_start: 12,
            margin_end: 12,
        });

        const tiles = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 10, homogeneous: true });
        this.tCpu = tile('Shell CPU (of 1 core)');
        this.tMem = tile('Shell RAM (PSS)');
        this.tCore = tile('workspace-core');
        this.tJs = tile('JS components');
        for (const t of [this.tCpu, this.tMem, this.tCore, this.tJs]) tiles.append(t);
        this.widget.append(tiles);

        this.stale = new Gtk.Label({
            label: 'Installed binary changed since start. Relog to run the new build.',
            halign: Gtk.Align.START,
            visible: false,
        });
        this.stale.add_css_class('monitor-badge-stale');
        this.widget.append(this.stale);

        this.activity = new Gtk.Label({ label: '', xalign: 0, ellipsize: 3, visible: false });
        this.activity.add_css_class('monitor-activity');
        this.widget.append(this.activity);

        const charts = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 10, homogeneous: true });
        this.cpuChart = new TimeSeriesChart({ ceiling: 100, unit: '%', height: 120, stacked: false });
        this.memChart = new TimeSeriesChart({ ceiling: null, unit: 'MB', format: (v) => `${(v / 1024).toFixed(0)} MB`, height: 120, stacked: true });
        charts.append(this.chartBox('CPU by language (of 1 core)', this.cpuChart, CPU_KINDS));
        charts.append(this.chartBox('Memory by bucket (PSS total)', this.memChart, MEM_BUCKETS));
        this.widget.append(charts);

        const note = new Gtk.Label({
            label: 'RAM shows each process\'s Private memory plus one Shared row for shared runtimes and libraries. Together they sum to Shell RAM (PSS).',
            xalign: 0,
            ellipsize: 3,
            css_classes: ['dim-label', 'monitor-note'],
        });
        this.widget.append(note);

        // Process table
        this.store = new Gio.ListStore({ item_type: ProcRow });
        const selection = new Gtk.SingleSelection({ model: this.store, autoselect: false });
        this.selection = selection;
        const view = new Gtk.ColumnView({ model: selection, hexpand: true, vexpand: true, show_row_separators: false });
        this.view = view;

        const col = (title, width, render, sortKey) => {
            const factory = new Gtk.SignalListItemFactory();
            factory.connect('setup', (_f, item) => item.set_child(render.setup ? render.setup() : new Gtk.Label({ xalign: 0, ellipsize: 3 })));
            factory.connect('bind', (_f, item) => {
                const row = item.get_item();
                const w = item.get_child();
                render.bind(w, row);
                item._live = row.connect('changed', () => render.bind(w, row));
            });
            factory.connect('unbind', (_f, item) => {
                if (item._live) { item.get_item()?.disconnect(item._live); item._live = 0; }
            });
            const c = new Gtk.ColumnViewColumn({ title, factory, resizable: true });
            if (width) c.set_fixed_width(width);
            if (sortKey) c.set_sorter(Gtk.CustomSorter.new((a, b) => sortKey(a, b)));
            view.append_column(c);
            return c;
        };
        const text = (fn) => ({ bind: (w, p) => w.set_label(fn(p)) });
        const ramSortVal = (p) => (p.privateKb ?? -1);
        // Ascending comparators paired with Gtk.SortType.DESCENDING so the header
        // arrow points down for largest-first and flips naturally when clicked.
        const numAsc = (get) => (a, b) => Math.sign(get(a) - get(b)) || Math.sign(ramSortVal(a) - ramSortVal(b)) || 0;

        col('Component', 185, text((p) => p.name), (a, b) => a.name.localeCompare(b.name));
        col('Kind', 72, {
            setup: () => new Gtk.Box({}),
            bind: (w, p) => { for (let c = w.get_first_child(); c; c = w.get_first_child()) w.remove(c); w.append(badge(p.kind)); },
        }, (a, b) => a.kind.localeCompare(b.kind));
        col('PID', 88, text((p) => (p.isShared ? '-' : String(p.pid))), numAsc((p) => (p.isShared ? -1 : p.pid)));
        const cpuCol = col('CPU %', 72, text((p) => (p.isShared ? '-' : p.cpu.toFixed(1))), numAsc((p) => (p.isShared ? 0 : p.cpu)));
        col('Expected', 84, {
            setup: () => new Gtk.Box({}),
            bind: (w, p) => { for (let c = w.get_first_child(); c; c = w.get_first_child()) w.remove(c); w.append(expectedBadge(p)); },
        }, (a, b) => Math.sign((a.aboveExpected ? 1 : 0) - (b.aboveExpected ? 1 : 0)) || Math.sign((EXPECTED_RANK[a.expected] ?? 0) - (EXPECTED_RANK[b.expected] ?? 0)));
        col('RAM', 88, {
            bind: (w, p) => {
                if (p.privateKb === null || p.privateKb === undefined) {
                    w.set_label('-');
                    w.set_tooltip_text('smaps_rollup unreadable for this process (different UID); see RSS column');
                } else {
                    w.set_label(fmtMb(p.privateKb));
                    w.set_tooltip_text(p.isShared ? 'Combined shared memory split across readable shell processes' : 'Private memory owned only by this process');
                }
            },
        }, numAsc(ramSortVal));
        col('PSS', 84, text((p) => (p.isShared ? '-' : (p.pssKb === null ? '-' : fmtMb(p.pssKb)))), numAsc((p) => (p.isShared ? -1 : (p.pssKb ?? -1))));
        col('RSS', 84, text((p) => (p.isShared ? '-' : fmtMb(p.rssKb))), numAsc((p) => (p.isShared ? -1 : (p.rssKb ?? -1))));
        col('Threads', 68, text((p) => (p.isShared ? '-' : String(p.threads))), numAsc((p) => (p.isShared ? -1 : p.threads)));
        col('Up', 88, text((p) => (p.isShared ? '-' : fmtUptime(p.uptimeSecs))), numAsc((p) => (p.isShared ? -1 : (p.uptimeSecs ?? -1))));
        col('Role', 150, text((p) => p.role));
        col('Unit', 170, text((p) => p.unit)).set_expand(true);

        this.sorted = new Gtk.SortListModel({ model: this.store, sorter: view.get_sorter() });
        selection.set_model(this.sorted);
        view.sort_by_column(cpuCol, Gtk.SortType.DESCENDING);

        const wrap = new Gtk.ScrolledWindow({ vexpand: true, child: view, min_content_height: 185 });
        wrap.add_css_class('monitor-procs');
        this.scroller = wrap;
        this.widget.append(wrap);

        // Selected process / Shared row detail graphs
        const selHead = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 12 });
        this.selTitle = new Gtk.Label({ label: 'Select a row for its own graphs', xalign: 0, hexpand: true, css_classes: ['monitor-section'] });
        selHead.append(this.selTitle);
        this.selPrivLeg = new LegendItem(PALETTE.single, 'Private');
        this.selPssLeg = new LegendItem(PALETTE.pss, 'PSS');
        this.selRssLeg = new LegendItem(PALETTE.rss, 'RSS');
        this.selSharedLeg = new LegendItem(PALETTE.shared, 'Shared');
        for (const li of [this.selPrivLeg, this.selPssLeg, this.selRssLeg, this.selSharedLeg]) {
            li.set_visible(false);
            selHead.append(li);
        }
        this.widget.append(selHead);

        const selCharts = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 10, homogeneous: true });
        this.selCpu = new TimeSeriesChart({ ceiling: 100, unit: '%', height: 96 });
        this.selMem = new TimeSeriesChart({ ceiling: null, format: (v) => `${(v / 1024).toFixed(0)} MB`, height: 96 });
        selCharts.append(this.selCpu);
        selCharts.append(this.selMem);
        this.widget.append(selCharts);
        selection.connect('notify::selected-item', () => this.renderSelected());
    }

    chartBox(title, chart, kinds) {
        const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 3 });
        box.append(new Gtk.Label({ label: title, xalign: 0, css_classes: ['monitor-section'] }));
        const leg = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 10 });
        chart.legend = {};
        for (const k of kinds) {
            const li = new LegendItem(PALETTE[k], KIND_LABEL[k]);
            chart.legend[k] = li;
            leg.append(li);
        }
        box.append(leg);
        box.append(chart);
        return box;
    }

    /** Append aggregate history points cheaply on every tick, even while hidden or compact. */
    recordHistory(sample) {
        const { totals, summary } = sample;
        for (const k of CPU_KINDS) {
            this.hist.cpu[k].push(totals[k].cpu);
            if (this.hist.cpu[k].length > 120) this.hist.cpu[k].shift();
        }
        for (const k of MEM_BUCKETS) {
            const kb = k === 'shared' ? summary.totalSharedKb : totals[k].privateKb;
            this.hist.mem[k].push(kb);
            if (this.hist.mem[k].length > 120) this.hist.mem[k].shift();
        }
    }

    /** Render tiles, charts, and process table when the Processes page is visible. */
    render(sample) {
        const { procs, totals, summary, sharedRow, recentPeak, recentExits } = sample;
        this.tCpu.value.set_label(`${summary.totalCpu.toFixed(1)} %`);
        if (recentPeak && recentPeak.cpu >= 5) {
            let status;
            if (recentPeak.alive) {
                status = `${recentPeak.ageSecs}s ago`;
            } else if (recentPeak.exitAgeSecs !== null && recentPeak.exitAgeSecs !== undefined) {
                status = `${recentPeak.ageSecs}s ago, exited ${recentPeak.exitAgeSecs}s ago`;
            } else {
                status = `${recentPeak.ageSecs}s ago, exited`;
            }
            this.tCpu.detail.set_label(`2m peak: ${recentPeak.name} ${recentPeak.cpu.toFixed(0)}% (${status})`);
            this.tCpu.detail.set_visible(true);
        } else {
            this.tCpu.detail.set_visible(false);
        }

        this.tMem.value.set_label(fmtMb(summary.totalPssKb));
        this.tMem.detail.set_label(`${fmtMb(summary.totalPrivateKb)} private · ${fmtMb(summary.totalSharedKb)} shared · RSS ${fmtMb(summary.totalRssKb)}`);
        this.tMem.detail.set_visible(true);
        if (summary.unreadableCount > 0) {
            this.tMem.warn.set_label(`+${summary.unreadableCount} unreadable (${fmtMb(summary.unreadableRssKb)} RSS excluded from PSS)`);
            this.tMem.warn.set_visible(true);
        } else {
            this.tMem.warn.set_visible(false);
        }

        const core = procs.find((p) => p.name === 'workspace-core');
        if (core) {
            const coreMem = core.pssKb !== null ? fmtMb(core.pssKb) : `${fmtMb(core.rssKb)} RSS`;
            this.tCore.value.set_label(`${core.cpu.toFixed(1)} % · ${coreMem}`);
            const corePriv = core.privateKb !== null ? `${fmtMb(core.privateKb)} private · ` : '';
            this.tCore.detail.set_label(`${corePriv}RSS ${fmtMb(core.rssKb)}`);
            this.tCore.detail.set_visible(true);
        } else {
            this.tCore.value.set_label('not running');
            this.tCore.detail.set_visible(false);
        }

        this.tJs.value.set_label(`${totals.js.n} procs · ${totals.js.cpu.toFixed(1)} % · ${fmtMb(totals.js.pssKb)}`);
        this.tJs.detail.set_label(`${fmtMb(totals.js.privateKb)} private · RSS ${fmtMb(totals.js.rssKb)}`);
        this.tJs.detail.set_visible(true);

        this.stale.set_visible(procs.some((p) => p.stale));

        const notes = [];
        const hot = procs.filter((p) => p.aboveExpected);
        if (hot.length) {
            notes.push(`Above expected CPU: ${hot.map((p) => `${p.name} (${p.cpu.toFixed(0)}%, expected ${p.expected})`).join(', ')}`);
        }
        if (recentExits.length) {
            notes.push(`Exited (last 2m): ${recentExits.slice(0, 3).map((e) => `${e.name} (peak ${e.peakCpu.toFixed(0)}% CPU, ${fmtMb(e.peakPssKb)}, ${e.ageSecs}s ago)`).join(' · ')}`);
        }
        if (notes.length) {
            this.activity.set_label(notes.join('   |   '));
            this.activity.set_visible(true);
        } else {
            this.activity.set_visible(false);
        }

        for (const k of CPU_KINDS) this.cpuChart.legend[k].setValue(`${totals[k].cpu.toFixed(1)}%`);
        for (const k of MEM_BUCKETS) {
            const kb = k === 'shared' ? summary.totalSharedKb : totals[k].privateKb;
            this.memChart.legend[k].setValue(fmtMb(kb));
        }

        this.cpuChart.setSeries(CPU_KINDS.map((k) => ({ color: PALETTE[k], values: this.hist.cpu[k] })));
        this.memChart.setSeries(MEM_BUCKETS.map((k) => ({ color: PALETTE[k], values: this.hist.mem[k] })));

        const allRows = summary.totalSharedKb > 0 ? [...procs, sharedRow] : procs;
        const byPid = new Map();
        for (let i = 0; i < this.store.get_n_items(); i++) {
            const r = this.store.get_item(i);
            byPid.set(r.pid, r);
        }
        const seen = new Set();
        for (const p of allRows) {
            seen.add(p.pid);
            const hit = byPid.get(p.pid);
            if (hit) hit.update(p);
            else this.store.append(new ProcRow(p));
        }
        for (let i = this.store.get_n_items() - 1; i >= 0; i--) {
            if (!seen.has(this.store.get_item(i).pid)) this.store.remove(i);
        }
        const vadj = this.scroller.get_vadjustment();
        const wasAtTop = !vadj || vadj.get_value() <= 1;
        const colSorter = this.view.get_sorter()?.get_primary_sort_column?.()?.get_sorter?.();
        if (colSorter) colSorter.changed(Gtk.SorterChange.DIFFERENT);
        else this.sorted.get_sorter()?.changed(Gtk.SorterChange.DIFFERENT);
        if (wasAtTop && vadj && !this._pinTopIdle) {
            this._pinTopIdle = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
                this._pinTopIdle = 0;
                if (!this._torn) this.scroller.get_vadjustment()?.set_value(0);
                return GLib.SOURCE_REMOVE;
            });
        }
        this.renderSelected();
    }

    teardown() {
        this._torn = true;
        if (this._pinTopIdle) { GLib.source_remove(this._pinTopIdle); this._pinTopIdle = 0; }
    }

    renderSelected() {
        const item = this.selection.get_selected_item();
        if (!item) {
            this.selTitle.set_label('Select a row for its own graphs');
            for (const li of [this.selPrivLeg, this.selPssLeg, this.selRssLeg, this.selSharedLeg]) li.set_visible(false);
            this.selCpu.setSeries([]);
            this.selMem.setSeries([]);
            return;
        }
        if (item.isShared) {
            const s = this.sampler.seriesFor(-1);
            this.selTitle.set_label(`Shared runtimes & libraries (${item.role})`);
            this.selPrivLeg.set_visible(false);
            this.selPssLeg.set_visible(false);
            this.selRssLeg.set_visible(false);
            this.selSharedLeg.set_visible(true);
            this.selSharedLeg.setValue(fmtMb(item.privateKb));
            this.selCpu.setSeries([]);
            this.selMem.setSeries([{ color: PALETTE.shared, values: s.pss }]);
            return;
        }
        const s = this.sampler.seriesFor(item.pid);
        this.selTitle.set_label(`${item.name} (pid ${item.pid}) · CPU and memory`);
        this.selSharedLeg.set_visible(false);
        this.selPrivLeg.set_visible(true);
        this.selPssLeg.set_visible(true);
        this.selRssLeg.set_visible(true);
        this.selPrivLeg.setValue(fmtMb(item.privateKb));
        this.selPssLeg.setValue(fmtMb(item.pssKb));
        this.selRssLeg.setValue(fmtMb(item.rssKb));
        this.selCpu.setSeries([{ color: PALETTE.single, values: s.cpu }]);
        this.selMem.setSeries([
            { color: PALETTE.rss, values: s.rss, dashed: true, fill: false },
            { color: PALETTE.pss, values: s.pss, fill: true },
            { color: PALETTE.single, values: s.priv, fill: true },
        ]);
    }
}

// ---- Compact (overlay) view -------------------------------------------------------
class CompactView {
    constructor(onExpand) {
        this.widget = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, margin_start: 8, margin_end: 8, margin_bottom: 8 });
        const handle = new Gtk.WindowHandle();
        const hb = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 6 });
        hb.add_css_class('monitor-overlay-handle');
        hb.append(new Gtk.Label({ label: 'Workspace', hexpand: true, xalign: 0 }));
        const expand = new Gtk.Button({ icon_name: 'view-fullscreen-symbolic', tooltip_text: 'Back to full window' });
        expand.add_css_class('monitor-header-round');
        expand.connect('clicked', onExpand);
        hb.append(expand);
        handle.set_child(hb);
        this.widget.append(handle);

        this.cpu = new TimeSeriesChart({ ceiling: 100, unit: '%', height: 108, stacked: false });
        this.mem = new TimeSeriesChart({ ceiling: null, format: (v) => `${(v / 1024).toFixed(0)}M`, height: 108, stacked: true });
        this.widget.append(this.cpu);
        this.widget.append(this.mem);
        this.line1 = new Gtk.Label({ xalign: 0, css_classes: ['monitor-legend-value'] });
        this.line2 = new Gtk.Label({ xalign: 0, ellipsize: 3, css_classes: ['dim-label'] });
        this.widget.append(this.line1);
        this.widget.append(this.line2);
    }

    update(sample, hist) {
        const { totals, procs, summary } = sample;
        const core = procs.find((p) => p.name === 'workspace-core');
        this.line1.set_label(`core ${core ? core.cpu.toFixed(0) : '-'}% · JS ${totals.js.cpu.toFixed(0)}% · ${fmtMb(summary.totalPssKb)} PSS`);
        const top = procs.slice(0, 3).map((p) => `${p.name} ${p.cpu.toFixed(0)}%`).join('  ');
        this.line2.set_label(top);
        if (hist) {
            this.cpu.setSeries(CPU_KINDS.map((k) => ({ color: PALETTE[k], values: hist.cpu[k] })));
            this.mem.setSeries(MEM_BUCKETS.map((k) => ({ color: PALETTE[k], values: hist.mem[k] })));
        }
    }
}

// ---- Application --------------------------------------------------------------------
const app = new Gtk.Application({ application_id: 'org.workspacedesktop.Monitor', flags: Gio.ApplicationFlags.NON_UNIQUE });
let win = null;

app.connect('activate', () => {
    if (win) { win.present(); return; }
    const argv = ARGV;
    const argOf = (flag) => { const i = argv.indexOf(flag); return i >= 0 ? argv[i + 1] : null; };
    const requestedPage = argOf('--page') ?? 'processes';
    const startPage = ['processes', 'state', 'config', 'logs'].includes(requestedPage) ? requestedPage : 'processes';
    const screenshotPath = argOf('--screenshot');

    win = new Gtk.ApplicationWindow({ application: app, title: 'Workspace Monitor', default_width: 1180, default_height: 780 });
    win.add_css_class('workspace-monitor');
    try { const gs = Gtk.Settings.get_default(); if (gs) gs.gtk_decoration_layout = ':close'; } catch (e) { /* env decides */ }
    try {
        const provider = new Gtk.CssProvider();
        provider.load_from_path(GLib.build_filenamev([SELF_DIR, 'style.css']));
        Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    } catch (e) { logError(e, 'workspace-monitor: style.css failed to load'); }
    win._themeWatches = theme?.installUserTheme({ Gtk, Gdk, Gio, GLib });

    const sampler = new Sampler({ history: 120 });
    const procs = new ProcessesPage(sampler);
    const state = new StateView();
    const configView = new ConfigView();
    const logs = new LogsView();

    const stack = new Gtk.Stack({ transition_type: Gtk.StackTransitionType.CROSSFADE, vexpand: true });
    stack.add_titled(procs.widget, 'processes', 'Processes');
    stack.add_titled(state, 'state', 'State');
    stack.add_titled(configView, 'config', 'Config');
    stack.add_titled(logs, 'logs', 'Logs');

    let activePage = startPage;
    let isCompact = argv.includes('--compact');
    let latestSample = null;

    const syncPageActivity = () => {
        state.setActive(!isCompact && activePage === 'state');
        configView.setActive(!isCompact && activePage === 'config');
        if (!isCompact && activePage === 'processes' && latestSample) procs.render(latestSample);
        if (!isCompact && activePage === 'logs') logs.recolour();
        if (isCompact && latestSample) compact.update(latestSample, procs.hist);
    };

    // Header: pill switcher + matching round compact toggle button
    const header = new Gtk.HeaderBar({ show_title_buttons: true });
    const switcher = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 4 });
    switcher.add_css_class('monitor-switcher');
    let first = null;
    for (const [id, label] of [['processes', 'Processes'], ['state', 'State'], ['config', 'Config'], ['logs', 'Logs']]) {
        const b = new Gtk.ToggleButton({ label });
        if (first) b.set_group(first); else first = b;
        b.connect('toggled', () => {
            if (b.get_active()) {
                activePage = id;
                stack.set_visible_child_name(id);
                syncPageActivity();
            }
        });
        if (id === startPage) b.set_active(true);
        switcher.append(b);
    }
    header.set_title_widget(switcher);

    const compactBtn = new Gtk.Button({ icon_name: 'view-restore-symbolic', tooltip_text: 'Compact floating square' });
    compactBtn.add_css_class('monitor-header-round');
    header.pack_end(compactBtn);
    win.set_titlebar(header);

    const full = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    full.append(stack);
    const compact = new CompactView(() => setCompact(false));
    win.set_child(full);

    const setCompact = (on, presentNow = true) => {
        isCompact = Boolean(on);
        if (presentNow) win.set_visible(false);
        if (isCompact) {
            header.set_visible(false);
            win.set_decorated(false);
            win.add_css_class('monitor-overlay');
            win.set_child(compact.widget);
            win.set_resizable(false);
            win.set_size_request(COMPACT, COMPACT);
            win.set_default_size(COMPACT, COMPACT);
        } else {
            win.set_child(full);
            win.remove_css_class('monitor-overlay');
            win.set_size_request(-1, -1);
            win.set_resizable(true);
            win.set_decorated(true);
            header.set_visible(true);
            win.set_default_size(1180, 780);
        }
        syncPageActivity();
        if (presentNow) win.present();
    };
    compactBtn.connect('clicked', () => setCompact(true));

    const tick = () => {
        latestSample = sampler.tick();
        procs.recordHistory(latestSample);
        state.setProcessSample(latestSample);
        if (isCompact) {
            compact.update(latestSample, procs.hist);
        } else if (activePage === 'processes') {
            procs.render(latestSample);
        } else if (activePage === 'logs') {
            logs.recolour();
        } else if (activePage === 'config') {
            configView.recolour();
        }
        return GLib.SOURCE_CONTINUE;
    };
    tick();
    syncPageActivity();
    const timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1000, tick);

    let shotTimer = 0;
    win.connect('close-request', () => {
        GLib.source_remove(timer);
        if (shotTimer) { GLib.source_remove(shotTimer); shotTimer = 0; }
        procs.teardown();
        logs.teardown();
        state.teardown();
        configView.teardown();
        return false;
    });
    if (isCompact) setCompact(true, false);
    win.present();

    if (screenshotPath) {
        shotTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 3500, () => {
            shotTimer = 0;
            try {
                const paintable = new Gtk.WidgetPaintable({ widget: win });
                const w = win.get_width(), h = win.get_height();
                const snap = new Gtk.Snapshot();
                paintable.snapshot(snap, w, h);
                const node = snap.to_node();
                const tex = win.get_renderer().render_texture(node, null);
                tex.save_to_png(screenshotPath);
                print(`screenshot written: ${screenshotPath}`);
            } catch (e) { logError(e, 'screenshot failed'); }
            app.quit();
            return GLib.SOURCE_REMOVE;
        });
    }
});

await app.runAsync([system.programInvocationName]);
