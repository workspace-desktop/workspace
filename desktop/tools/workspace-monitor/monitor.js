// Workspace Monitor — a debugging window for the shell itself.
//
//   Processes: every process that IS the shell, named by component (not "gjs"),
//              tagged Rust / JS / X11, with CPU and memory graphs and a table.
//   Logs:      the session log, live, filtered.
//   State:     what the compositor reports over the shell bus — windows,
//              workspaces, outputs — refreshed on its own change signals.
//
// Two shapes: a normal resizable window that tiles like any app, and a compact
// floating square to leave over whatever you are watching. The compact shape is a
// fresh fixed-size toplevel (min == max), which the Mixed layout's auto-float rule
// floats; no privileged bus call is involved (Windows1.SetState is a stub on main).
//
//   run-monitor.sh [--page processes|logs|state] [--compact] [--screenshot PATH]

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

const SELF_DIR = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
// The user's theme.css, when installed alongside the shell (workspace-theme lives two
// directories up in both the payload and the source tree). Loaded before the
// window, because an import started under a running app could finish late or
// never, and the window then kept the built-in look.
// A real file URI: `#` or `?` in a checkout path would otherwise be read as
// fragment/query and the theme silently not load.
const THEME_JS = GLib.build_filenamev([SELF_DIR, '..', '..', 'workspace-theme', 'theme.js']);
const theme = await import(GLib.filename_to_uri(THEME_JS, null)).catch(() => null);

const KIND_LABEL = { rust: 'Rust', js: 'JS', x11: 'X11', other: 'Helper' };
// Every kind the totals carry: the graphs must agree with the tiles and the table,
// helpers included.
const KINDS = ['rust', 'js', 'x11', 'other'];
const COMPACT = 340; // the floating square's side, logical px

// ---- the process row (a GObject so ColumnView/sorters can hold it) --------------
const ProcRow = GObject.registerClass({ Signals: { changed: {} } },
    class ProcRow extends GObject.Object {
        _init(p) { super._init(); Object.assign(this, p); }
        /** New sample for a live pid: the bound cells listen for `changed` and
         *  re-render — mutating fields alone never reaches a ColumnView. */
        update(p) { Object.assign(this, p); this.emit('changed'); }
    });

function badge(kind) {
    const l = new Gtk.Label({ label: KIND_LABEL[kind] ?? kind, valign: Gtk.Align.CENTER });
    l.add_css_class(`monitor-badge-${kind in KIND_LABEL ? kind : 'other'}`);
    return l;
}

function tile(label) {
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2, hexpand: true });
    box.add_css_class('monitor-tile');
    const value = new Gtk.Label({ label: '—', xalign: 0, css_classes: ['monitor-tile-value'] });
    box.append(value);
    box.append(new Gtk.Label({ label, xalign: 0, css_classes: ['monitor-tile-label'] }));
    box.value = value;
    return box;
}

// ---- Processes page -------------------------------------------------------------
class ProcessesPage {
    constructor(sampler) {
        this.sampler = sampler;
        this.widget = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10, margin_top: 10, margin_bottom: 10, margin_start: 12, margin_end: 12 });

        const tiles = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 10 });
        this.tCpu = tile('shell CPU (of one core)');
        this.tMem = tile('shell RSS');
        this.tCore = tile('workspace-core');
        this.tJs = tile('JS components');
        for (const t of [this.tCpu, this.tMem, this.tCore, this.tJs]) tiles.append(t);
        this.widget.append(tiles);
        this.stale = new Gtk.Label({ label: 'installed binary changed since start — a relog runs the new one', halign: Gtk.Align.START, visible: false });
        this.stale.add_css_class('monitor-badge-stale');
        this.widget.append(this.stale);

        const charts = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 10, homogeneous: true });
        this.cpuChart = new TimeSeriesChart({ ceiling: 100, unit: '%', height: 130 });
        this.memChart = new TimeSeriesChart({ ceiling: null, unit: 'MB', format: (v) => `${(v / 1024).toFixed(0)} MB`, height: 130 });
        charts.append(this.chartBox('CPU by language', this.cpuChart, KINDS));
        charts.append(this.chartBox('Memory (RSS) by language', this.memChart, KINDS));
        this.widget.append(charts);

        // Table
        this.store = new Gio.ListStore({ item_type: ProcRow });
        const selection = new Gtk.SingleSelection({ model: this.store, autoselect: false });
        this.selection = selection;
        const view = new Gtk.ColumnView({ model: selection, hexpand: true, vexpand: true, show_row_separators: false });
        const col = (title, width, render, sortKey) => {
            const factory = new Gtk.SignalListItemFactory();
            factory.connect('setup', (_f, item) => item.set_child(render.setup ? render.setup() : new Gtk.Label({ xalign: 0 })));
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
        // A comparator's result is coerced to an integer Gtk.Ordering: a fractional
        // difference (0.1% vs 0.9%) would become 0 — return the sign only.
        const num = (get) => (a, b) => Math.sign(get(b) - get(a)) || 0;
        col('Component', 170, text((p) => p.name), (a, b) => a.name.localeCompare(b.name));
        col('Kind', 70, { setup: () => new Gtk.Box({}), bind: (w, p) => { for (let c = w.get_first_child(); c; c = w.get_first_child()) w.remove(c); w.append(badge(p.kind)); } }, (a, b) => a.kind.localeCompare(b.kind));
        col('PID', 70, text((p) => String(p.pid)), num((p) => p.pid));
        const cpuCol = col('CPU %', 80, text((p) => p.cpu.toFixed(1)), num((p) => p.cpu));
        col('RSS', 90, text((p) => fmtMb(p.rssKb)), num((p) => p.rssKb));
        col('PSS', 90, text((p) => (p.pssKb === null ? '…' : fmtMb(p.pssKb))), num((p) => p.pssKb ?? 0));
        col('Threads', 70, text((p) => String(p.threads)), num((p) => p.threads));
        col('Up', 80, text((p) => fmtUptime(p.uptimeSecs)), num((p) => p.uptimeSecs ?? 0));
        col('Role', 110, text((p) => p.role));
        col('Unit', 220, text((p) => p.unit)).set_expand(true); // the last column takes the rest: no bare strip beside the rows
        // Default sort: CPU descending — click any header to change. Selected
        // explicitly: an unset column sorter keeps insertion order.
        this.sorted = new Gtk.SortListModel({ model: this.store, sorter: view.get_sorter() });
        selection.set_model(this.sorted);
        view.sort_by_column(cpuCol, Gtk.SortType.ASCENDING); // the comparator is descending by value
        const wrap = new Gtk.ScrolledWindow({ vexpand: true, child: view, min_content_height: 180 });
        wrap.add_css_class('monitor-procs');
        this.widget.append(wrap);

        // Selected process: its own graphs
        this.selTitle = new Gtk.Label({ label: 'Select a row for its own graphs', xalign: 0, css_classes: ['monitor-section'] });
        this.widget.append(this.selTitle);
        const selCharts = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 10, homogeneous: true });
        this.selCpu = new TimeSeriesChart({ ceiling: 100, unit: '%', height: 100 });
        this.selMem = new TimeSeriesChart({ ceiling: null, format: (v) => `${(v / 1024).toFixed(0)} MB`, height: 100 });
        selCharts.append(this.selCpu);
        selCharts.append(this.selMem);
        this.widget.append(selCharts);
        selection.connect('notify::selected-item', () => this.renderSelected());
        this.selectedPid = null;
    }

    chartBox(title, chart, kinds) {
        const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4 });
        const head = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 14 });
        head.append(new Gtk.Label({ label: title, xalign: 0, css_classes: ['monitor-section'], hexpand: true }));
        chart.legend = {};
        for (const k of kinds) { const li = new LegendItem(PALETTE[k], KIND_LABEL[k]); chart.legend[k] = li; head.append(li); }
        box.append(head);
        box.append(chart);
        return box;
    }

    update(sample) {
        const { procs, totals } = sample;
        const allCpu = procs.reduce((s, p) => s + p.cpu, 0);
        const allRss = procs.reduce((s, p) => s + p.rssKb, 0);
        this.tCpu.value.set_label(`${allCpu.toFixed(1)} %`);
        this.tMem.value.set_label(fmtMb(allRss));
        const core = procs.find((p) => p.name === 'workspace-core');
        this.tCore.value.set_label(core ? `${core.cpu.toFixed(1)} % · ${fmtMb(core.rssKb)}` : 'not running');
        this.tJs.value.set_label(`${totals.js.n} procs · ${totals.js.cpu.toFixed(1)} % · ${fmtMb(totals.js.rssKb)}`);
        this.stale.set_visible(procs.some((p) => p.stale));

        // aggregate histories per kind
        this.hist ??= { cpu: Object.fromEntries(KINDS.map((k) => [k, []])), mem: Object.fromEntries(KINDS.map((k) => [k, []])) };
        for (const k of KINDS) {
            this.hist.cpu[k].push(totals[k].cpu); this.hist.mem[k].push(totals[k].rssKb);
            if (this.hist.cpu[k].length > 120) { this.hist.cpu[k].shift(); this.hist.mem[k].shift(); }
            this.cpuChart.legend[k].setValue(`${totals[k].cpu.toFixed(1)}%`);
            this.memChart.legend[k].setValue(fmtMb(totals[k].rssKb));
        }
        const series = (h) => KINDS.map((k) => ({ color: PALETTE[k], values: h[k] }));
        this.cpuChart.setSeries(series(this.hist.cpu));
        this.memChart.setSeries(series(this.hist.mem));

        // table: update rows in place, add/remove by pid
        const byPid = new Map();
        for (let i = 0; i < this.store.get_n_items(); i++) { const r = this.store.get_item(i); byPid.set(r.pid, { r, i }); }
        const seen = new Set();
        for (const p of procs) {
            seen.add(p.pid);
            const hit = byPid.get(p.pid);
            if (hit) hit.r.update(p);
            else this.store.append(new ProcRow(p));
        }
        for (let i = this.store.get_n_items() - 1; i >= 0; i--) if (!seen.has(this.store.get_item(i).pid)) this.store.remove(i);
        this.sorted.get_sorter()?.changed(Gtk.SorterChange.DIFFERENT);
        this.renderSelected();
    }

    renderSelected() {
        const item = this.selection.get_selected_item();
        if (!item) {
            // The selected process exited (autoselect is off): its pid, title and
            // last graphs must not stay up as if it were alive.
            this.selTitle.set_label('Select a row for its own graphs');
            this.selCpu.setSeries([]);
            this.selMem.setSeries([]);
            return;
        }
        const s = this.sampler.seriesFor(item.pid);
        this.selTitle.set_label(`${item.name} (pid ${item.pid}) — CPU and RSS`);
        this.selCpu.setSeries([{ color: PALETTE.single, values: s.cpu }]);
        this.selMem.setSeries([{ color: PALETTE.single, values: s.rss }]);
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
        const expand = new Gtk.Button({ icon_name: 'view-fullscreen-symbolic', tooltip_text: 'Back to the full window' });
        expand.connect('clicked', onExpand);
        hb.append(expand);
        handle.set_child(hb);
        this.widget.append(handle);
        this.cpu = new TimeSeriesChart({ ceiling: 100, unit: '%', height: 110 });
        this.mem = new TimeSeriesChart({ ceiling: null, format: (v) => `${(v / 1024).toFixed(0)}M`, height: 110 });
        this.widget.append(this.cpu);
        this.widget.append(this.mem);
        this.line1 = new Gtk.Label({ xalign: 0, css_classes: ['monitor-legend-value'] });
        this.line2 = new Gtk.Label({ xalign: 0, css_classes: ['dim-label'] });
        this.widget.append(this.line1);
        this.widget.append(this.line2);
    }
    update(sample, hist) {
        const { totals, procs } = sample;
        const core = procs.find((p) => p.name === 'workspace-core');
        this.line1.set_label(`core ${core ? core.cpu.toFixed(0) : '–'}%  ·  JS ${totals.js.cpu.toFixed(0)}%  ·  ${fmtMb(procs.reduce((s, p) => s + p.rssKb, 0))}`);
        const top = procs.slice(0, 3).map((p) => `${p.name} ${p.cpu.toFixed(0)}%`).join('  ');
        this.line2.set_label(top);
        if (hist) {
            const series = (h) => KINDS.map((k) => ({ color: PALETTE[k], values: h[k] }));
            this.cpu.setSeries(series(hist.cpu));
            this.mem.setSeries(series(hist.mem));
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
    const startPage = argOf('--page') ?? 'processes';
    const screenshotPath = argOf('--screenshot');

    win = new Gtk.ApplicationWindow({ application: app, title: 'Workspace Monitor', default_width: 1100, default_height: 760 });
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
    const logs = new LogsView();
    const state = new StateView();

    const stack = new Gtk.Stack({ transition_type: Gtk.StackTransitionType.CROSSFADE, vexpand: true });
    stack.add_titled(procs.widget, 'processes', 'Processes');
    stack.add_titled(logs, 'logs', 'Logs');
    stack.add_titled(state, 'state', 'State');

    // Header: pill switcher + compact toggle
    const header = new Gtk.HeaderBar({ show_title_buttons: true });
    const switcher = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 4 });
    switcher.add_css_class('monitor-switcher');
    let first = null;
    for (const [id, label] of [['processes', 'Processes'], ['logs', 'Logs'], ['state', 'State']]) {
        const b = new Gtk.ToggleButton({ label });
        if (first) b.set_group(first); else first = b;
        b.connect('toggled', () => { if (b.get_active()) stack.set_visible_child_name(id); });
        if (id === startPage) b.set_active(true);
        switcher.append(b);
    }
    header.set_title_widget(switcher);
    const compactBtn = new Gtk.Button({ icon_name: 'view-restore-symbolic', tooltip_text: 'Compact floating square' });
    header.pack_end(compactBtn);
    win.set_titlebar(header);

    const full = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    full.append(stack);
    const compact = new CompactView(() => setCompact(false));
    // The two shapes swap the window's child outright: a Gtk.Stack is homogeneous
    // by default and would measure BOTH pages, so the fixed-size square inherited
    // the full page's natural size and never shrank.
    win.set_child(full);

    // Two shapes by RE-MAPPING the window. A mapped GTK4 window keeps the size the
    // compositor configured (a tile), so shrinking in place does nothing; hiding and
    // presenting again creates a fresh toplevel: with `resizable=false` at a fixed
    // size the layout's auto-float rule floats it (min == max), and a resizable
    // one tiles like any app. No privileged bus call, no compositor changes.
    let isCompact = false;
    const setCompact = (on) => {
        isCompact = on;
        win.set_visible(false);
        if (on) {
            header.set_visible(false);
            win.set_titlebar(null);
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
            win.set_titlebar(header);
            header.set_visible(true);
            win.set_default_size(1100, 760);
        }
        win.present();
    };
    compactBtn.connect('clicked', () => setCompact(true));

    // Sampling
    const tick = () => {
        const sample = sampler.tick();
        logs.recolour();
        procs.update(sample);
        compact.update(sample, procs.hist);
        return GLib.SOURCE_CONTINUE;
    };
    tick();
    const timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1000, tick);

    let shotTimer = 0;
    win.connect('close-request', () => {
        GLib.source_remove(timer);
        if (shotTimer) { GLib.source_remove(shotTimer); shotTimer = 0; } // closed before the snapshot: no quit from a dead window
        logs.teardown();
        state.teardown();
        return false;
    });
    win.present();
    if (argv.includes('--compact')) setCompact(true);

    if (screenshotPath) {
        // Render the window to a PNG (dev aid for PR screenshots), then quit.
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

// Not run(): after a top-level await it would block every later promise.
await app.runAsync([system.programInvocationName]); // our flags come from the ARGV global; GApplication must not parse them
