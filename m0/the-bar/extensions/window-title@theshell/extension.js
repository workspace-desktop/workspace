// Window Title — the focused window's icon + title (org.theshell.Windows1),
// the load-bearing widget of the Unity/macOS panel layout. Shows the shell
// name when nothing is focused. Click toggles the overview (the closest
// analogue of clicking Unity's app-name area). auto-mount: false — placed by
// presets or the bar editor, not on every bar.

const WINDOWS_IFACE = `
<node>
  <interface name="org.theshell.Windows1">
    <property name="Windows" type="aa{sv}" access="read"/>
    <property name="Focused" type="u" access="read"/>
    <signal name="Changed"/>
    <signal name="FocusChanged"><arg type="u" name="id"/></signal>
  </interface>
</node>`;

import { appInfoMonitor, desktopAppInfo } from '../../appinfo.js';
import { makeRefresher } from '../../winlist.js';

const MAX_CHARS = 60;

export function enable(ctx) {
    const { Gtk, Gio, GLib } = ctx;

    const box = new Gtk.Box({ spacing: 8 });
    const icon = new Gtk.Image({ pixel_size: 16 });
    const label = new Gtk.Label({ label: 'Workspace', single_line_mode: true });
    label.set_ellipsize?.(3 /* Pango.EllipsizeMode.END */);
    label.set_max_width_chars(MAX_CHARS);
    box.append(icon);
    box.append(label);

    const button = new Gtk.Button({ child: box });
    button.add_css_class('flat');

    let proxy = null;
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
        const gicon = appId ? desktopAppInfo(appId)?.get_icon?.() : null;
        if (gicon) {
            icon.set_from_gicon(gicon);
            icon.set_visible(true);
        } else {
            icon.set_visible(false);
        }
    };
    const showIdle = () => show('Workspace', '');
    const sync = () => {
        if (!proxy) return;
        try {
            const focusedVar = proxy.get_cached_property('Focused');
            const winsVar = proxy.get_cached_property('Windows');
            const focused = focusedVar ? focusedVar.deep_unpack() : 0;
            if (!focused || !winsVar) { showIdle(); return; }
            const wins = winsVar.deep_unpack();
            const win = wins.find((w) => w.id?.deep_unpack?.() === focused);
            if (!win) { showIdle(); return; }
            const title = win.title?.deep_unpack?.() || '';
            const appId = win.app_id?.deep_unpack?.() || '';
            show(title || appId || 'Workspace', appId);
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
                ctx.subscribeSignal(proxy, 'FocusChanged', () => refresher.request());
                ctx.subscribeSignal(proxy, 'Changed', () => refresher.request());
                // A Core that restarts with no windows sends neither signal: the
                // owner change is the cue to drop a title that is gone.
                ctx.connect(proxy, 'notify::g-name-owner', () => refresher.request());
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

    ctx.connect(button, 'clicked', () => {
        try {
            Gio.DBus.session.call(
                'org.theshell.Core', '/org/theshell/Overview', 'org.theshell.Overview1',
                'Toggle', null, null, Gio.DBusCallFlags.NONE, -1, null, null);
        } catch (e) { /* no overview: harmless */ }
    });

    return button;
}

export function disable() {}
