// Window Title — the focused window's icon + title (org.theshell.Windows1),
// the load-bearing widget of the Unity/macOS panel layout. Shows the shell
// name when nothing is focused. Click toggles the overview (the closest
// analogue of clicking Unity's app-name area). auto-mount: false — placed by
// presets or the bar editor, not on every bar.
//
// Per-placement settings (items[].settings):
//   { "display": "app",   // default "title"; "app" shows the focused app's name
//                         // in bold and no icon
//     "menu": true }      // default false; a click opens the focused app's menu
//                         // (New Window, Minimize, Maximize, Full Screen, Close
//                         // Window, Quit) instead of the overview

const WINDOWS_IFACE = `
<node>
  <interface name="org.theshell.Windows1">
    <property name="Windows" type="aa{sv}" access="read"/>
    <property name="Focused" type="u" access="read"/>
    <method name="Close"><arg type="u" direction="in"/></method>
    <method name="SetState">
      <arg type="u" direction="in"/><arg type="s" direction="in"/><arg type="b" direction="in"/>
    </method>
    <signal name="Changed"/>
    <signal name="FocusChanged"><arg type="u" name="id"/></signal>
  </interface>
</node>`;

import { appInfoMonitor, desktopAppInfo } from '../../appinfo.js';
import { makeRefresher } from '../../winlist.js';

const MAX_CHARS = 60;

export function enable(ctx) {
    const { Gtk, Gio, GLib } = ctx;

    const appMode = ctx.settings?.display === 'app';
    const withMenu = ctx.settings?.menu === true;

    const box = new Gtk.Box({ spacing: 8 });
    const icon = new Gtk.Image({ pixel_size: 16 });
    const label = new Gtk.Label({ label: 'Workspace', single_line_mode: true });
    if (appMode) label.add_css_class('window-title-app');
    label.set_ellipsize?.(3 /* Pango.EllipsizeMode.END */);
    label.set_max_width_chars(MAX_CHARS);
    box.append(icon);
    box.append(label);

    const button = new Gtk.Button({ child: box });
    button.add_css_class('flat');

    let proxy = null;
    // The focused window and every window, as last read: the app menu acts on them.
    let focusedWin = null; // { id, appId, states }
    let allWins = []; // [{ id, appId }]
    // What the widget shows now, so an update that changes nothing visible (another
    // window's title, any window's geometry) touches no widget.
    let shownText = null;
    let shownApp = null;
    const show = (text, appId) => {
        if (text !== shownText) {
            shownText = text;
            label.set_label(text);
        }
        if (appId === shownApp) return;
        shownApp = appId;
        // Best-effort icon from the app id (matches the taskbar's approach).
        const gicon = appId && !appMode ? desktopAppInfo(appId)?.get_icon?.() : null;
        if (gicon) {
            icon.set_from_gicon(gicon);
            icon.set_visible(true);
        } else {
            icon.set_visible(false);
        }
    };
    // The window the open menu acts on. The menu's own popup takes keyboard
    // focus, so while it is open the compositor reports no focused window; that
    // is not a change. The menu closes when ANOTHER window gains focus or its
    // window goes away, so its entries never act on a window the bar no longer
    // names. Declared before anything can call showIdle(): a proxy that fails to
    // build calls it synchronously during enable().
    let menu = null;
    let menuFor = 0;
    // True from a FocusChanged to another window until a property read SHOWS that
    // window focused: focusedWin is stale meanwhile, so the menu does not open.
    // A sync from the cache (the app-info timer) or an older reply cannot clear it,
    // because neither shows the id the signal named.
    let focusStale = false;
    let signaledFocus = null; // the id the last FocusChanged named, null before any
    const settleFocus = (focused) => {
        if (focusStale && focused === signaledFocus) focusStale = false;
    };
    const menuOpen = () => !!menu?.get_visible();
    const targetAlive = () => allWins.some((w) => w.id === menuFor);
    const closeStaleMenu = (focusedId) => {
        if (!menuOpen()) return;
        if ((focusedId && focusedId !== menuFor) || !targetAlive()) menu.popdown();
    };
    const showIdle = (focused = 0) => {
        focusedWin = null;
        settleFocus(focused);
        closeStaleMenu(0);
        show('Workspace', '');
    };
    const appName = (appId) => (appId && desktopAppInfo(appId)?.get_display_name?.()) || appId;
    const sync = () => {
        if (!proxy) return;
        try {
            const focusedVar = proxy.get_cached_property('Focused');
            const winsVar = proxy.get_cached_property('Windows');
            const focused = focusedVar ? focusedVar.deep_unpack() : 0;
            const wins = winsVar ? winsVar.deep_unpack() : [];
            const str = (v) => (typeof v?.deep_unpack?.() === 'string' ? v.deep_unpack() : '');
            allWins = wins.map((w) => ({ id: w.id?.deep_unpack?.(), appId: str(w.app_id) }))
                .filter((w) => Number.isInteger(w.id));
            // Focus went to the open menu's popup: keep the label and the target.
            if (!focused && winsVar && menuOpen() && targetAlive()) return;
            if (!focused || !winsVar) { showIdle(focused); return; }
            const win = wins.find((w) => w.id?.deep_unpack?.() === focused);
            if (!win) { showIdle(focused); return; }
            const title = str(win.title);
            const appId = str(win.app_id);
            const states = win.states?.deep_unpack?.();
            focusedWin = { id: focused, appId, states: Array.isArray(states) ? states : [] };
            settleFocus(focused);
            closeStaleMenu(focused);
            const text = appMode ? appName(appId) || title : title || appId;
            show(text || 'Workspace', appId);
        } catch (e) {
            showIdle();
        }
    };

    // Proxy construction is async: if the extension is torn down (hot-reload,
    // removal) before it lands, the callback must not register timers/signals
    // into a disposed context.
    let disposed = false;
    // Both signals land on one property read per main-loop turn (a focus change
    // sends FocusChanged and Changed together), and never two reads at once.
    const refresher = makeRefresher({
        schedule: (run) => ctx.timeoutAdd(0, () => {
            run();
            return GLib.SOURCE_REMOVE;
        }),
        fetch: (done) => refreshProps(done),
    });
    ctx.onCleanup(() => {
        disposed = true;
        refresher.dispose();
    });
    try {
        const WindowsProxy = Gio.DBusProxy.makeProxyWrapper(WINDOWS_IFACE);
        WindowsProxy(
            Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Windows',
            (p, error) => {
                if (disposed) return;
                if (error) { showIdle(); return; }
                proxy = p;
                // Properties are EmitsChangedSignal=false, so the proxy's cache never
                // updates on its own: each signal re-reads them. Changed covers a
                // title change without a focus change, which a 3 s poll used to.
                // The signal carries the new focus id. Act on it at once: the
                // property read that follows is async, and a click on an open menu
                // in between must not act on the window that just lost focus.
                ctx.subscribeSignal(proxy, 'FocusChanged', (_p, _s, args) => {
                    const id = Array.isArray(args) ? args[0] : 0;
                    if (Number.isInteger(id)) signaledFocus = id;
                    if (Number.isInteger(id) && id !== 0 && id !== focusedWin?.id) focusStale = true;
                    if (Number.isInteger(id) && id !== 0 && id !== menuFor) {
                        menuFor = 0; // the open menu's entries now act on nothing
                        closeStaleMenu(id);
                    }
                    refresher.request();
                });
                ctx.subscribeSignal(proxy, 'Changed', () => refresher.request());
                // A Core that restarts with no windows sends neither signal: the
                // owner change is the cue to drop a title that is gone.
                ctx.connect(proxy, 'notify::g-name-owner', () => {
                    // A restarted Core starts its focus story anew.
                    focusStale = false;
                    signaledFocus = null;
                    refresher.request();
                });
                refresher.request();
            });
    } catch (e) {
        ctx.logError(e, 'window-title: Windows1 unavailable');
        showIdle();
    }

    // The host caches properties at proxy init; force-refresh via Properties.Get
    // (dotted name → the GIO proxy routes it to the Properties interface).
    function refreshProps(done) {
        if (!proxy || disposed) {
            done();
            return;
        }
        proxy.call(
            'org.freedesktop.DBus.Properties.GetAll',
            new GLib.Variant('(s)', ['org.theshell.Windows1']),
            Gio.DBusCallFlags.NONE, -1, null,
            (p, res) => {
                try {
                    if (disposed) return;
                    const [props] = p.call_finish(res).deep_unpack();
                    for (const [k, v] of Object.entries(props)) {
                        proxy.set_cached_property(k, v);
                    }
                    sync();
                } catch (e) {
                    // Core absent: GDBusProxy drops its cached properties when the
                    // owner vanishes, so this falls back to the idle label.
                    if (!disposed) sync();
                } finally {
                    done();
                }
            });
    }

    // An app installed, removed or edited: the shown icon may be out of date.
    const apps = appInfoMonitor();
    if (apps) {
        let pending = 0;
        ctx.connect(apps, 'changed', () => {
            if (pending) return;
            pending = ctx.timeoutAdd(250, () => {
                pending = 0;
                shownApp = null; // reload the icon on the next sync
                sync();
                return GLib.SOURCE_REMOVE;
            });
        });
    }

    const toggleOverview = () => {
        try {
            Gio.DBus.session.call(
                'org.theshell.Core', '/org/theshell/Overview', 'org.theshell.Overview1',
                'Toggle', null, null, Gio.DBusCallFlags.NONE, -1, null, null);
        } catch (e) { /* no overview: harmless */ }
    };

    // --- the focused app's menu (menu: true) ---------------------------------------
    // Built at each open from the last window list, so it never offers an action
    // for a window that has gone. Every action is a Windows1 call the Core
    // authorizes for the bar; a failure is logged and nothing else happens.
    const winCall = (method, args, what) => {
        if (!proxy) return;
        proxy.call(method, args, Gio.DBusCallFlags.NONE, -1, null, (p, res) => {
            try { p.call_finish(res); } catch (e) { ctx.logError(e, `window-title: ${what} failed`); }
        });
    };
    const setState = (id, state, value) =>
        winCall('SetState', new GLib.Variant('(usb)', [id, state, value]), `SetState ${state}`);
    const closeWin = (id) => winCall('Close', new GLib.Variant('(u)', [id]), 'Close');

    const menuEntries = (w) => {
        const name = appName(w.appId) || 'app';
        // The app's windows when the action runs: one may open or close while the
        // menu is open. With no app id only the target is known.
        const siblingsNow = () => (w.appId ? allWins.filter((x) => x.appId === w.appId) : [{ id: w.id }]);
        const siblings = siblingsNow();
        const maximized = w.states.includes('maximized');
        const fullscreen = w.states.includes('fullscreen');
        const info = w.appId ? desktopAppInfo(w.appId) : null;
        const out = [];
        if (info) {
            out.push(['New window', () => {
                try { ctx.launchApp(info); } catch (e) { ctx.logError(e, 'window-title: New Window failed'); }
            }]);
            out.push(null);
        }
        out.push(['Minimize', () => setState(w.id, 'minimized', true)]);
        out.push([`Hide ${name}`, () => { for (const x of siblingsNow()) setState(x.id, 'minimized', true); }]);
        out.push([maximized ? 'Restore size' : 'Maximize', () => setState(w.id, 'maximized', !maximized)]);
        out.push([fullscreen ? 'Leave full screen' : 'Full screen', () => setState(w.id, 'fullscreen', !fullscreen)]);
        out.push(null);
        out.push(['Close window', () => closeWin(w.id)]);
        out.push([siblings.length > 1 ? `Quit all ${siblings.length} ${name} windows` : `Quit ${name}`,
            () => { for (const x of siblingsNow()) closeWin(x.id); }]);
        return out;
    };
    const openMenu = () => {
        // A second click closes an open menu, whatever has focus now.
        if (menu?.get_visible()) { menu.popdown(); return; }
        // Focus moved and the window list has not caught up: wait for it rather
        // than build a menu for the window that just lost focus.
        if (focusStale) return;
        if (!focusedWin) { toggleOverview(); return; }
        if (!menu) {
            menu = new Gtk.Popover({ has_arrow: false });
            menu.add_css_class('theshell-menu');
            menu.add_css_class('window-title-menu');
            menu.set_parent(button);
        }
        // Open away from the bar's edge, as the other bar menus do.
        const away = { top: Gtk.PositionType.BOTTOM, bottom: Gtk.PositionType.TOP,
            left: Gtk.PositionType.RIGHT, right: Gtk.PositionType.LEFT };
        menu.set_position(away[ctx.barEdge] ?? Gtk.PositionType.BOTTOM);
        menuFor = focusedWin.id;
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        for (const entry of menuEntries(focusedWin)) {
            if (!entry) {
                v.append(new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL }));
                continue;
            }
            const [text, act] = entry;
            // App names come from .desktop files: a long one is cut in the middle
            // so the menu stays a sensible width.
            const l = new Gtk.Label({ label: text, xalign: 0, max_width_chars: 36 });
            l.set_ellipsize(2 /* Pango MIDDLE */);
            const b = new Gtk.Button({ child: l });
            b.add_css_class('flat');
            b.connect('clicked', () => {
                menu.popdown();
                // Focus can move between the last sync and this click: act only
                // if the target still exists and no other window took focus.
                if (targetAlive() && (!focusedWin || focusedWin.id === menuFor)) act();
            });
            v.append(b);
        }
        menu.set_child(v);
        menu.popup();
    };
    ctx.onCleanup(() => {
        if (!menu) return;
        menu.popdown();
        menu.unparent();
        menu = null;
    });

    ctx.connect(button, 'clicked', () => (withMenu ? openMenu() : toggleOverview()));

    return {
        widget: button,
        contextMenu: () => (withMenu ? [{ label: 'Open overview', activate: toggleOverview }] : []),
    };
}

export function disable() {}
