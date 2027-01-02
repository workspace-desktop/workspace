// Workspace switcher — two faithful styles, chosen per placement via the
// item's `settings.style`:
//
//   "dots"  (default) — the GNOME workspace pill, 45+ behavior: normally just
//           the dots (active one elongated and lit); the capsule background
//           appears on HOVER only. The pill is ONE button and doubles as the
//           Activities/overview toggle — clicking it opens the overview,
//           scrolling anywhere on it walks workspaces.
//   "pager" — the Plasma pager: one miniature screen per workspace with the
//           windows drawn as tiny rectangles (live from Windows1), the active
//           desktop highlighted; click to switch, scroll to walk.
//
// Styling lives in the bar's stylesheet / user theme via .ws-pill, .ws-dot,
// .ws-pager-cell (+ .active) so themes can restyle both looks.

import { makeRefresher } from '../../winlist.js';

const WS_FALLBACK = 1; // used until Workspaces1 answers (and without a Core)

const WINDOWS_IFACE = `
<node>
  <interface name="org.workspacedesktop.Windows1">
    <property name="Windows" type="aa{sv}" access="read"/>
    <signal name="Changed"/>
  </interface>
</node>`;

const OVERVIEW_IFACE = `
<node><interface name="org.workspacedesktop.Overview1">
  <method name="Toggle"/>
  <property name="State" type="u" access="read"/>
  <signal name="StateChanged"><arg type="u"/><arg type="d"/></signal>
</interface></node>`;

const WORKSPACES_IFACE = `
<node><interface name="org.workspacedesktop.Workspaces1">
  <property name="ActiveWorkspace" type="u" access="read"/>
  <property name="WorkspaceCount" type="u" access="read"/>
  <signal name="ActiveChanged"><arg type="u"/></signal>
  <signal name="WorkspacesChanged"><arg type="u"/></signal>
</interface></node>`;

export function enable(ctx) {
    const { Gtk, Gdk, GLib, Gio } = ctx;
    const style = ctx.settings?.style === 'pager' ? 'pager' : 'dots';

    // The switcher follows its bar: a row on a top/bottom bar, a column on a
    // side bar, the way the overview's workspace strip does.
    const orientationFor = (edge) => (edge === 'left' || edge === 'right')
        ? Gtk.Orientation.VERTICAL
        : Gtk.Orientation.HORIZONTAL;
    const container = new Gtk.Box({
        spacing: 3,
        valign: Gtk.Align.CENTER,
        halign: Gtk.Align.CENTER,
        orientation: orientationFor(ctx.barEdge),
    });
    if (style === 'pager') container.add_css_class('ws-pager');
    // The dots live in their own box inside the pill; it follows the same rule,
    // and the pill's `vertical` class turns the active dot's stretch upright.
    const reorient = [];
    const applyEdge = (edge) => {
        const o = orientationFor(edge);
        container.set_orientation(o);
        for (const fn of reorient) fn(o);
    };
    if (typeof ctx.onBarChanged === 'function') {
        ctx.onBarChanged(({ edge }) => applyEdge(edge));
    }

    // As the Core last said, which may be past `count` until that is known.
    let current = ctx.currentWorkspace() || 0;
    let count = WS_FALLBACK; // live-updated from Workspaces1 (dynamic policy)

    const clamp = (ws) => Math.max(0, Math.min(count - 1, ws));
    let active = clamp(current);
    const switchTo = (ws) => ctx.activateWorkspace(clamp(ws));

    // Scroll anywhere on the widget walks workspaces (GNOME pill behavior).
    const scroll = new Gtk.EventControllerScroll({
        flags: Gtk.EventControllerScrollFlags.BOTH_AXES | Gtk.EventControllerScrollFlags.DISCRETE,
    });
    scroll.connect('scroll', (_c, dx, dy) => {
        const step = (dy || dx) > 0 ? 1 : -1;
        switchTo(active + step);
        return true;
    });
    container.add_controller(scroll);

    // Rebuild hooks (dynamic workspaces change the COUNT live).
    let rebuildDots = null;
    let rebuildCells = null;

    // --- dots style -----------------------------------------------------------
    const dots = [];
    const syncDots = () => {
        dots.forEach((d, i) => {
            if (i === active) d.add_css_class('active');
            else d.remove_css_class('active');
        });
    };
    if (style === 'dots') {
        // GNOME 45+: the pill is ONE button — the Activities/overview toggle.
        // Dots are passive indicators (workspace switching is scroll or the
        // overview itself), and the capsule background only shows on hover.
        const pill = new Gtk.Button({ halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER });
        pill.add_css_class('flat');
        pill.add_css_class('ws-pill');
        pill.set_tooltip_text('Overview');
        pill.update_property([Gtk.AccessibleProperty.LABEL], ['Overview']);
        const row = () => new Gtk.Box({
            spacing: 3,
            valign: Gtk.Align.CENTER,
            halign: Gtk.Align.CENTER,
            orientation: orientationFor(ctx.barEdge),
        });
        // The moving dots do not add up to one length: a switch can come before
        // the last one has ended, and GTK rounds each dot to whole pixels. So a
        // second row that never moves gives the pill its size, and the dots the
        // user sees lie over it. Both take their sizes from the same CSS.
        const wrap = row();
        const still = row();
        still.set_opacity(0);
        const both = new Gtk.Overlay({ halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER });
        both.set_child(still);
        both.add_overlay(wrap);
        if (orientationFor(ctx.barEdge) === Gtk.Orientation.VERTICAL) pill.add_css_class('vertical');
        reorient.push((o) => {
            wrap.set_orientation(o);
            still.set_orientation(o);
            if (o === Gtk.Orientation.VERTICAL) pill.add_css_class('vertical');
            else pill.remove_css_class('vertical');
        });
        const fill = (box) => {
            for (let c = box.get_first_child(); c; c = box.get_first_child()) box.remove(c);
            return Array.from({ length: count }, () => {
                const dot = new Gtk.Box();
                dot.add_css_class('ws-dot');
                box.append(dot);
                return dot;
            });
        };
        rebuildDots = () => {
            // One active dot, whichever it is: the size is the same.
            fill(still)[0].add_css_class('active');
            dots.splice(0, dots.length, ...fill(wrap));
            syncDots();
        };
        rebuildDots();
        pill.set_child(both);
        try {
            const OverviewProxy = Gio.DBusProxy.makeProxyWrapper(OVERVIEW_IFACE);
            const overview = OverviewProxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Overview');
            ctx.connect(pill, 'clicked', () =>
                overview.ToggleRemote((_r, err) => {
                    if (err) ctx.logError(err, 'workspace-switcher: Overview1.Toggle failed');
                }));
            // GNOME's Activities pill stays LIT while the overview/app-grid is
            // open — the capsule is a mode indicator, not only a hover affordance.
            const syncLit = (stage) => {
                if (stage > 0) pill.add_css_class('overview-on');
                else pill.remove_css_class('overview-on');
            };
            // ctx.subscribeSignal so the handler is disconnected on teardown —
            // a raw connectSignal leaked a handler firing on the destroyed pill
            // per hot reload (bot review + resilience S5). Subscribe BEFORE the
            // initial read so a throwing State getter can't skip it.
            ctx.subscribeSignal(overview, 'StateChanged', (_p, _s, [stage]) => syncLit(stage));
            try { syncLit(overview.State ?? 0); } catch (e) { syncLit(0); }
        } catch (e) {
            ctx.logError(e, 'workspace-switcher: no Overview1 (nested without Core?)');
        }
        container.append(pill);
        syncDots();
    }

    // --- pager style ----------------------------------------------------------
    // Miniature screens; window rects from Windows1 (best-effort — an absent
    // Core just leaves the cells empty, which still reads as a pager).
    const cells = [];
    let windows = []; // [{workspace, geometry:[x,y,w,h]}]
    let proxy = null;
    const CELL_W = 34;
    const CELL_H = 22;
    // The desk the mini-rects scale against: the bar's OWN monitor geometry,
    // INCLUDING its global origin — Windows1 geometry is in global Space
    // coordinates, so a secondary monitor's windows must be translated by the
    // monitor's position before scaling. Falls back to FHD-at-origin until
    // the widget is realized.
    const deskSize = () => {
        try {
            const surface = container.get_root()?.get_surface?.();
            const display = container.get_display();
            const monitor = surface ? display?.get_monitor_at_surface?.(surface) : null;
            const geo = monitor?.get_geometry?.();
            if (geo?.width > 0) return { x: geo.x, y: geo.y, w: geo.width, h: geo.height };
        } catch (e) { /* not realized yet */ }
        return { x: 0, y: 0, w: 1920, h: 1080 };
    };
    const syncPager = () => {
        cells.forEach((cell, i) => {
            if (i === active) cell.add_css_class('active');
            else cell.remove_css_class('active');
            cell.queue_draw();
        });
    };
    if (style === 'pager') {
        rebuildCells = () => {
        for (const c of cells) container.remove(c);
        cells.length = 0;
        for (let i = 0; i < count; i++) {
            const area = new Gtk.DrawingArea({ content_width: CELL_W, content_height: CELL_H });
            area.add_css_class('ws-pager-cell');
            area.set_tooltip_text(`Workspace ${i + 1}`);
            area.set_draw_func((_a, cr, w, h) => {
                // Tiny window outlines, scaled against the bar's own output.
                const desk = deskSize();
                cr.setSourceRGBA(1, 1, 1, i === active ? 0.9 : 0.45);
                for (const win of windows) {
                    if (win.workspace !== i) continue;
                    const [gx, gy, ww, wh] = win.geometry;
                    // Global → this-output-local; skip windows living on other outputs.
                    const x = gx - desk.x;
                    const y = gy - desk.y;
                    const cx = x + ww / 2, cy = y + wh / 2;
                    if (cx < 0 || cy < 0 || cx > desk.w || cy > desk.h) continue;
                    const sx = (x / desk.w) * w, sy = (y / desk.h) * h;
                    const sw = Math.max(2, (ww / desk.w) * w), sh = Math.max(2, (wh / desk.h) * h);
                    cr.rectangle(
                        Math.min(w - 2, Math.max(0, sx)),
                        Math.min(h - 2, Math.max(0, sy)),
                        Math.min(w, sw), Math.min(h, sh));
                    cr.stroke();
                }
            });
            const click = new Gtk.GestureClick();
            click.connect('released', () => switchTo(i));
            area.add_controller(click);
            cells.push(area);
            container.append(area);
        }
        syncPager();
        };
        rebuildCells();
        // One read per main-loop turn however many Changed arrive, and a redraw
        // only when a window outline moved: a title change redraws nothing.
        let shown = '';
        let disposed = false;
        const refresher = makeRefresher({
            schedule: (run) => ctx.timeoutAdd(0, () => {
                run();
                return GLib.SOURCE_REMOVE;
            }),
            fetch: (done) => {
                if (!proxy || disposed) {
                    done();
                    return;
                }
                proxy.call('org.freedesktop.DBus.Properties.Get',
                    new GLib.Variant('(ss)', ['org.workspacedesktop.Windows1', 'Windows']),
                    Gio.DBusCallFlags.NONE, -1, null, (p, res) => {
                        try {
                            if (disposed) return;
                            const [v] = p.call_finish(res).deep_unpack();
                            const next = v.deep_unpack().map((w) => ({
                                workspace: w.workspace?.deep_unpack?.() ?? 0,
                                geometry: (w.geometry?.deep_unpack?.() || [0, 0, 0, 0]).map(Number),
                            }));
                            const sig = JSON.stringify(next);
                            if (sig === shown) return;
                            shown = sig;
                            windows = next;
                            syncPager();
                        } catch (e) {
                            /* Core absent: empty cells */
                        } finally {
                            done();
                        }
                    });
            },
        });
        const refreshWindows = () => refresher.request();
        ctx.onCleanup(() => {
            disposed = true;
            refresher.dispose();
        });
        try {
            const WindowsProxy = Gio.DBusProxy.makeProxyWrapper(WINDOWS_IFACE);
            WindowsProxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Windows',
                (p, error) => {
                    if (disposed || error) return;
                    proxy = p;
                    ctx.subscribeSignal(proxy, 'Changed', refreshWindows);
                    refreshWindows();
                });
        } catch (e) { /* pager stays empty */ }
        syncPager();
    }

    ctx.onActiveChanged((id) => {
        current = id;
        active = clamp(id);
        if (style === 'dots') syncDots();
        else syncPager();
    });

    // Live workspace COUNT (dynamic policy grows/collapses): initial property
    // read + WorkspacesChanged subscription, rebuilding the row on change.
    {
        let disposedWs = false;
        ctx.onCleanup(() => { disposedWs = true; });
        const applyCount = (n) => {
            if (!Number.isInteger(n) || n < 1 || n > 64 || n === count) return;
            count = n;
            active = clamp(current);
            if (rebuildDots) rebuildDots();
            if (rebuildCells) rebuildCells();
        };
        try {
            const WsProxy = Gio.DBusProxy.makeProxyWrapper(WORKSPACES_IFACE);
            WsProxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces',
                (p, error) => {
                    if (disposedWs || error) return;
                    ctx.subscribeSignal(p, 'WorkspacesChanged', (_p, _s, [n]) => applyCount(Number(n)));
                    try {
                        applyCount(Number(p.WorkspaceCount));
                    } catch (e) { /* property cache not primed: signal will sync */ }
                });
        } catch (e) { /* nested without a Core: fallback count */ }
    }

    return container;
}

export function disable() {}
