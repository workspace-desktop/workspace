#!/usr/bin/env -S gjs -m
//
// workspace-bar — the shell's bars (top bar, docks, …), ONE layer-shell surface per enabled
// config bar.
//
// GJS + GTK4 + gtk4-layer-shell. This file is a THIN HOST: for every enabled bar in
// the config it builds a layer-shell window with three persistent slot boxes
// (start / center / end) and hands them to that bar's own ExtensionHost. Every actual
// bar item (clock, workspace switcher, dock icons) is a disk-loaded, hot-reloadable
// extension under extensions/ — see extensions.js + EXTENSIONS.md. Bars appear,
// change and disappear LIVE as the config changes (the wallpaper's "new bar" menu,
// the in-place editor, hand edits) — no process restart.
//
// Run pointed at the Core's Wayland socket:
//   WAYLAND_DISPLAY=wayland-1 GDK_BACKEND=wayland gjs -m bar.js

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { installUserTheme, motionCurve, readReducedAnimations, translucencyState } from '../workspace-theme/theme.js';
import { ease as easeCurve, stretch } from '../workspace-theme/easing.js';
import { watchConfig } from '../workspace-theme/config-path.js';
import { barAlpha, barAlphaClass, barHasOverride } from '../workspace-theme/translucency.js';
import { instanceKey, orphanedScreens, resolveHomes } from './homes.js';
import { closeNotification, sendNotification } from './notify.js';
import { afterIntro, animationScale } from './intro-wait.js';
import { reportLaunchScreens } from '../workspace-launcher/apps.js';

let _themeMonitor = null; // keeps the theme file watch alive
// Called when Core1.BlurActive flips or `shell` changes; set once the bars exist.
let _onTranslucency = null;
import LayerShell from 'gi://Gtk4LayerShell';
import system from 'system';

import { ExtensionHost, initFaultLedger, inspectQuarantined } from './extensions.js';
import { buildBarInspection, exportBarInspector } from './inspect.js';
import { startWatchdog } from './faults.js';
import { loadConfig, resolveConfigPath, ensureUserConfig, writeBarEdit, deleteBar, resolveBar } from './config.js';
import { applyLayerShell, updateLayerShell, namespaceFor } from './surface.js';
import { barPlacements } from './items.js';
import { NATURAL_SIZE, fitSize, roomFor } from './fit.js';
import { attachEditor } from './editor.js';
import { attachInbar } from './inbar.js';
import { INSERT_CSS } from './insert.js';
import { TRAY_CSS } from './tray.js';

// workspace-bar's own dir, so config.js can resolve the in-tree default regardless of CWD.
const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());

const BUS_NAME = 'org.workspacedesktop.Core';
const CORE_PATH = '/org/workspacedesktop/Core';
const WS_PATH = '/org/workspacedesktop/Workspaces';

const CoreIface = `
<node>
  <interface name="org.workspacedesktop.Core1">
    <method name="GetSnapshot">
      <arg type="a{sv}" direction="out" name="state"/>
    </method>
    <method name="Lock"/>
    <method name="Quit"/>
    <method name="Confirm">
      <arg type="s" direction="in" name="title"/>
      <arg type="s" direction="in" name="body"/>
      <arg type="s" direction="out" name="decision"/>
    </method>
    <signal name="Ready"/>
  </interface>
</node>`;

const WorkspacesIface = `
<node>
  <interface name="org.workspacedesktop.Workspaces1">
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

// A click on a bar or dock button tells the Core about the launch, so the app
// opens on that bar's screen even if the pointer moves on while it starts.
reportLaunchScreens();
const app = new Gtk.Application({ application_id: 'org.workspacedesktop.Bar' });

// GTK's 'activate' fires on EVERY org.gtk.Application.Activate D-Bus call — which any
// session-bus peer can make (and every `gjs bar.js` relaunch does). Re-running the body
// below would leak every bar window and stack duplicate config/theme monitors + D-Bus
// proxies (a remote resource-exhaustion): build once, ever.
let _started = false;

app.connect('activate', () => {
    if (_started) return;

    // Fail fast if the compositor doesn't speak wlr-layer-shell.
    if (!LayerShell.is_supported()) {
        printerr('workspace-bar: FATAL: compositor does not support wlr-layer-shell');
        system.exit(1);
    }

    // The process must outlive its windows: a config edit can disable every bar and a
    // later edit can bring one back, all without a restart. (GTK quits an app whose
    // last window closes unless held.)
    app.hold();

    // Liveness heartbeat (Stage 2): pings the systemd watchdog / touches the
    // dev-supervisor heartbeat every 2s. If an extension callback hangs the main
    // loop, the ping stops → the supervisor kills+restarts us → the crash
    // breadcrumb attributes the hang to that extension on the next start.
    startWatchdog();
    initFaultLedger();

    installHandleCss();

    // Shared D-Bus proxies, built once and reused by every bar's ExtensionHost.
    const core = CoreProxy(Gio.DBus.session, BUS_NAME, CORE_PATH);
    const ws = WorkspacesProxy(Gio.DBus.session, BUS_NAME, WS_PATH);
    const writeTarget = ensureUserConfig(SELF_DIR);

    /** Live bar instances by `instanceKey(barId, connector)` — a bar on every screen
     *  (`output: all`) or an orphan sharing a screen with its native is several
     *  instances of one config id. */
    const bars = new Map();
    /** The user's answer per unplugged screen: 'this' | 'unplugged' | 'both'. Kept for
     *  the session only — a cable swap must not rewrite the config — and forgotten the
     *  moment the screen comes back, so each screen gets its own bars again. */
    const orphanChoices = new Map();
    /** Grace timers per unplugged screen (see `askAboutOrphans`). */
    const orphanGrace = new Map();
    /** Notification ids per unplugged screen, so a second ask replaces the first. */
    const orphanNotice = new Map();
    /** Where each unplugged screen's bars landed, from the last resolution. */
    const orphanLanding = new Map();
    /**
     * Consecutive empty-bar self-heals per bar INSTANCE (bar id + screen). The heal REPLACES the instance, and
     * its once-per-instance guard is reset by that replacement — so a persistent fault
     * (every extension failing to mount, a quarantined set, a bad config) heals, comes
     * back empty, heals again, forever at the 1.5s check cadence. Counting across
     * rebuilds is what actually bounds it: without this, two bars rebuilt ~4x a second
     * for 100k+ cycles, which reads as a flickering bar you cannot click (user report).
     * Cleared as soon as a check finds the bar populated, so a later, genuinely
     * transient fault still gets its retries.
     */
    const healAttempts = new Map();
    /** Bar ids we've already reported as unhealable, so the notice is logged once. */
    const healGaveUp = new Set();
    const MAX_HEALS = 1;

    // Reconcile the RUNNING set of bars against the on-disk config: build the new,
    // destroy the gone/disabled, live-reconcile the rest. Every config-change source
    // (editor Save, the wallpaper's "new bar" menu, hand edits) funnels through here.
    function syncBars() {
        const config = loadConfig(SELF_DIR);
        if (!config.unreadable) _shellCfg = config.shell ?? null;
        const want = config.bars.filter((b) => b.enabled);
        log(`workspace-bar: config has ${config.bars.length} bar(s), ${want.length} enabled`);

        // Which screen each bar goes on is homes.js's decision (pure, tested): the
        // primary, every screen, a pinned port — or, for a pinned port that is gone,
        // the biggest screen left, as an orphan listed first so it sits outermost.
        const monitors = liveMonitors();
        const homes = resolveHomes(want, monitors, primaryConnector(), orphanChoices);
        const wantKeys = new Set(homes.map((h) => instanceKey(h.bar.id, h.connector)));
        for (const [key, inst] of [...bars]) {
            if (!wantKeys.has(key)) {
                log(`workspace-bar: removing bar '${key}'`);
                try {
                    inst.destroy();
                } catch (e) {
                    logError(e, `workspace-bar: teardown of '${key}' failed (continuing)`);
                }
                bars.delete(key);
            }
        }
        for (const home of homes) {
            const cfg = home.bar;
            const key = instanceKey(cfg.id, home.connector);
            const inst = bars.get(key);
            // The container type is fixed at build (CenterBox for `fill`, plain Box
            // otherwise — see buildBar); a live edit crossing that boundary rebuilds.
            // Output is applied at BUILD (set_monitor before map): an edit that
            // changes it needs a rebuild, same as crossing the fill boundary.
            const sameHome = inst && inst.outputCfg === (cfg.output || 'primary')
                && inst.orphanOf === home.orphanOf;
            if (inst && sameHome && inst.fillLayout === (cfg.length === 'fill')) inst.reconcile(cfg);
            else if (inst) {
                // DEFER the rebuild: syncBars is called synchronously from the
                // bar's own editor commit path, and destroying the instance here
                // would tear down the very popover/handles the caller is still
                // unwinding through. The idle runs after the commit returns; it
                // re-enters syncBars so the rebuild uses the config CURRENT at
                // that moment (another edit may have landed meanwhile).
                if (!inst.rebuildQueued) {
                    inst.rebuildQueued = true;
                    log(`workspace-bar: rebuilding bar '${key}' (length layout changed)`);
                    GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
                        // Only OUR instance: an outputs rebuild in between may have
                        // put a fresh one under this key, which must not be torn
                        // down again for a change it was built with.
                        const cur = bars.get(key);
                        if (cur === inst) {
                            cur.destroy();
                            bars.delete(key);
                        }
                        syncBars();
                        return GLib.SOURCE_REMOVE;
                    });
                }
            } else {
                const where = home.connector
                    ? ` on ${home.connector}${home.orphanOf ? ` (its own screen ${home.orphanOf} is gone)` : ''}`
                    : '';
                log(`workspace-bar: building '${cfg.id}'${where} (mode=${cfg.mode}, edge=${cfg.edge}, length=${cfg.length})`);
                bars.set(key, buildBar(cfg, home, key));
            }
        }
        orphanLanding.clear();
        for (const h of homes) if (h.orphanOf && h.connector) orphanLanding.set(h.orphanOf, h.connector);
        // Screens some enabled bar is still pinned to but that are not here: the
        // set an orphan can exist for, BEFORE the user's answer filters any out.
        const live = monitors.map((m) => m.connector);
        const pinnedAway = new Set(want
            .map((b) => b.output || 'primary')
            .filter((o) => o !== 'primary' && o !== 'all' && !live.includes(o)));
        askAboutOrphans(orphanedScreens(homes), (conn) => !live.includes(conn) && pinnedAway.has(conn));
    }
    /** The Gdk monitors as homes.js wants them: an identity + logical size. Gdk may
     *  leave a connector name null; such a monitor gets an opaque per-position id
     *  (`anon:<index>`) so it still counts as a screen of its own — for `output: all`
     *  and as a possible landing for orphans — rather than collapsing into one
     *  nameless default. `monitorByConnector` resolves it back. */
    function liveMonitors() {
        const out = [];
        const mons = Gdk.Display.get_default()?.get_monitors?.();
        if (!mons) return out;
        for (let i = 0; i < mons.get_n_items(); i++) {
            const m = mons.get_item(i);
            const g = m.get_geometry();
            const c = m.get_connector?.() || `anon:${i}`;
            out.push({ connector: c, width: g.width, height: g.height });
        }
        return out;
    }
    // A screen with bars on it was unplugged. Its bars are already up on the biggest
    // screen left, outermost, next to that screen's own — so nothing has stopped
    // working. Wait out a cable swap first (ORPHAN_GRACE_MS: long enough to move a
    // plug, short enough that a real change is asked about promptly); if the screen
    // is still gone, ask which set to keep. No answer means both stay. The answer
    // lasts until the screen returns, when every screen gets its own bars back.
    const ORPHAN_GRACE_MS = 20 * 1000;
    function askAboutOrphans(orphaned, stillOrphanable) {
        // State ends when the screen came BACK, or when no enabled bar is pinned to
        // it any more (deleted, disabled, re-homed while it was unplugged) — judged
        // by the live monitor set and the config, not by the homes: after "keep this
        // screen's bars" the orphans are filtered out of the homes while the screen
        // is still gone, and that must not read as a return. Forget the
        // timer and the answer, and close the notice, which is sticky and would
        // otherwise keep claiming a screen is unplugged.
        for (const conn of new Set([...orphanGrace.keys(), ...orphanChoices.keys(), ...orphanNotice.keys()])) {
            if (stillOrphanable(conn)) continue;
            const t = orphanGrace.get(conn);
            if (t) GLib.source_remove(t);
            const nid = orphanNotice.get(conn);
            if (nid) closeNotification(nid);  // to the current owner: the notice is ours either way
            orphanGrace.delete(conn);
            orphanChoices.delete(conn);
            orphanNotice.delete(conn);
        }
        for (const conn of orphaned) {
            if (orphanChoices.has(conn) || orphanGrace.has(conn) || orphanNotice.has(conn)) continue;
            orphanGrace.set(conn, GLib.timeout_add(GLib.PRIORITY_DEFAULT, ORPHAN_GRACE_MS, () => {
                orphanGrace.delete(conn);
                // Still gone, still pinned, still unanswered? (A return or a config
                // edit in the meantime cleared us above; belt and braces here.)
                if (orphanChoices.has(conn)) return GLib.SOURCE_REMOVE;
                if (liveMonitors().some((m) => m.connector === conn)) return GLib.SOURCE_REMOVE;
                const landing = orphanLanding.get(conn) ?? 'another screen';
                orphanNotice.set(conn, 0);
                sendNotification({
                    summary: `Screen ${conn} disconnected`,
                    body: `Its bars moved to ${landing}. Which bars do you want to keep?`,
                    timeoutMs: 0,
                    actions: [
                        { key: 'this', label: `Keep ${landing}'s bars` },
                        { key: 'unplugged', label: `Keep ${conn}'s bars` },
                        { key: 'both', label: 'Both' },
                    ],
                    onAction: (key) => {
                        if (!['this', 'unplugged', 'both'].includes(key)) return;
                        // A button on a notice that outlived its screen's absence (the
                        // screen returned, or its bar was reconfigured, before the
                        // notice could be taken down): not an answer to anything.
                        if (!orphanNotice.has(conn)) return;
                        orphanNotice.delete(conn);
                        orphanChoices.set(conn, key);
                        log(`workspace-bar: ${conn} stays unplugged; keeping `
                            + (key === 'both' ? 'both sets of bars' : key === 'this' ? `${landing}'s bars` : `${conn}'s bars`));
                        syncBars();
                    },
                    // Closed without an answer (dismissed, expired): that IS an
                    // answer — leave both — and the question is not asked again
                    // for this unplug.
                    onClose: (reason) => {
                        orphanNotice.delete(conn);
                        // Reason 3 = closed by a CloseNotification call — that is US,
                        // taking the notice down because the screen came back. Not an
                        // answer: recording 'both' for a screen that is present would
                        // skip the grace and the ask on its NEXT unplug.
                        if (reason === 3) return;
                        if (!orphanChoices.has(conn)) orphanChoices.set(conn, 'both');
                    },
                }).then((id) => {
                    // 0 = no daemon answered. Same as no answer: both sets stay,
                    // and a session without a daemon is not asked on every rebuild.
                    if (id === 0) {
                        if (orphanNotice.has(conn)) orphanChoices.set(conn, 'both');
                        orphanNotice.delete(conn);
                    } else if (orphanNotice.has(conn)) {
                        orphanNotice.set(conn, id);
                    } else {
                        // Cleanup ran while Notify was in flight (the screen came back,
                        // or its bar was reconfigured): the id it could not close then
                        // is closed now, so a sticky notice does not outlive its
                        // reason.
                        closeNotification(id);
                    }
                });
                return GLib.SOURCE_REMOVE;
            }));
        }
    }

// Corner radius via dynamic classes: bars in this process may each use a different
// radius, so one shared provider carries a `.bar-radius-<n>` rule per radius in use
// (regenerated when a new value appears) and each bar wears its class.
const _radiusRules = new Set();
let _radiusProvider = null;
function applyBarRadius(widget, radius) {
    const r = Math.max(0, Math.min(64, Math.round(radius)));
    for (const cls of widget.get_css_classes()) {
        if (cls.startsWith('bar-radius-')) widget.remove_css_class(cls);
    }
    if (r === 0) return;
    const display = Gdk.Display.get_default();
    if (display && !_radiusRules.has(r)) {
        // Record the radius only once its rule actually reached a display — adding it
        // first would latch a missing rule forever if the display wasn't up yet.
        _radiusRules.add(r);
        const rules = [..._radiusRules]
            .map((v) => `.bar-radius-${v} { border-radius: ${v}px; }`)
            .join(' ');
        if (_radiusProvider) Gtk.StyleContext.remove_provider_for_display(display, _radiusProvider);
        _radiusProvider = new Gtk.CssProvider();
        _radiusProvider.load_from_string(rules);
        Gtk.StyleContext.add_provider_for_display(display, _radiusProvider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    widget.add_css_class(`bar-radius-${r}`);
}

// Per-bar translucency (`bars[].transparency`, `bars[].blur`). A bar with an
// override, or on the bottom or background layer where the compositor does
// not blur, wears `.bar-alpha-<percent>`: one provider carries a rule per
// percent in use, tinted from the same @workspace_surface_tint as the shared
// rule. A bar without an override keeps the shared @workspace_surface_bg that
// workspace-theme generates, so both follow a theme that redefines the tint. The
// provider sits above the user theme: the user set this bar's value on
// purpose, and every shipped theme sets `background` on `.bar-surface`. The
// rule sets the whole `background`, so a theme gradient gives way to the
// flat tint on that one bar.
let _shellCfg = null; // `shell` from the last syncBars
const _alphaRules = new Set();
function applyBarAlpha(widget, cfg) {
    const state = translucencyState(Gdk);
    const want = state && barHasOverride(cfg)
        ? barAlphaClass(barAlpha(_shellCfg, cfg, state.blurActive))
        : null;
    for (const cls of widget.get_css_classes()) {
        if (cls.startsWith('bar-alpha-') && cls !== want) widget.remove_css_class(cls);
    }
    if (!want) return;
    const display = Gdk.Display.get_default();
    if (display && !_alphaRules.has(want)) {
        _alphaRules.add(want);
        let provider = display._workspaceBarAlphaProvider;
        if (!provider) {
            provider = new Gtk.CssProvider();
            display._workspaceBarAlphaProvider = provider;
            Gtk.StyleContext.add_provider_for_display(display, provider, Gtk.STYLE_PROVIDER_PRIORITY_USER + 1);
        }
        // The bar's popovers (calendar, quick settings, tray menus) are its CSS
        // descendants and take the same alpha in the panel tint: a bar with
        // blur off gets no blur behind its popovers either.
        provider.load_from_string([..._alphaRules]
            .map((c) => {
                const a = Number(c.slice(10)) / 100;
                return `.bar-surface.${c} { background-color: alpha(@workspace_surface_tint, ${a}); }`
                    + ` .bar-surface.${c} popover.workspace-menu > contents,`
                    + ` .bar-surface.${c} popover.workspace-menu > arrow { background-color: alpha(@workspace_panel_tint, ${a}); }`;
            })
            .join(' '));
    }
    widget.add_css_class(want);
}

const REDUCED_ANIMS = readReducedAnimations({ Gio, GLib });

// Bars that already played their login slide-in (per id, this process run) —
// live reconcile rebuilds must not replay it.
const _slidIn = new Set();

// Build ONE bar: its layer-shell window, slot boxes, extension host, resize
// handle, popup editor and in-bar chrome — everything closured per instance, so
// bars are fully independent (each mounts its own extension instances).
// The Core's configured primary connector (Outputs1.GetState), or null (unset /
// unreachable) — the caller then leaves the monitor unset and the compositor
// places the surface on ITS primary. One synchronous read per build.
function primaryConnector() {
    try {
        const r = Gio.DBus.session.call_sync(
            'org.workspacedesktop.Core', '/org/workspacedesktop/Outputs',
            'org.workspacedesktop.Outputs1', 'GetState', null, null,
            Gio.DBusCallFlags.NONE, 1000, null);
        const st = JSON.parse(r.deep_unpack()[0]);
        const outs = Array.isArray(st.outputs) ? st.outputs : [];
        const p = outs.find((o) => o && o.primary === true);
        return p && typeof p.name === 'string' ? p.name : null;
    } catch (e) {
        return null;
    }
}

// The Gdk monitor for a connector name, or null (unknown to Gdk yet, or no
// name): the layer surface's output is then left unset and the compositor
// puts it on the primary. WHICH connector a bar wants is homes.js's business.
function monitorByConnector(connector) {
    if (!connector) return null;
    const mons = Gdk.Display.get_default()?.get_monitors?.();
    if (!mons) return null;
    // `anon:<i>` is liveMonitors' name for a monitor Gdk left unnamed.
    const anon = /^anon:(\d+)$/.exec(connector);
    if (anon) {
        const i = Number(anon[1]);
        return i < mons.get_n_items() ? mons.get_item(i) : null;
    }
    for (let i = 0; i < mons.get_n_items(); i++) {
        const m = mons.get_item(i);
        if (m.get_connector?.() === connector) return m;
    }
    return null;
}

function buildBar(cfg0, home = { connector: null, orphanOf: null }, key = cfg0.id) {
        let barCfg = cfg0;

        const win = new Gtk.ApplicationWindow({ application: app });
        // The BAR SURFACE (the CenterBox below) carries the background + corner
        // radius; the window itself is transparent so rounded corners show the
        // scene behind them instead of window-background squares.
        win.add_css_class('workspace-bar-window');
        // Layer-shell setup MUST happen before the window is realized/presented.
        const derived = applyLayerShell(LayerShell, win, barCfg);
        // Home the bar on its configured output (default: the primary/"main"
        // screen). Must land before the window is mapped, like the rest of the
        // layer-shell setup.
        const mon = monitorByConnector(home.connector);
        if (mon) LayerShell.set_monitor(win, mon);
        // A visibility change can remap the layer with a new namespace.
        let liveNamespace = derived.namespace;

        // The CenterBox + slot boxes follow the bar's orientation: horizontal for
        // top/bottom edges, vertical for left/right.
        const horizontal = derived.orientation === 'horizontal';
        const ORIENT = horizontal ? Gtk.Orientation.HORIZONTAL : Gtk.Orientation.VERTICAL;
        // GTK4's CenterBox measures SYMMETRICALLY: natural length = 2×max(start,
        // end) + center, even when center/end are EMPTY (GtkCenterLayout, so not
        // overridable). A stretched `fill` bar never shows it — and needs the true
        // center-under-the-clock behavior — but a natural-sized bar (fit / fixed /
        // free) would DOUBLE its surface into a half-blank capsule. Those get a
        // plain Box: honest natural size, slots packed start→center→end. syncBars
        // rebuilds the bar when a live edit crosses the fill boundary.
        const isFill = barCfg.length === 'fill';
        // A non-fill bar is as long as its content. After each layout GtkWindow
        // stores the size it picked as its default size, and the next layout never
        // goes below that default. gtk4-layer-shell also hands the default size back
        // as the configure size on every axis that is not anchored at both ends. So
        // the window grew but never shrank: a dock kept its old width, with a gap,
        // after an icon left. A non-resizable window skips that store, so every
        // layout uses the natural size, including when an extension removes one of
        // its own widgets. Fill bars stay resizable: they take their length from
        // the compositor, and GDK would clamp it to the natural size through the
        // min=max hints it sets for a non-resizable window. Set once: syncBars
        // rebuilds the window when a live edit crosses the fill boundary.
        if (!isFill) win.set_resizable(false);
        const bar = isFill
            ? new Gtk.CenterBox({ orientation: ORIENT })
            : new Gtk.Box({ orientation: ORIENT });
        bar.add_css_class('bar-surface');
        if (barCfg.mode === 'dock') bar.add_css_class('bar-dock');
        bar.set_overflow(Gtk.Overflow.HIDDEN); // clip children to the rounded outline
        applyBarRadius(bar, barCfg.radius || 0);
        applyBarAlpha(bar, barCfg);
        // A little inset along the bar so the first/last widgets aren't flush to the
        // corners — as PADDING (inside the painted surface), never margins: the window
        // behind is transparent, and margins would leave see-through end slivers.
        bar.add_css_class(horizontal ? 'bar-surface-h' : 'bar-surface-v');
        // Pin the cross-axis thickness so async-loading (empty) slots don't balloon the
        // window to GTK's ~200px default; size 0 (auto) → a sane default thickness.
        // Content can still grow it past this floor. A free bar instead sizes to its
        // width×height (reconcileSurface keeps them in sync).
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
        if (isFill) {
            bar.set_start_widget(slots.start);
            bar.set_center_widget(slots.center);
            bar.set_end_widget(slots.end);
        } else {
            bar.append(slots.start);
            bar.append(slots.center);
            bar.append(slots.end);
            // Approximate the CenterBox roles when the surface is WIDER than its
            // content (a free bar with an explicit width/height): the center slot
            // absorbs the slack and centers its own content, which pushes the end
            // slot onto the trailing edge. A natural-size bar has no slack, so
            // this is invisible there. (alignBoxSlots re-applies on re-orient.)
            alignBoxSlots(slots, horizontal);
        }

        // A bar with more items than room reports a smaller size, so docks shrink
        // their icons. The bar itself keeps its configured thickness.
        let fitIdle = 0;
        let fitted = ''; // what the last fit saw: nothing to do while it stays
        const itemsLength = () => {
            const axis = bar.get_orientation();
            // The minimum: a long window title may shorten itself, an icon cannot.
            const lengths = [slots.start, slots.center, slots.end].map((s) => s.measure(axis, -1)[0]);
            return lengths.reduce((sum, v) => sum + v, 16); // and the bar's own padding
        };
        const fitItems = () => {
            const full = _lastSize || NATURAL_SIZE;
            if (barCfg.mode === 'free') return;
            const surface = win.get_surface();
            const geo = surface ? win.get_display().get_monitor_at_surface(surface)?.get_geometry() : null;
            if (!geo) return;
            const vertical = liveEdge === 'left' || liveEdge === 'right';
            const others = [...bars.values()].filter((b) => b !== instance && b.connector === home.connector)
                .map((b) => b.geometry()).filter((g) => g.reveal === 'always' && g.mode !== 'free');
            const room = roomFor(vertical ? geo.height : geo.width, { edge: liveEdge, margin: liveMargin }, others);
            const seen = () => `${itemsLength()}/${room}/${full}/${liveSize}`;
            if (seen() === fitted) return;
            fitSize({
                full, size: liveSize || full, room, length: itemsLength,
                apply: (size) => {
                    liveSize = size === full ? _lastSize : size;
                    host.notifyBarChanged();
                },
            });
            fitted = seen();
        };
        // In an idle: docks call this from inside the render that a fit triggers.
        const queueFit = () => {
            if (fitIdle) return;
            fitIdle = GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
                fitItems();
                fitIdle = 0;
                return GLib.SOURCE_REMOVE;
            });
        };

        // The geometry extensions see (ctx.barEdge / ctx.barSize): tracks every reconcile,
        // INCLUDING live previews — the editor re-arranges the bar before saving, and a
        // dock re-rendering from onBarChanged must see what is actually on screen.
        let liveCfg = barCfg;
        let liveEdge = barCfg.edge;
        let liveSize = barCfg.size;
        let liveMargin = barCfg.margin;
        const host = new ExtensionHost({
            hostKey: key,
            slots,
            core,
            ws,
            getBarEdge: () => liveEdge,
            getBarSize: () => liveSize,
            getBarMargin: () => liveMargin,
            barFill: isFill,
            onItemsChanged: () => queueFit(),
            getBarNamespace: () => liveNamespace,
        });
        // Seed extension placement overrides BEFORE discovery starts, so an overridden
        // extension mounts at its target slot the first time (no mount-then-move flash).
        host.applyPlacement(barPlacements(barCfg), barCfg.autoMount);
        host.start();
        host.setSpacers(barCfg.items || [], horizontal); // layout spacers (empty flex/space items)

        // Wrap the bar in an overlay so the editor can hang a resize handle over its
        // inner edge. The overlay measures ONLY the bar (never set_measure_overlay), so
        // bar.set_size_request stays the sole thickness lever.
        const overlay = new Gtk.Overlay();
        overlay.set_child(bar);
        win.set_child(overlay);

        // A thin drag handle on the bar's INNER edge (opposite the anchored edge).
        // Hidden until the editor opens; dragging it resizes the thickness live.
        const handle = new Gtk.Box({ visible: false });
        handle.add_css_class('bar-resize-handle');
        overlay.add_overlay(handle);
        // Cursors are immutable — build the two once instead of per setHandleEdge call
        // (it runs on every size drag-update).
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

        // reveal: overview — the GNOME dash. The bar is a NORMAL always-mapped bar; the
        // Core owns its visibility. A reveal:overview bar carries a `workspace-dash:`
        // namespace (see surface.js), and the Core maps it into the scene only while the
        // overview is open and unmaps it otherwise. workspace-bar deliberately does NOT try to
        // hide the window itself: set_visible(false) on a mapped wlr-layer-shell toplevel
        // tears down the surface and drops the WHOLE bar process's Wayland connection
        // (every bar shares it), and hiding the content only leaves stale pixels behind.
        // Login entry: the bar slides in from ITS edge (a top bar from above, a
        // dock from its side). It moves for about 380 ms on the layer-shell margin, on the
        // `animations.curve` motion curve (workspace-theme/easing.js), from
        // -(thickness) to the configured margin. Only on the bar's FIRST build
        // this process run (config edits reconcile in place and must not
        // re-slide). The exclusive zone is set from the start, so windows never
        // reflow during the slide — the bar just glides into its reserved band.
        // (Layer-shell margins may be negative: that's what puts it offscreen.)
        // The start margin is set before `win.present()`, so the bar does not
        // flash at its resting place on frame one. It waits off screen and starts
        // sliding once the Core's session intro is over (intro-wait.js), so the
        // slide is not hidden under it. The compositor moves bars that hide.
        let _slideTick = 0; // live while the login slide runs; a config edit cancels it
        let _slideWait = null; // cancels the wait for the intro
        let _slideRest = null; // puts the bar where the slide would have ended
        // Per INSTANCE: a bar on every screen, or an orphan next to a native of
        // the same id, are several instances that must each slide.
        const shouldSlide =
            !_slidIn.has(key) &&
            !REDUCED_ANIMS &&
            barCfg.reveal === 'always' &&
            barCfg.mode !== 'free';
        if (shouldSlide) {
            _slidIn.add(key);
            const EDGE = {
                top: LayerShell.Edge.TOP,
                bottom: LayerShell.Edge.BOTTOM,
                left: LayerShell.Edge.LEFT,
                right: LayerShell.Edge.RIGHT,
            };
            const edge = barCfg.edge || 'top';
            const finalMargin = derived.margins?.[edge] || 0;
            const travel = (barCfg.size || 32) + finalMargin + 8;
            let start = null;
            LayerShell.set_margin(win, EDGE[edge], -travel + finalMargin);
            _slideRest = () => LayerShell.set_margin(win, EDGE[edge], finalMargin);
            // After the intro this runs at once, and then there is no wait to cancel.
            let waiting = true;
            const stopWaiting = afterIntro(() => {
                waiting = false;
                _slideWait = null;
                const curve = motionCurve();
                const SLIDE_MS = 380 * animationScale() * stretch(curve);
                _slideTick = win.add_tick_callback((_w, clock) => {
                    const now = clock.get_frame_time() / 1000;
                    if (start === null) start = now;
                    const t = Math.min(1, (now - start) / SLIDE_MS);
                    const ease = easeCurve(curve, t);
                    LayerShell.set_margin(win, EDGE[edge], Math.round(-travel * (1 - ease) + finalMargin));
                    win.queue_resize();
                    if (t >= 1) {
                        LayerShell.set_margin(win, EDGE[edge], finalMargin);
                        win.queue_resize();
                        _slideTick = 0;
                        return GLib.SOURCE_REMOVE;
                    }
                    return GLib.SOURCE_CONTINUE;
                });
            });
            if (waiting) _slideWait = stopWaiting;
        }
        win.present();

        // Re-apply the bar's surface (edge / size / mode / layer / margins) to the LIVE
        // window without rebuilding it — so editing stays instant and the editor popover
        // stays open. A signature guard skips a redundant re-commit (e.g. the watcher
        // firing after the editor already applied the same change) so an open popover
        // isn't disturbed by a no-op configure.
        // The signature of what reconcileSurface applies to the surface. It starts
        // at the build's config, so a reconcile that changes nothing (a monitor
        // change, the config watcher) leaves the login slide alone.
        const surfaceSig = (cfg) => JSON.stringify([cfg.mode, cfg.edge, cfg.length, cfg.align, cfg.exclusive, cfg.size, cfg.layer, cfg.margin, cfg.keyboard, cfg.x, cfg.y, cfg.width, cfg.height, cfg.radius, cfg.reveal]);
        let _lastSig = surfaceSig(barCfg);
        let _lastEdge = barCfg.edge; // edge/size changes notify geometry-aware extensions
        let _lastSize = barCfg.size;
        // Spacers depend on items + orientation, NOT the surface sig below (which omits
        // items). Tracked separately so a spacer-only preview still re-lays-out.
        let _lastItemsSig = JSON.stringify([barPlacements(barCfg), horizontal, barCfg.autoMount]);
        // Late-bound: re-seats the in-bar insertion points after a placement change, and
        // re-baselines an open editor after a disk reconcile (attachInbar/attachEditor
        // exist only after reconcileSurface is defined; no-ops until then).
        let inbarSync = () => {};
        let editorRefresh = () => {};
        let closeTray = () => {};
        function reconcileSurface(cfg) {
            liveCfg = cfg;
            // Orientation follows the edge (top/bottom = horizontal); derive it without
            // the full surface update so spacers re-apply even on an early-return.
            const horiz0 = cfg.edge === 'top' || cfg.edge === 'bottom';
            const itemsSig = JSON.stringify([barPlacements(cfg), horiz0, cfg.autoMount]);
            if (itemsSig !== _lastItemsSig) {
                _lastItemsSig = itemsSig;
                host.applyPlacement(barPlacements(cfg), cfg.autoMount); // add/remove/move/reorder (live)
                host.setSpacers(cfg.items || [], horiz0);
                queueFit(); // a spacer changes the length and tells nobody
                inbarSync(); // markers back into the (possibly re-mounted) gaps
            }
            // mode + x/y/width/height are in the sig so a free-mode move/resize (which
            // leaves edge/size/margin untouched) still re-commits. reveal too: it
            // changes the namespace (and nothing else), which the block below applies.
            const sig = surfaceSig(cfg);
            if (sig === _lastSig) return;
            _lastSig = sig;
            closeTray(); // it opened for the old place
            // A live edit supersedes the login slide: cancel it so the animation
            // can't keep writing stale margins to a possibly-changed edge while
            // updateLayerShell applies the new surface. A bar still waiting for
            // the intro goes straight to its resting margin.
            if (_slideWait) {
                _slideWait();
                _slideWait = null;
                _slideRest?.();
            }
            if (_slideTick) {
                win.remove_tick_callback(_slideTick);
                _slideTick = 0;
            }
            const ns = namespaceFor(cfg);
            if (ns !== liveNamespace) {
                liveNamespace = ns;
                LayerShell.set_namespace(win, ns); // remaps itself if mapped
            }
            applyBarRadius(bar, cfg.radius || 0);
            const d = updateLayerShell(LayerShell, win, cfg);
            liveMargin = cfg.margin;
            const horiz = d.orientation === 'horizontal';
            const ORIENT2 = horiz ? Gtk.Orientation.HORIZONTAL : Gtk.Orientation.VERTICAL;
            for (const w of [bar, slots.start, slots.center, slots.end]) w.set_orientation(ORIENT2);
            if (!isFill) alignBoxSlots(slots, horiz); // expand axis follows orientation
            if (cfg.edge !== _lastEdge || cfg.size !== _lastSize) {
                _lastEdge = cfg.edge;
                _lastSize = cfg.size;
                // BEFORE the notify — listeners re-read ctx.barEdge / ctx.barSize.
                liveEdge = cfg.edge;
                liveSize = cfg.size;
                host.notifyBarChanged(); // docks re-orient + re-scale their icon stacks
            }
            // Re-orient the inset padding (see build: padding, never margins).
            if (cfg.mode === 'dock') bar.add_css_class('bar-dock');
            else bar.remove_css_class('bar-dock');
            bar.remove_css_class(horiz ? 'bar-surface-v' : 'bar-surface-h');
            bar.add_css_class(horiz ? 'bar-surface-h' : 'bar-surface-v');
            const thick = cfg.size > 0 ? cfg.size : 32;
            if (cfg.mode === 'free') {
                // Free bars size to width×height (0 = natural on that axis); the
                // single-corner anchor lets the un-anchored edges take the request.
                bar.set_size_request(...freeSizeRequest(cfg, horiz, thick));
            } else {
                bar.set_size_request(horiz ? -1 : thick, horiz ? thick : -1);
            }
            queueFit();
            setHandleEdge(cfg.edge); // re-pin the resize handle to the (possibly new) inner edge
            // Request a relayout + the next frame-clock paint, so GDK commits the queued
            // gtk4-layer-shell state promptly (the compositor sends frame callbacks on
            // damage-less frames, which keeps GDK's clock alive for this).
            win.queue_resize();
            win.queue_draw();
            const surface = win.get_surface();
            const clock = surface && surface.get_frame_clock();
            if (clock) clock.request_phase(Gdk.FrameClockPhase.LAYOUT | Gdk.FrameClockPhase.PAINT);
        }

        // The raw (unresolved) config bar by id, so a preview re-resolves cleanly —
        // esp. mode presets, which would be shadowed if we re-resolved an already-
        // resolved bar. Cached: a drag fires preview() at pointer-motion rate, and the
        // on-disk config can't change mid-edit (it's only written on commit) — parse
        // once, drop the cache whenever we reconcile from disk.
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
                const bar0 = found || fallback;
                rawBarCache = { id, bar: bar0 };
                return bar0;
            } catch (e) {
                return fallback;
            }
        }

        // Right-click the bar background → an in-place editor with a LIVE preview +
        // Save/Discard. Commits re-sync EVERY bar (a save can affect siblings, e.g. two
        // exclusive bars on one edge).
        const editor = attachEditor(overlay, () => barCfg, {
            preview: (pending) => {
                const resolved = resolveBar({ ...loadRawBar(barCfg.id), ...pending });
                if (resolved) reconcileSurface(resolved);
            },
            commit: (pending) => {
                if (Object.keys(pending).length) {
                    // On a write failure, return false WITHOUT reconciling: the editor
                    // stays open with the preview still showing, so the user sees the
                    // Save didn't take and can retry or Discard.
                    if (!writeTarget) {
                        log('workspace-bar: Save had no writable config; change not persisted');
                        return false;
                    }
                    if (!writeBarEdit(writeTarget, barCfg.id, pending)) {
                        log('workspace-bar: could not write edit; change not persisted');
                        return false;
                    }
                }
                rawBarCache = null;
                syncBars(); // success → reconcile every bar to the saved config
                return true;
            },
            discard: () => {
                rawBarCache = null;
                syncBars();
            },
            // Delete this bar from the config. syncBars() then reconciles the running set
            // and tears this instance down. Returns false (keeping the editor open) if the
            // write fails, so a failed delete is visible.
            delete: () => {
                if (!writeTarget || !deleteBar(writeTarget, barCfg.id)) {
                    log('workspace-bar: could not delete bar; not persisted');
                    return false;
                }
                rawBarCache = null;
                syncBars();
                return true;
            },
            // Editor palette: every extension this bar knows about (mounted, or on-disk
            // but hidden), so "+ Add extension" can offer auto-mounted ones too.
            listExtensions: () => host.listExtensions(),
            // Lift a crash/hang quarantine (Stage 1) so the editor can re-enable an
            // extension the bar auto-disabled after repeated faults.
            clearQuarantine: (uuid) => host.clearQuarantine(uuid),
        }, { handle });

        // In-bar editing chrome: plus signs in the gaps while the layout is edited, and a
        // right-click context menu on every mounted item (any time).
        const inbar = attachInbar({
            app,
            LayerShell,
            window: win,
            overlay,
            slots,
            packed: !isFill,
            still: REDUCED_ANIMS,
            host,
            getBarCfg: () => barCfg,
            editor,
            commitItems: (items) => {
                if (!writeTarget || !writeBarEdit(writeTarget, barCfg.id, { items })) {
                    log('workspace-bar: could not write item edit; change not persisted');
                    return false; // the menu that asked stays open — a failed edit is visible
                }
                rawBarCache = null;
                syncBars();
                return true;
            },
            // The plus signs are gone: a full bar has their room again, and an empty one
            // no longer looks filled to the watchdog below.
            left: () => {
                queueFit();
                scheduleEmptyCheck();
            },
        });
        inbarSync = () => inbar.sync();
        closeTray = () => inbar.closeTray();
        editorRefresh = (cfg) => editor.refreshBase(cfg);
        // The popup editor takes the place of the plus signs and the tray.
        editor.popover.connect('show', () => {
            inbar.closeTray();
            inbar.sync();
        });
        editor.popover.connect('closed', () => {
            inbar.sync();
            scheduleEmptyCheck();
        });
        host.onContentChanged = () => inbar.sync();

        // Empty-bar watchdog. A bar whose slots all end up childless is unusable
        // AND unfixable from the UI — the power menu and app grid live on it
        // (dogfooding report: both bars went empty and there was no way to log
        // out). Nothing should empty a configured bar, so treat it as a fault:
        // check shortly after any content change and, if the bar really has no
        // children while its config still lists enabled items, rebuild it once.
        let emptyCheck = 0;
        let emptyRebuild = 0;
        // Set BEFORE host.dispose() in destroy(). Tearing the host down unloads every
        // extension, and each unload fires onContentChanged — which would otherwise
        // schedule an empty-check on THIS, already-dying, instance. That check then
        // fired 1.5s later against slots that were empty precisely because we tore
        // them down, and destroyed whatever bar had since taken this id. Its teardown
        // scheduled another, so ONE output change (a monitor plugged, or Apply in
        // display settings) put the bars into a permanent 1.5s rebuild loop —
        // reproduced at 26 rebuilds in 14s before this guard.
        let destroyed = false;
        const slotsEmpty = () => {
            for (const slot of [slots.start, slots.center, slots.end]) {
                if (slot && slot.get_first_child()) return false;
            }
            return true;
        };
        const scheduleEmptyCheck = () => {
            // The CHECK always re-arms — only the REBUILD is capped. Gating the check
            // on the cap too would strand a bar that had used its rebuild: the recovery
            // branch below, which clears the cap, could never run again. A DESTROYED
            // instance is the one exception: its slots are empty because we emptied
            // them, and letting it arm is what produced the permanent rebuild loop.
            if (emptyCheck || destroyed) return;
            emptyCheck = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => {
                emptyCheck = 0;
                // The editor previews changes, so a bar without parts is no fault while
                // it is open, and a rebuild would close it. It checks when it closes.
                if (destroyed || editor.popover.is_visible()) return GLib.SOURCE_REMOVE;
                const wanted = (barCfg.items || []).filter((i) => i && i.enabled !== false);
                if (!wanted.length) return GLib.SOURCE_REMOVE;
                if (!slotsEmpty()) {
                    // Healthy: retries are back, for this instance and for the id.
                    healAttempts.delete(key);
                    healGaveUp.delete(key);
                    return GLib.SOURCE_REMOVE;
                }
                // Bounded ACROSS instances, or a fault that survives the rebuild just
                // heals into another empty bar forever. An empty bar is bad; an empty
                // bar rebuilding twice a second is worse, and hides the cause.
                const heals = healAttempts.get(key) || 0;
                if (heals >= MAX_HEALS) {
                    // Giving up on rebuilding is not giving up on WATCHING: the bar can
                    // still recover in place — its missing extension gets installed and
                    // hot-loads — and only a check that is still allowed to arm can
                    // notice that and clear the counter above. That is why the gate at
                    // the top of scheduleEmptyCheck excludes only a DESTROYED instance.
                    // Log once per id so a wedged bar cannot spam every content change.
                    if (!healGaveUp.has(key)) {
                        healGaveUp.add(key);
                        log(
                            `workspace-bar: '${key}' still empty after ${heals} rebuilds; ` +
                                `leaving it alone (check the extension fault ledger)`
                        );
                    }
                    return GLib.SOURCE_REMOVE;
                }
                healAttempts.set(key, heals + 1);
                log(`workspace-bar: '${key}' lost all its items; rebuilding `
                    + `(attempt ${heals + 1}/${MAX_HEALS})`);
                emptyRebuild = GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
                    emptyRebuild = 0;
                    if (destroyed) return GLib.SOURCE_REMOVE;
                    // Only ever replace OURSELVES. Between scheduling and running, a
                    // rebuild may have put a different, healthy instance under this id;
                    // destroying that one is what turned a self-heal into a loop.
                    if (bars.get(key) !== instance) return GLib.SOURCE_REMOVE;
                    instance.destroy();
                    bars.delete(key);
                    syncBars();
                    return GLib.SOURCE_REMOVE;
                });
                return GLib.SOURCE_REMOVE;
            });
        };
        host.onContentChanged = () => {
            inbar.sync();
            scheduleEmptyCheck();
            // A `fit` bar is exactly as wide as its content (user report: "empty
            // space of the size of the app grid button to the right of the app
            // grid"). The shrink itself works because the window is not resizable
            // (see the build above). GTK already queues a resize when a child is
            // added or removed. This explicit one is a cheap backstop.
            bar.queue_resize();
            win.queue_resize();
        };
        inbar.sync(); // a bar that comes while the layout is edited, also an empty one
        scheduleEmptyCheck();

        const instance = {
            /// Apply a fresh resolved config for this same bar id (live, in place).
            reconcile(cfg) {
                rawBarCache = null; // the on-disk raw may have changed
                barCfg = cfg;
                applyBarAlpha(bar, cfg);
                reconcileSurface(cfg);
                editorRefresh(cfg); // an OPEN editor re-baselines to the new reality
            },
            /// Re-derive the bar's alpha after Core1.BlurActive or `shell` changed.
            applyTranslucency() {
                applyBarAlpha(bar, barCfg);
            },
            /// Tear the bar down: the host frees every extension/watcher/timer, then
            /// the window (and its popovers/gestures) goes with the widget tree.
            destroy() {
                // First, so the onContentChanged storm that host.dispose() triggers
                // cannot arm a check that outlives us (see `destroyed` above).
                destroyed = true;
                if (emptyCheck) {
                    GLib.source_remove(emptyCheck);
                    emptyCheck = 0;
                }
                if (emptyRebuild) {
                    GLib.source_remove(emptyRebuild);
                    emptyRebuild = 0;
                }
                // A bar torn down mid-slide or while it waits for the intro (an
                // outputs rebuild, an orphan moving): the tick and the wait must not
                // keep addressing a destroyed window, and the bar drops its
                // `_slidIn` mark so the rebuilt bar still slides in.
                if (_slideWait) {
                    _slideWait();
                    _slideWait = null;
                    _slidIn.delete(key);
                }
                if (_slideTick) {
                    win.remove_tick_callback(_slideTick);
                    _slideTick = 0;
                    _slidIn.delete(key);
                }
                if (fitIdle) GLib.source_remove(fitIdle);
                inbar.destroy();
                host.dispose();
                win.destroy();
            },
            /// Which container this bar was built with (syncBars rebuilds on change).
            fillLayout: isFill,
            outputCfg: barCfg.output || 'primary',
            geometry: () => ({ edge: liveEdge, size: _lastSize || NATURAL_SIZE, margin: liveMargin, reveal: barCfg.reveal, mode: barCfg.mode }),
            /// The screen this instance is on and, for an orphan, the screen it is FOR.
            connector: home.connector,
            orphanOf: home.orphanOf,
            /// Read-only live snapshot for Bar1.Inspect.
            inspect() {
                return {
                    key,
                    id: liveCfg.id,
                    connector: home.connector,
                    orphanOf: home.orphanOf,
                    edge: liveCfg.edge,
                    mode: liveCfg.mode,
                    length: liveCfg.length,
                    reveal: liveCfg.reveal,
                    size: Number.isFinite(liveCfg.size) ? liveCfg.size : 0,
                    margin: liveCfg.margin,
                    visible: win.get_visible(),
                    ...host.inspectState(),
                };
            },
        };
        return instance;
    }

    syncBars();
    _configMonitor = watchConfig(() => syncBars());
    _onTranslucency = () => {
        for (const inst of bars.values()) inst.applyTranslucency();
    };
    // Bars follow the output topology LIVE: setting a new main screen or
    // plugging/unplugging a monitor re-homes them (a mapped layer surface never
    // moves on its own, so rebuild). Debounced — one Apply fires several
    // notifications.
    let outputsRebuild = 0;
    const rebuildForOutputs = (reason) => {
        if (outputsRebuild) return;
        outputsRebuild = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 250, () => {
            outputsRebuild = 0;
            log(`workspace-bar: rebuilding bars (${reason})`);
            // A screen came or went: the Core has every screen zoomed out for the
            // moment, and the bars — the ones that stay and the ones arriving from
            // the screen that is gone — slide in from their edges while it holds,
            // then the zoom back is the reveal. Same slide as login, so it plays
            // again for every bar this rebuild makes (and respects reduced motion).
            // Only for a change to the SET of monitors (Gdk's items-changed): the
            // Core's Outputs1.Changed also fires for a mode, scale or primary edit,
            // which rebuilds the bars but starts no pulse.
            if (reason === 'monitor set changed') _slidIn.clear();
            for (const [id, inst] of [...bars]) {
                try {
                    inst.destroy();
                } catch (e) {
                    logError(e, `workspace-bar: teardown of '${id}' failed (continuing)`);
                }
                bars.delete(id);
            }
            syncBars();
            return GLib.SOURCE_REMOVE;
        });
    };
    Gio.DBus.session.signal_subscribe(
        null, 'org.workspacedesktop.Outputs1', 'Changed', '/org/workspacedesktop/Outputs', null,
        Gio.DBusSignalFlags.NONE, () => rebuildForOutputs('outputs changed'));
    Gdk.Display.get_default()?.get_monitors?.()?.connect(
        'items-changed', () => rebuildForOutputs('monitor set changed'));

    const unexportInspect = exportBarInspector(app, () =>
        buildBarInspection(
            [...bars.values()].map((inst) => inst.inspect()),
            { quarantined: inspectQuarantined(), orphanChoices }
        )
    );
    app.connect('shutdown', () => unexportInspect());

    // Mark started only after a SUCCESSFUL startup: if anything above throws, the
    // next 'activate' must be allowed to retry rather than stay permanently stuck.
    _started = true;
});

// Plain-Box (non-fill) bars: give the center slot the expand role so any slack —
// a free bar with an explicit main-axis size — is absorbed there, its content
// centered within it, and the end slot pushed to the trailing edge. The expand
// axis must follow the bar's orientation, so this re-applies on every re-orient.
function alignBoxSlots(slots, horiz) {
    slots.center.hexpand = horiz;
    slots.center.vexpand = !horiz;
    slots.center.halign = horiz ? Gtk.Align.CENTER : Gtk.Align.FILL;
    slots.center.valign = horiz ? Gtk.Align.FILL : Gtk.Align.CENTER;
}

// Size request for a free bar: width×height (0 = natural on that axis), but the CROSS-axis
// floors to the thickness so empty async-loading slots don't balloon toward GTK's default
// toplevel size (the same floor the edge-anchored path keeps).
function freeSizeRequest(cfg, horiz, thick) {
    let w = cfg.width > 0 ? cfg.width : -1;
    let h = cfg.height > 0 ? cfg.height : -1;
    if (horiz && h < 0) h = thick;
    else if (!horiz && w < 0) w = thick;
    return [w, h];
}

// A subtle resize-handle strip, brighter on hover, plus the looks of the edit mode. Added once (activate runs once per app).
function installHandleCss() {
    const css = new Gtk.CssProvider();
    css.load_from_string(
        // The window is transparent; the surface (CenterBox) paints the classic
        // theme background and owns the corner radius (see applyBarRadius).
        '.workspace-bar-window { background-color: transparent; }' +
            // @workspace_surface_bg is the theme background at the configured
            // transparency (workspace-theme/translucency.js); per-bar overrides add a
            // .bar-alpha-<n> class on top (applyBarAlpha).
            '.bar-surface { background-color: @workspace_surface_bg; }' +
            '.bar-surface-h { padding: 0 8px; }' +
            '.bar-surface-v { padding: 8px 0; }' +
            '.bar-resize-handle { background-color: alpha(@workspace_accent, 0.35); }' +
            '.bar-resize-handle:hover { background-color: alpha(@workspace_accent, 0.7); }' +
            INSERT_CSS + TRAY_CSS +
            // Bars are layer-shell surfaces that NEVER hold keyboard focus, so
            // GTK renders them permanently in :backdrop and dims every label and
            // symbolic icon. A bar is not a background window — keep it at full
            // contrast in backdrop.
            '.bar-surface { color: @theme_fg_color; }' +
            '.bar-surface:backdrop, .bar-surface:backdrop label, .bar-surface:backdrop image, .bar-surface:backdrop button { color: inherit; -gtk-icon-filter: none; opacity: 1; }' +
            // The screencast indicator (the clock's recording dot) is red on any bar.
            '.bar-surface image.screencast-indicator, .bar-surface:backdrop image.screencast-indicator { color: #e01b24; }' +
            // The clock's two-line layout (time over date) fits a 40 px bar.
            '.bar-surface label.clock-stacked-line { font-size: 0.85em; }' +
            // window-title's `display: "app"`: the focused app's name in bold.
            '.bar-surface label.window-title-app { font-weight: 700; }' +
            // Bar chrome discipline: widgets' buttons/dropdowns must sit flat on
            // the surface, never as stock white pill buttons — quiet by default,
            // a soft wash on hover. (Themes restyle via the same classes.)
            // PILL buttons (GNOME-style): every slim bar button is a capsule
            // with real breathing room; dock icon tiles override below with a
            // CONCENTRIC radius (outer dock radius − inset) instead.
            '.bar-surface button { background: transparent; border: none; box-shadow: none; color: inherit; padding: 4px 11px; border-radius: 99px; min-height: 0; }' +
            // App icons are as wide as the bar (see sizeDockButton). These margins
            // keep their highlight off its edges, and square in a dock.
            '.bar-surface-h.bar-dock button.taskbar-item { margin: 5px 2px; }' +
            '.bar-surface-v.bar-dock button.taskbar-item { margin: 2px 5px; }' +
            '.bar-surface-h:not(.bar-dock) button.taskbar-item { margin: 2px 0; }' +
            '.bar-surface-v:not(.bar-dock) button.taskbar-item { margin: 0 2px; }' +
            '.bar-surface button:hover { background: alpha(currentColor, 0.12); }' +
            '.bar-surface button:active, .bar-surface button:checked { background: alpha(currentColor, 0.2); }' +
            '.bar-surface dropdown > button { background: alpha(currentColor, 0.08); }' +
            // A suggested-action button on the bar (the overview button while the
            // overview is open) is filled with the accent. The generic rules above
            // sit above workspace-theme's stock accent rule, so they are restated here.
            '.bar-surface button.suggested-action { background: @workspace_accent; color: @workspace_accent_fg; }' +
            '.bar-surface button.suggested-action:hover { background: mix(@workspace_accent, @workspace_accent_fg, 0.12); }' +
            // Shell popovers (.workspace-menu): a consistent dark look for EVERY
            // menu the shell opens (calendar, tray menus, editor, quick
            // settings) — without this they fall back to the GTK default light
            // theme, which jars on dark bars. User themes override at USER
            // priority as usual.
            // The shadow stays under 0.15 alpha: the compositor blurs behind any
            // part of a shell surface more opaque than that, and a dark halo
            // would get blurred along with the body.
            '.workspace-menu > contents { background: @workspace_panel_bg; color: @workspace_panel_fg; border-radius: 14px; padding: 12px; border: 1px solid rgba(255,255,255,0.09); box-shadow: 0 6px 20px rgba(0,0,0,0.14); }' +
            '.workspace-menu > arrow { background: @workspace_arrow_bg; border-color: rgba(255,255,255,0.09); }' +
            '.workspace-menu label { color: inherit; }' +
            // ListBox rows re-assert the GTK theme's foreground (dark text on
            // our forced-dark popover — the unreadable asthma app-menu
            // sidebar). Rows and lists must inherit the popover's color too.
            '.workspace-menu row, .workspace-menu list { color: inherit; background: transparent; }' +
            '.workspace-menu button { background: transparent; border: none; box-shadow: none; color: inherit; border-radius: 8px; padding: 4px 8px; }' +
            '.workspace-menu button:hover { background: alpha(currentColor, 0.12); }' +
            // The bar editor's Save and its current choice.
            '.workspace-menu button.suggested-action { background: @workspace_accent; color: @workspace_accent_fg; }' +
            '.workspace-menu button.suggested-action:hover { background: mix(@workspace_accent, @workspace_accent_fg, 0.12); }' +
            // Right-click menu rows (menuitem.js): one left edge, roomy targets,
            // the current value dimmed on the right, a quiet section title.
            '.workspace-menu button.menu-item { padding: 6px 12px; min-height: 22px; min-width: 180px; border-radius: 8px; }' +
            '.workspace-menu button.menu-item:disabled { opacity: 0.55; }' +
            '.workspace-menu button.menu-item-destructive { color: #ff7b72; }' +
            '.workspace-menu button.menu-item-destructive:hover { background: alpha(#ff7b72, 0.14); }' +
            '.workspace-menu .menu-item-value { opacity: 0.78; margin-left: 16px; }' +
            '.workspace-menu image.menu-item-value { margin-left: 4px; }' +
            // The on/off state of a menu row: a small switch, drawn only. Its
            // colours follow the menu's text colour, so it reads on dark and
            // light panels alike; on it takes the accent.
            '.workspace-menu switch.menu-switch { color: inherit; min-height: 18px; min-width: 32px; border-radius: 99px; margin-left: 16px; border: none; box-shadow: none; animation: none; background: alpha(currentColor, 0.24); }' +
            '.workspace-menu switch.menu-switch slider { color: inherit; min-width: 14px; min-height: 14px; margin: 2px; border-radius: 99px; border: none; box-shadow: none; background: currentColor; }' +
            '.workspace-menu switch.menu-switch:checked { background: @workspace_accent; }' +
            '.workspace-menu switch.menu-switch:checked slider { background: @workspace_accent_fg; }' +
            // An expanded choice list sits indented under its row.
            '.workspace-menu .menu-choices { margin: 0 0 4px 8px; }' +
            '.workspace-menu button.menu-choice { padding: 4px 12px; }' +
            '.workspace-menu .menu-title { font-weight: 700; font-size: 0.9em; opacity: 0.7; padding: 4px 12px 2px 12px; }' +
            '.workspace-context-menu separator { margin: 4px 8px; min-height: 1px; background: alpha(currentColor, 0.12); }' +
            '.cal-popover separator { margin: 2px 0; min-height: 1px; background: alpha(currentColor, 0.12); }' +
            // A group of menu rows that expands in place (the clock settings):
            // tinted like the quick settings panels, rows inset to its rounding.
            '.workspace-menu .menu-sub { background: alpha(currentColor, 0.06); border-radius: 14px; padding: 4px; margin-top: 2px; }' +
            '.workspace-menu .menu-sub button.menu-item { border-radius: 10px; padding-left: 8px; padding-right: 8px; }' +
            '.workspace-menu.workspace-context-menu > contents { padding: 6px; border-radius: 12px; }' +
            // Calendar popover (the clock): quiet grid, lit today.
            '.cal-header { font-weight: 700; font-size: 1.06em; margin-bottom: 2px; }' +
            '.workspace-menu calendar { background: transparent; color: inherit; border: none; }' +
            '.workspace-menu calendar header { background: transparent; color: inherit; border-color: alpha(currentColor, 0.12); }' +
            '.workspace-menu calendar .day-name { opacity: 0.55; font-size: 0.85em; }' +
            '.workspace-menu calendar .week-number { opacity: 0.45; font-size: 0.8em; font-weight: 700; }' +
            // Quick settings, GNOME-46 language: round icon buttons up top, a
            // grid of capsule toggles (accent-filled while ON), a fat slider.
            '.quick-settings .qs-round { border-radius: 99px; min-width: 26px; min-height: 26px; padding: 5px; background: alpha(currentColor, 0.1); }' +
            // The power submenu, GNOME anatomy: badge + bold title, flat rows.
            '.workspace-menu .qs-power-head { margin: 2px 4px 6px 4px; }' +
            '.workspace-menu .qs-power-badge { background: alpha(currentColor, 0.12); border-radius: 99px; min-width: 34px; min-height: 34px; padding: 9px; }' +
            '.workspace-menu .qs-power-title { font-weight: 700; font-size: 1.1em; }' +
            '.workspace-menu .qs-power-row { background: transparent; border-radius: 8px; padding: 8px 12px; }' +
            '.workspace-menu .qs-power-row:hover { background: alpha(currentColor, 0.08); }' +
            '.quick-settings .qs-round:hover { background: alpha(currentColor, 0.18); }' +
            // Uniform pill height: subtitle pills (Power Mode) must not be taller
            // than plain ones — a fixed content min-height fits the two-line case
            // and single-line pills center within the same capsule.
            '.quick-settings .qs-pill { border-radius: 99px; padding: 6px 14px; min-height: 32px; background: alpha(currentColor, 0.1); }' +
            // Split pills: [toggle | chevron] sharing one capsule silhouette,
            // with an inline detail panel under the row while expanded.
            '.quick-settings .qs-split .qs-split-main { border-radius: 99px 0 0 99px; }' +
            '.quick-settings .qs-chev { border-radius: 0 99px 99px 0; min-width: 18px; min-height: 32px; padding: 6px 9px; background: alpha(currentColor, 0.16); margin-left: 1px; }' +
            '.quick-settings .qs-chev:hover { background: alpha(currentColor, 0.24); }' +
            // Flat chevrons on slider rows: popover-background colored, no capsule.
            '.quick-settings .qs-flat-chev { background: transparent; border: none; box-shadow: none; border-radius: 8px; min-width: 18px; padding: 6px 8px; }' +
            '.quick-settings .qs-flat-chev:hover { background: alpha(currentColor, 0.10); }' +
            '.quick-settings .qs-flat-chev:checked { background: alpha(currentColor, 0.14); }' +
            // The volume and microphone rows have no card. Their drop-down is the
            // tiles' .qs-sub panel.
            '.quick-settings .qs-audio-card { padding: 4px 0; }' +
            // Headings and values in a drop-down line up with the rows' text.
            // A slider in one reaches a little past it, by its own thumb.
            '.quick-settings .qs-sub-head { padding: 6px 10px 2px 10px; font-size: 0.9em; font-weight: 600; }' +
            '.quick-settings .qs-sub-value { font-size: 0.9em; font-weight: 400; opacity: 0.72; font-feature-settings: "tnum"; }' +
            '.quick-settings scale.qs-night-warmth { padding: 8px 10px; margin-bottom: 4px; }' +
            '.quick-settings .qs-night-times { padding: 2px 10px 6px 10px; font-size: 0.9em; }' +
            // The slider rows' arrow: never a filled background, and a thin outline
            // only when it has keyboard focus. Every arrow turns a quarter on the
            // motion curve as its drop-down opens.
            '.quick-settings qschev { background: none; border: none; box-shadow: none; outline: none; color: inherit; border-radius: 8px; min-width: 18px; min-height: 18px; padding: 6px 10px; }' +
            '.quick-settings qschev:focus-visible { outline: 2px solid alpha(currentColor, 0.5); outline-offset: -2px; }' +
            '.quick-settings qschev image, .quick-settings .qs-chev image { -gtk-icon-transform: none; transition-property: -gtk-icon-transform; transition-duration: 160ms; }' +
            '.quick-settings qschev:checked image, .quick-settings .qs-chev:checked image { -gtk-icon-transform: rotate(90deg); }' +
            '.quick-settings qschev:checked:dir(rtl) image, .quick-settings .qs-chev:checked:dir(rtl) image { -gtk-icon-transform: rotate(-90deg); }' +
            // Flyout panel: one quiet card, radius following the pill capsules it
            // hangs under. The rows inside are flat (GNOME's menu rows): only
            // hover and press tint them, and the current one is bold with an
            // accent check. Rows and tabs are `qsrow` / `qstab` nodes, not
            // `button`, so a theme's generic `.workspace-menu button` rule does not
            // turn each row into its own box (see subRow in system-control).
            '.quick-settings .qs-sub { background: alpha(currentColor, 0.05); border-radius: 18px; padding: 6px; margin-top: 8px; }' +
            '.quick-settings qsrow { background: transparent; border: none; box-shadow: none; color: inherit; border-radius: 12px; padding: 7px 10px; min-height: 0; }' +
            '.quick-settings qsrow:hover { background: alpha(currentColor, 0.08); }' +
            '.quick-settings qsrow:active { background: alpha(currentColor, 0.14); }' +
            '.quick-settings qsrow:disabled { opacity: 0.55; }' +
            '.quick-settings qsrow:focus-visible, .quick-settings qstab:focus-visible { outline: 2px solid alpha(currentColor, 0.5); outline-offset: -2px; }' +
            '.quick-settings qsrow .qs-check { color: @workspace_accent; }' +
            '.quick-settings qsrow.qs-current label:not(.qs-sub-value) { font-weight: 600; }' +
            '.quick-settings .qs-sub-sep { margin: 4px 10px; min-height: 1px; background: alpha(currentColor, 0.10); }' +
            '.quick-settings .qs-subtitle { font-size: 0.8em; opacity: 0.82; }' +
            '.quick-settings .qs-sub-dim { opacity: 0.6; padding: 7px 10px; }' +
            // The Outputs | Apps switch in the volume drop-down: one full-width
            // track with the chosen tab raised.
            '.quick-settings .qs-seg { background: alpha(currentColor, 0.07); border-radius: 99px; padding: 3px; margin-bottom: 2px; }' +
            '.quick-settings .qs-seg > qstab { background: transparent; border: none; box-shadow: none; color: inherit; border-radius: 99px; min-height: 26px; padding: 0 16px; opacity: 0.75; }' +
            '.quick-settings .qs-seg > qstab:hover { opacity: 1; }' +
            '.quick-settings .qs-seg > qstab:checked { background: alpha(currentColor, 0.16); opacity: 1; font-weight: 600; }' +
            '.quick-settings .qs-mixer-row { padding: 4px 8px; }' +
            '.quick-settings .qs-mixer-name { font-size: 0.9em; }' +
            '.quick-settings .qs-mixer-title { font-size: 0.8em; opacity: 0.6; }' +
            // The name, the slider and the bar that shows how loud the app is
            // right now start and end at the same place.
            '.quick-settings .qs-mixer-row scale { padding-left: 8px; padding-right: 8px; }' +
            '.quick-settings .qs-mixer-labels { margin: 0 8px; }' +
            '.quick-settings .qs-mixer-level { margin: -6px 8px 3px; color: inherit; }' +
            '.quick-settings .qs-mixer-level trough { min-width: 0; min-height: 4px; border: none; border-radius: 99px; background: alpha(currentColor, 0.12); }' +
            '.quick-settings .qs-mixer-level progress { min-width: 0; min-height: 4px; margin: 0; border: none; border-radius: 99px; background: alpha(currentColor, 0.7); }' +
            '.quick-settings .qs-pill:hover { background: alpha(currentColor, 0.16); }' +
            '.quick-settings .qs-pill:checked { background: @workspace_accent; color: @workspace_accent_fg; }' +
            '.quick-settings .qs-pill:checked:hover { background: mix(@workspace_accent, @workspace_accent_fg, 0.12); }' +
            // A focus ring in the accent would vanish on an accent fill.
            '.quick-settings .qs-pill:checked:focus-visible, .workspace-menu .qs-media-play:focus-visible,' +
                ' .workspace-menu button.suggested-action:focus-visible,' +
                ' .bar-surface button.suggested-action:focus-visible { outline-color: alpha(@workspace_accent_fg, 0.8); }' +
            // The chevron half of an ON split pill: the accent, a step darker.
            '.quick-settings .qs-chev.on { background: shade(@workspace_accent, 0.82); color: @workspace_accent_fg; }' +
            '.quick-settings .qs-chev.on:hover { background: shade(@workspace_accent, 0.72); }' +
            '.quick-settings scale trough { min-height: 14px; border-radius: 99px; background: alpha(currentColor, 0.15); }' +
            '.quick-settings scale highlight { border-radius: 99px; background: @workspace_accent; }' +
            '.quick-settings scale slider { min-width: 18px; min-height: 18px; border-radius: 99px; background: #ffffff; }' +
            // Media cards (shared by Quick Settings and the bar Media popover):
            // artwork and text on top (one flat button that raises the player),
            // a slim seek bar, and the transport row with a round, filled play
            // button. Selectors carry `button` so they outrank `.workspace-menu button:hover`.
            '.workspace-menu .qs-media-card { background: alpha(currentColor, 0.06); border-radius: 18px; padding: 10px 12px 8px 10px; }' +
            '.workspace-menu button.qs-media-head { padding: 0; border-radius: 12px; }' +
            '.workspace-menu button.qs-media-head:hover { background: alpha(currentColor, 0.06); }' +
            '.workspace-menu button.qs-media-pin { min-width: 28px; min-height: 28px; padding: 4px; border-radius: 99px; opacity: 0.55; }' +
            '.workspace-menu button.qs-media-pin:hover { opacity: 0.95; background: alpha(currentColor, 0.1); }' +
            '.workspace-menu button.qs-media-pin.pinned { opacity: 1; color: @workspace_accent; background: alpha(@workspace_accent, 0.14); }' +
            '.workspace-menu .qs-media-art { min-width: 56px; min-height: 56px; border-radius: 10px; }' +
            '.workspace-menu .qs-media-art.fallback { background: alpha(currentColor, 0.1); }' +
            '.workspace-menu .qs-media-title { font-weight: 700; }' +
            '.workspace-menu .qs-media-app { font-size: 0.8em; opacity: 0.6; }' +
            '.workspace-menu .qs-media-time { font-size: 0.8em; opacity: 0.7; font-feature-settings: "tnum"; min-width: 32px; }' +
            '.workspace-menu scale.qs-media-seek trough { min-height: 4px; border-radius: 99px; background: alpha(currentColor, 0.15); }' +
            '.workspace-menu scale.qs-media-seek highlight { border-radius: 99px; background: @workspace_accent; }' +
            '.workspace-menu scale.qs-media-seek slider { min-width: 12px; min-height: 12px; margin: -4px; border-radius: 99px; background: #ffffff; }' +
            '.workspace-menu scale.qs-media-seek.ro slider { min-width: 0; min-height: 0; margin: 0; opacity: 0; }' +
            '.workspace-menu button.qs-media-ctl { min-width: 32px; min-height: 32px; padding: 4px; border-radius: 99px; }' +
            '.workspace-menu button.qs-media-play { min-width: 40px; min-height: 40px; padding: 0; border-radius: 99px; background: @workspace_accent; color: @workspace_accent_fg; }' +
            '.workspace-menu button.qs-media-play:hover { background: mix(@workspace_accent, @workspace_accent_fg, 0.12); }' +
            '.workspace-menu button.qs-media-ctl:disabled, .workspace-menu button.qs-media-play:disabled { opacity: 0.4; }' +
            '.workspace-menu.media-bar-popover .media-bar-popover-stack { min-width: 316px; }' +
            // Bar Media widget: rounded square cover art, two-line track title
            // over artist, and a four-bar accent waveform. Explicit :backdrop
            // selectors keep the secondary line muted and the waveform accented
            // past the bar's backdrop contrast override above.
            '.bar-surface button.media-bar-btn { padding: 2px 10px 2px 4px; border-radius: 12px; }' +
            '.bar-surface button.media-bar-btn.media-bar-compact { padding: 2px 8px 2px 3px; border-radius: 10px; }' +
            '.bar-surface button.media-bar-btn.media-bar-tall { padding: 4px 12px 4px 6px; border-radius: 14px; }' +
            '.bar-surface button.media-bar-btn.media-bar-vertical { min-width: 0; padding: 4px 3px; border-radius: 10px; }' +
            '.bar-surface .media-bar-art { border-radius: 7px; }' +
            '.bar-surface .media-bar-compact .media-bar-art { border-radius: 5px; }' +
            '.bar-surface .media-bar-tall .media-bar-art { border-radius: 9px; }' +
            '.bar-surface .media-bar-art.fallback { background: alpha(currentColor, 0.12); }' +
            '.bar-surface label.media-bar-title { font-weight: 600; font-size: 0.86em; line-height: 1.08; }' +
            '.bar-surface .media-bar-tall label.media-bar-title { font-size: 0.96em; line-height: 1.12; }' +
            '.bar-surface .media-bar-compact label.media-bar-title { font-size: 0.86em; }' +
            '.bar-surface label.media-bar-artist, .bar-surface:backdrop label.media-bar-artist { font-size: 0.74em; line-height: 1.06; opacity: 0.68; }' +
            '.bar-surface .media-bar-tall label.media-bar-artist, .bar-surface:backdrop .media-bar-tall label.media-bar-artist { font-size: 0.82em; line-height: 1.1; opacity: 0.68; }' +
            '.bar-surface .media-bar-wave, .bar-surface:backdrop .media-bar-wave { color: @workspace_accent; }' +
            '.workspace-menu calendar label.day-number { padding: 5px 7px; border-radius: 8px; }' +
            '.workspace-menu calendar label.day-number.other-month { opacity: 0.35; }' +
            '.workspace-menu calendar label.day-number:selected { background: alpha(currentColor, 0.3); }' +
            // Today in the accent, as GNOME marks it; after :selected so a selected
            // today keeps the accent.
            '.workspace-menu calendar label.day-number.today { background: @workspace_accent; color: @workspace_accent_fg; font-weight: 700; }' +
            // Notification bell: the unread count is a small pill centred
            // next to the bell, sized by its own text (min-width keeps one digit
            // round), not by the bar's height. The second selector outranks
            // the :backdrop label rule above, which would set color: inherit.
            '.notif-badge, .bar-surface:backdrop label.notif-badge { background: @workspace_accent; color: @workspace_accent_fg; border-radius: 99px; font-size: 0.86em; font-weight: 700; font-feature-settings: "tnum"; padding: 1px 6px; min-width: 8px; min-height: 0; }' +
            // Notification center: soft cards with the app and time on top,
            // the title, then the body; the dismiss button and Clear all look
            // like buttons, not bare glyphs. The opacity rules name the menu,
            // the row and the element so they outrank the :backdrop label and
            // image rule above, which sets opacity: 1.
            '.notif-center { padding: 4px; }' +
            '.notif-row { background: alpha(currentColor, 0.07); border-radius: 14px; padding: 12px 10px 12px 12px; }' +
            '.workspace-menu .notif-row label.notif-app { font-size: 0.9em; font-weight: 600; opacity: 0.7; }' +
            '.workspace-menu .notif-row label.notif-when { font-size: 0.9em; opacity: 0.6; font-feature-settings: "tnum"; }' +
            '.bar-surface button.agent-run { min-width: 0; min-height: 0; padding: 2px; margin: 0; border: 0; border-radius: 6px; }' +
            '.agent-picture { background-color: #15181f; border-radius: 4px; }' +
            '.workspace-menu .agent-picture { border-radius: 9px; }' +
            '.agent-run-dot { min-width: 6px; min-height: 6px; border-radius: 50%; border: 1px solid #22262c; }' +
            '.agent-run-dot.starting { background: #ffbe6f; } .agent-run-dot.working { background: #56e69b; }' +
            '.agent-run-dot.idle { background: #97abbd; } .agent-run-dot.finished { background: #76b8ff; }' +
            '.agent-run-dot.failed { background: #ff6868; }' +
            '.dock-indicator { color: @workspace_accent; }' +
            '.notif-dot { background: @workspace_accent; border-radius: 99px; min-width: 8px; min-height: 8px; }' +
            '.notif-title { font-weight: 700; }' +
            '.workspace-menu .notif-row label.notif-body { opacity: 0.86; }' +
            '.workspace-menu .notif-row button.notif-dismiss { border-radius: 99px; padding: 2px; min-width: 26px; min-height: 26px; opacity: 0.6; }' +
            '.workspace-menu .notif-row button.notif-dismiss:hover { opacity: 1; background: alpha(currentColor, 0.15); }' +
            '.workspace-menu .notif-row image.notif-icon-generic { opacity: 0.6; }' +
            '.notif-empty { opacity: 0.55; }' +
            '.notif-foot { margin-top: 2px; }' +
            '.workspace-menu button.notif-clear { background: alpha(currentColor, 0.1); border-radius: 10px; padding: 6px 14px; font-weight: 600; }' +
            '.workspace-menu button.notif-clear:hover { background: alpha(currentColor, 0.18); }' +
            // Workspace pill (GNOME 45+ style): normally just the dots — the
            // capsule background fades in on hover only; the active dot is
            // elongated and lit. The pill doubles as the overview button.
            // min-width keeps the pill a comfortable click target even with a
            // SINGLE workspace (one 7px dot would otherwise leave a ~20px sliver
            // for what doubles as the Overview button).
            '.ws-pill { background: transparent; border: none; border-radius: 99px; padding: 5px 12px; min-width: 44px; min-height: 20px; transition: background 150ms ease; }' +
            '.ws-pill:hover { background: alpha(currentColor, 0.14); }' +
            // Lit while the overview/app-grid is OPEN (mode indicator, GNOME-style).
            '.ws-pill.overview-on { background: alpha(currentColor, 0.22); }' +
            '.ws-pill.overview-on:hover { background: alpha(currentColor, 0.28); }' +
            '.ws-pill .ws-dot { min-width: 8px; min-height: 8px; padding: 0; margin: 0 2px; border-radius: 99px; background: alpha(currentColor, 0.45); transition: min-width 150ms ease, background 150ms ease; }' +
            '.ws-pill .ws-dot.active { min-width: 22px; background: @workspace_accent; }' +
            '.ws-pill.vertical .ws-dot { margin: 2px 0; transition: min-height 150ms ease, background 150ms ease; }' +
            '.ws-pill.vertical .ws-dot.active { min-width: 8px; min-height: 22px; }' +
            '.ws-pill.vertical { padding: 12px 5px; min-width: 20px; min-height: 44px; }' +
            // Workspace pager (Plasma style): miniature screens, active lit.
            '.ws-pager-cell { background: alpha(currentColor, 0.10); border: 1px solid alpha(currentColor, 0.25); border-radius: 3px; }' +
            '.ws-pager-cell.active { background: alpha(currentColor, 0.28); border-color: alpha(currentColor, 0.6); }'
    );
    const display = Gdk.Display.get_default();
    if (display) {
        // Our own mark for the menu buttons. Icon themes draw "start-here" as
        // another desktop's logo.
        Gtk.IconTheme.get_for_display(display).add_search_path(
            GLib.build_filenamev([SELF_DIR, '..', 'workspace-theme', 'icons']));
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        // User theme (USER priority beats the built-ins above) — hot-reloaded.
        _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib }, {
            translucent: true,
            onTranslucency: () => _onTranslucency?.(),
        });
    }
}

let _configMonitor = null; // keeps the config watcher alive across GC

app.run([system.programInvocationName, ...system.programArgs]);
