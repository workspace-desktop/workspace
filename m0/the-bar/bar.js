#!/usr/bin/env -S gjs -m
//
// the-bar — top bar for the Workspace shell.
//
// GJS + GTK4 + gtk4-layer-shell. This file is now a THIN HOST: it sets up the
// layer-shell window with three persistent slot boxes (start / center / end), builds
// the shared the-core D-Bus proxies once, and hands them to the ExtensionHost. Every
// actual bar item (clock, workspace switcher, settings gear) is a disk-loaded,
// hot-reloadable extension under extensions/ — see extensions.js + EXTENSIONS.md.
//
// Run pointed at the Core's Wayland socket:
//   WAYLAND_DISPLAY=wayland-1 GDK_BACKEND=wayland gjs -m bar.js

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import LayerShell from 'gi://Gtk4LayerShell';
import system from 'system';

import { ExtensionHost } from './extensions.js';
import { loadConfig, resolveConfigPath, ensureUserConfig, writeBarEdit, resolveBar } from './config.js';
import { applyLayerShell, updateLayerShell } from './surface.js';
import { attachEditor } from './editor.js';
import { attachInbar } from './inbar.js';

// the-bar's own dir, so config.js can resolve the in-tree default regardless of CWD.
const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());

const BUS_NAME = 'org.theshell.Core';
const CORE_PATH = '/org/theshell/Core';
const WS_PATH = '/org/theshell/Workspaces';

const CoreIface = `
<node>
  <interface name="org.theshell.Core1">
    <method name="GetSnapshot">
      <arg type="a{sv}" direction="out" name="state"/>
    </method>
    <method name="Quit"/>
    <signal name="Ready"/>
  </interface>
</node>`;

const WorkspacesIface = `
<node>
  <interface name="org.theshell.Workspaces1">
    <method name="Activate">
      <arg type="u" direction="in" name="id"/>
    </method>
    <method name="SetLayout">
      <arg type="u" direction="in" name="workspace"/>
      <arg type="s" direction="in" name="mode"/>
    </method>
    <signal name="ActiveChanged">
      <arg type="u" name="id"/>
    </signal>
    <property name="ActiveWorkspace" type="u" access="read"/>
  </interface>
</node>`;

const CoreProxy = Gio.DBusProxy.makeProxyWrapper(CoreIface);
const WorkspacesProxy = Gio.DBusProxy.makeProxyWrapper(WorkspacesIface);

const app = new Gtk.Application({ application_id: 'org.theshell.Bar' });

app.connect('activate', () => {
    // Fail fast if the compositor doesn't speak wlr-layer-shell.
    if (!LayerShell.is_supported()) {
        printerr('the-bar: FATAL — compositor does not support wlr-layer-shell');
        system.exit(1);
    }

    // Load the shell config (bars/panels). Always succeeds — falls back to a single top
    // bar. For now we still build the one hardcoded top bar below; a later change makes
    // this drive one layer-shell surface per configured bar.
    const config = loadConfig(SELF_DIR);
    log(`the-bar: config has ${config.bars.length} bar(s): ${config.bars.map((b) => b.id).join(', ')}`);

    // The bar surface is driven by the FIRST enabled config bar (one configurable bar for
    // now; a surface PER config bar is the next step). Edge / mode / length / size /
    // exclusive all flow from the config via surface.js.
    let barCfg = config.bars.find((b) => b.enabled) || config.bars[0];
    log(`the-bar: building '${barCfg.id}' (mode=${barCfg.mode}, edge=${barCfg.edge}, length=${barCfg.length})`);

    const win = new Gtk.ApplicationWindow({ application: app });
    // Layer-shell setup MUST happen before the window is realized/presented.
    const derived = applyLayerShell(LayerShell, win, barCfg);

    // The CenterBox + slot boxes follow the bar's orientation: horizontal for top/bottom
    // edges, vertical for left/right.
    const horizontal = derived.orientation === 'horizontal';
    const ORIENT = horizontal ? Gtk.Orientation.HORIZONTAL : Gtk.Orientation.VERTICAL;
    const bar = new Gtk.CenterBox({ orientation: ORIENT });
    // A little inset along the bar so the first/last widgets aren't flush to the corners.
    bar[horizontal ? 'margin_start' : 'margin_top'] = 8;
    bar[horizontal ? 'margin_end' : 'margin_bottom'] = 8;
    // Pin the cross-axis thickness so async-loading (empty) slots don't balloon the window
    // to GTK's ~200px default; size 0 (auto) → a sane default thickness. Content can still
    // grow it past this floor. A free bar instead sizes to its width×height (0 = natural), so it
    // starts at the configured size, not the thickness pin (reconcileSurface keeps them in sync).
    const THICKNESS = barCfg.size > 0 ? barCfg.size : 32;
    if (barCfg.mode === 'free') {
        bar.set_size_request(...freeSizeRequest(barCfg, horizontal, THICKNESS));
    } else {
        bar.set_size_request(horizontal ? -1 : THICKNESS, horizontal ? THICKNESS : -1);
    }
    const slots = {
        start: new Gtk.Box({ spacing: 8, orientation: ORIENT }),
        center: new Gtk.Box({ spacing: 8, orientation: ORIENT }),
        end: new Gtk.Box({ spacing: 8, orientation: ORIENT }),
    };
    bar.set_start_widget(slots.start);
    bar.set_center_widget(slots.center);
    bar.set_end_widget(slots.end);

    // Shared D-Bus proxies, built once and reused by every extension via ctx.
    const core = CoreProxy(Gio.DBus.session, BUS_NAME, CORE_PATH);
    const ws = WorkspacesProxy(Gio.DBus.session, BUS_NAME, WS_PATH);

    const host = new ExtensionHost({ slots, core, ws, getBarEdge: () => barCfg.edge });
    // Seed extension placement overrides BEFORE discovery starts, so an overridden extension
    // mounts at its target slot the first time (no mount-then-move flash).
    host.applyPlacement(barCfg.items || []);
    host.start();
    host.setSpacers(barCfg.items || [], horizontal); // layout spacers (empty flex/space items)

    // Wrap the bar in an overlay so the editor can hang a resize handle over its inner edge.
    // The overlay measures ONLY the bar (we never call set_measure_overlay), so
    // bar.set_size_request stays the sole thickness lever — the handle adds nothing to the size.
    const overlay = new Gtk.Overlay();
    overlay.set_child(bar);
    win.set_child(overlay);
    installHandleCss();

    // A thin drag handle on the bar's INNER edge (opposite the anchored edge). Hidden until the
    // editor opens; dragging it resizes the bar thickness live (via the editor's set({ size })).
    const handle = new Gtk.Box({ visible: false });
    handle.add_css_class('bar-resize-handle');
    overlay.add_overlay(handle);
    // Cursors are immutable — build the two once instead of per setHandleEdge call (it runs on
    // every size drag-update).
    const cursorNS = Gdk.Cursor.new_from_name('ns-resize', null);
    const cursorEW = Gdk.Cursor.new_from_name('ew-resize', null);
    function setHandleEdge(edge) {
        const A = Gtk.Align;
        if (edge === 'top' || edge === 'bottom') {
            handle.set_halign(A.FILL);
            handle.set_valign(edge === 'top' ? A.END : A.START);
            handle.set_size_request(-1, 8);
            handle.set_cursor(cursorNS);
        } else {
            handle.set_valign(A.FILL);
            handle.set_halign(edge === 'left' ? A.END : A.START);
            handle.set_size_request(8, -1);
            handle.set_cursor(cursorEW);
        }
    }
    setHandleEdge(barCfg.edge);

    win.present();

    // Re-apply a bar's surface (edge / size / mode / layer / margins) to the LIVE window
    // without rebuilding it — so editing stays instant and the editor popover stays open. A
    // signature guard skips a redundant re-commit (e.g. the watcher firing after the editor
    // already applied the same change) so an open popover isn't disturbed by a no-op configure.
    let _lastSig = null;
    // Spacers depend on items + orientation, NOT the surface sig below (which omits items). Track
    // them separately so a spacer-only preview still re-lays-out even when the surface is unchanged.
    let _lastItemsSig = JSON.stringify([barCfg.items || null, horizontal]);
    // Late-bound: re-seats the in-bar insertion points after a placement change, and
    // re-baselines an open editor after a disk reconcile (attachInbar/attachEditor exist
    // only after reconcileSurface/reconcileFromDisk are defined; no-ops until then).
    let inbarSync = () => {};
    let editorRefresh = () => {};
    function reconcileSurface(cfg) {
        // Orientation follows the edge (top/bottom = horizontal); derive it without the full
        // surface update so spacers re-apply even when the surface early-returns.
        const horiz0 = cfg.edge === 'top' || cfg.edge === 'bottom';
        const itemsSig = JSON.stringify([cfg.items || null, horiz0]);
        if (itemsSig !== _lastItemsSig) {
            _lastItemsSig = itemsSig;
            host.applyPlacement(cfg.items || []); // extension add/remove/move/reorder (live)
            host.setSpacers(cfg.items || [], horiz0);
            inbarSync(); // markers back into the (possibly re-mounted) gaps
        }
        // mode + x/y/width/height are in the sig so a free-mode move/resize (which leaves
        // edge/size/margin untouched) still re-commits instead of hitting the early-return.
        const sig = JSON.stringify([cfg.mode, cfg.edge, cfg.length, cfg.align, cfg.exclusive, cfg.size, cfg.layer, cfg.margin, cfg.keyboard, cfg.x, cfg.y, cfg.width, cfg.height]);
        if (sig === _lastSig) return;
        _lastSig = sig;
        const d = updateLayerShell(LayerShell, win, cfg);
        const horiz = d.orientation === 'horizontal';
        const ORIENT2 = horiz ? Gtk.Orientation.HORIZONTAL : Gtk.Orientation.VERTICAL;
        for (const w of [bar, slots.start, slots.center, slots.end]) w.set_orientation(ORIENT2);
        // Reset the inset to the new along-axis (clear all 4 first so a flipped edge is clean).
        for (const m of ['margin_start', 'margin_end', 'margin_top', 'margin_bottom']) bar[m] = 0;
        bar[horiz ? 'margin_start' : 'margin_top'] = 8;
        bar[horiz ? 'margin_end' : 'margin_bottom'] = 8;
        const thick = cfg.size > 0 ? cfg.size : 32;
        if (cfg.mode === 'free') {
            // Free bars size to width×height (0 = natural on that axis); the single-corner anchor
            // lets the un-anchored edges take the request.
            bar.set_size_request(...freeSizeRequest(cfg, horiz, thick));
        } else {
            bar.set_size_request(horiz ? -1 : thick, horiz ? thick : -1);
        }
        setHandleEdge(cfg.edge); // re-pin the resize handle to the (possibly new) inner edge
        // Request a relayout + the next frame-clock paint, so GDK commits the queued
        // gtk4-layer-shell state promptly. (The actual fix is compositor-side: the-core now
        // sends frame callbacks on damage-less frames, which is what unfreezes GDK's frame clock
        // so a live anchor change re-commits without needing a stray input event. No main-loop
        // pumping — that was fighting the wrong layer.)
        win.queue_resize();
        win.queue_draw();
        const surface = win.get_surface();
        const clock = surface && surface.get_frame_clock();
        if (clock) clock.request_phase(Gdk.FrameClockPhase.LAYOUT | Gdk.FrameClockPhase.PAINT);
    }

    // Re-read the config and apply it. The whole surface + items[] (extensions AND spacers) now
    // reconcile LIVE via reconcileSurface → applyPlacement/setSpacers, so only a change that needs
    // a fresh window restarts: a different bar selected or this bar disabled. (`output`/monitor
    // selection isn't wired yet — changing it is a no-op until per-output placement lands.)
    function reconcileFromDisk() {
        rawBarCache = null; // config may have changed on disk — drop the cached raw bar
        const next = loadConfig(SELF_DIR);
        const cfg = next.bars.find((b) => b.id === barCfg.id) || next.bars.find((b) => b.enabled) || next.bars[0];
        if (!cfg) return;
        if (cfg.id !== barCfg.id || !cfg.enabled) {
            log('the-bar: structure changed; restarting to apply');
            app.quit();
            return;
        }
        barCfg = cfg;
        reconcileSurface(cfg);
        editorRefresh(cfg); // an OPEN editor re-baselines to the new on-disk reality
    }

    // The raw (unresolved) config bar by id, so a preview re-resolves cleanly — esp. mode
    // presets, which would be shadowed if we re-resolved an already-resolved bar. Cached: a drag
    // fires preview() at pointer-motion rate, and the on-disk config can't change mid-edit (it's
    // only written on commit) — so we parse once and drop the cache whenever we reconcile from
    // disk (commit / discard / external edit), the only moments the file can differ.
    let rawBarCache = null;
    function loadRawBar(id) {
        if (rawBarCache && rawBarCache.id === id) return rawBarCache.bar;
        const fallback = { id };
        const path = resolveConfigPath(SELF_DIR);
        if (!path) return fallback;
        try {
            const [ok, bytes] = GLib.file_get_contents(path);
            if (!ok) return fallback;
            const raw = JSON.parse(new TextDecoder().decode(bytes));
            const found = Array.isArray(raw.bars) && raw.bars.find((b) => b && b.id === id);
            const bar = found || fallback;
            rawBarCache = { id, bar };
            return bar;
        } catch (e) {
            return fallback;
        }
    }

    // Right-click the bar background → an in-place editor with a LIVE preview + Save/Discard.
    //  - preview: re-arrange the bar to (raw + pending) WITHOUT writing the config
    //  - commit:  persist `pending` to the user config (never the in-tree default)
    //  - discard: reconcile back to the on-disk config (reverts the preview)
    const writeTarget = ensureUserConfig(SELF_DIR);
    const editor = attachEditor(overlay, () => barCfg, {
        preview: (pending) => {
            const resolved = resolveBar({ ...loadRawBar(barCfg.id), ...pending });
            if (resolved) reconcileSurface(resolved);
        },
        commit: (pending) => {
            if (Object.keys(pending).length) {
                // On a write failure, return false WITHOUT reconciling: the editor stays open
                // with the preview still showing, so the user sees the Save didn't take (rather
                // than the change silently vanishing) and can retry or Discard.
                if (!writeTarget) {
                    log('the-bar: Save had no writable config; change not persisted');
                    return false;
                }
                if (!writeBarEdit(writeTarget, barCfg.id, pending)) {
                    log('the-bar: could not write edit; change not persisted');
                    return false;
                }
            }
            reconcileFromDisk(); // success → reconcile to the saved config
            return true;
        },
        discard: () => reconcileFromDisk(),
        // Editor palette: every extension the bar knows about (mounted, or on-disk but hidden), so
        // the "+ Add extension" picker + the per-extension rows can see auto-mounted ones too.
        listExtensions: () => host.listExtensions(),
    }, { handle });

    // In-bar editing chrome: "+" insertion points in the gaps while the editor is open, and
    // a right-click context menu on every mounted item (any time). Editor open → edits merge
    // into its pending preview (one Save/Discard); closed → they commit straight to the user
    // config, same failure handling as the editor's Save.
    const inbar = attachInbar({
        overlay,
        slots,
        host,
        getBarCfg: () => barCfg,
        editor,
        commitItems: (items) => {
            if (!writeTarget || !writeBarEdit(writeTarget, barCfg.id, { items })) {
                log('the-bar: could not write item edit; change not persisted');
                return false; // the menu that asked stays open — a failed edit is visible
            }
            reconcileFromDisk();
            return true;
        },
    });
    inbarSync = () => inbar.sync();
    editorRefresh = (cfg) => editor.refreshBase(cfg);
    // Edit mode toggles the insertion points (markers exist only while the popover shows).
    editor.popover.connect('show', () => inbar.sync());
    editor.popover.connect('closed', () => inbar.sync());
    // An ASYNC mount (a re-enabled extension finishing its import) lands after the
    // reconcile-time sync — re-seat the markers around it when it does.
    host.onContentChanged = () => inbar.sync();

    watchConfig(() => reconcileFromDisk());
});

// Size request for a free bar: width×height (0 = natural on that axis), but the CROSS-axis floors
// to the thickness so empty async-loading slots don't balloon toward GTK's default toplevel size
// (the same floor the edge-anchored path keeps). horiz → cross-axis is height; else width.
function freeSizeRequest(cfg, horiz, thick) {
    let w = cfg.width > 0 ? cfg.width : -1;
    let h = cfg.height > 0 ? cfg.height : -1;
    if (horiz && h < 0) h = thick;
    else if (!horiz && w < 0) w = thick;
    return [w, h];
}

// A subtle resize-handle strip, brighter on hover, plus the in-bar insertion "+" markers
// (quiet until hovered, then blue). Added once (activate runs once per app).
function installHandleCss() {
    const css = new Gtk.CssProvider();
    css.load_from_string(
        '.bar-resize-handle { background-color: rgba(120,140,255,0.35); }' +
            '.bar-resize-handle:hover { background-color: rgba(120,140,255,0.7); }' +
            '.bar-insert-point { padding: 0 2px; min-width: 14px; min-height: 14px; font-size: 11px; color: rgba(120,140,255,0.8); background-color: rgba(120,140,255,0.10); border-radius: 4px; }' +
            '.bar-insert-point:hover { color: #ffffff; background-color: rgba(80,110,255,0.95); }'
    );
    const display = Gdk.Display.get_default();
    if (display) {
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
}

// Watch the resolved config file for changes (debounced; handles editors that save
// atomically via temp-file + rename, like the extension watcher does). Keeps a
// module-level reference so the monitor isn't garbage-collected.
let _configMonitor = null;
function watchConfig(onChange) {
    const path = resolveConfigPath(SELF_DIR);
    if (!path) return;
    try {
        const file = Gio.File.new_for_path(path);
        const dir = file.get_parent();
        const base = file.get_basename();
        if (!dir) return;
        _configMonitor = dir.monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
        let debounce = 0;
        _configMonitor.connect('changed', (_m, f, other, event) => {
            const names = [f && f.get_basename(), other && other.get_basename()];
            if (!names.includes(base)) return;
            const E = Gio.FileMonitorEvent;
            if (
                ![E.CHANGES_DONE_HINT, E.CREATED, E.RENAMED, E.MOVED_IN, E.DELETED].includes(event)
            )
                return;
            if (debounce) GLib.Source.remove(debounce);
            debounce = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 200, () => {
                debounce = 0;
                onChange();
                return GLib.SOURCE_REMOVE;
            });
        });
    } catch (e) {
        logError(e, 'the-bar: could not watch the config file');
    }
}

app.run([system.programInvocationName, ...system.programArgs]);
