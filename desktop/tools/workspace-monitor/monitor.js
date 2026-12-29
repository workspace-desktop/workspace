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
import system from 'system';

import { MIN_SHOWN_KB, MONITOR_NAME, Sampler, fmtMb } from './lib/procs.js';
import { CPU_KINDS, MEM_BUCKETS, ProcessesPage } from './lib/processes.js';
import { TimeSeriesChart, PALETTE } from './lib/chart.js';
import { LogsView } from './lib/logs.js';
import { StateView } from './lib/state.js';
import { ConfigView } from './lib/config-view.js';

const SELF_DIR = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
const THEME_JS = GLib.build_filenamev([SELF_DIR, '..', '..', 'workspace-theme', 'theme.js']);
const theme = await import(GLib.filename_to_uri(THEME_JS, null)).catch(() => null);

const COMPACT = 340;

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
        this.line1 = new Gtk.Label({ xalign: 0, ellipsize: 3, css_classes: ['monitor-overlay-line', 'monitor-legend-value'] });
        this.line2 = new Gtk.Label({ xalign: 0, ellipsize: 3, css_classes: ['monitor-overlay-line', 'dim-label'] });
        this.widget.append(this.line1);
        this.widget.append(this.line2);
    }

    update(sample, hist) {
        const { totals, procs, summary, compositor: core } = sample;
        const swap = summary.totalSwapKb >= MIN_SHOWN_KB ? ` + ${fmtMb(summary.totalSwapKb)} swap` : '';
        this.line1.set_label(`core ${core ? core.cpu.toFixed(0) : '-'}% · JS ${totals.js.cpu.toFixed(0)}% · ${fmtMb(summary.totalPssKb)} PSS${swap}`);
        const top = procs.filter((p) => p.name !== MONITOR_NAME).slice(0, 3).map((p) => `${p.name} ${p.cpu.toFixed(0)}%`).join('  ');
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

    /** Bring the page in view up to date. A window nobody can see draws and asks nothing. */
    const drawPage = () => {
        if (win.suspended) return;
        if (isCompact) compact.update(latestSample, procs.hist);
        else if (activePage === 'processes') procs.render(latestSample);
        else if (activePage === 'logs') logs.recolour();
        else if (activePage === 'config') configView.recolour();
    };
    const syncPageActivity = () => {
        state.setActive(!isCompact && activePage === 'state' && !win.suspended);
        configView.setActive(!isCompact && activePage === 'config' && !win.suspended);
        if (latestSample) drawPage();
    };
    const suspendedWatch = win.connect('notify::suspended', syncPageActivity);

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
        drawPage();
        return GLib.SOURCE_CONTINUE;
    };
    tick();
    syncPageActivity();
    const timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1000, tick);

    let shotTimer = 0;
    win.connect('close-request', () => {
        GLib.source_remove(timer);
        if (shotTimer) { GLib.source_remove(shotTimer); shotTimer = 0; }
        win.disconnect(suspendedWatch);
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
