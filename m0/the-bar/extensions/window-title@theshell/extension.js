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
    const showIdle = () => {
        icon.set_visible(false);
        label.set_label('Workspace');
    };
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
            label.set_label(title || appId || 'Workspace');
            // Best-effort icon from the app id (matches the taskbar's approach).
            const app = appId ? Gio.DesktopAppInfo.new(`${appId}.desktop`) : null;
            const gicon = app?.get_icon?.();
            if (gicon) {
                icon.set_from_gicon(gicon);
                icon.set_visible(true);
            } else {
                icon.set_visible(false);
            }
        } catch (e) {
            showIdle();
        }
    };

    // Proxy construction is async: if the extension is torn down (hot-reload,
    // removal) before it lands, the callback must not register timers/signals
    // into a disposed context.
    let disposed = false;
    ctx.onCleanup(() => { disposed = true; });
    try {
        const WindowsProxy = Gio.DBusProxy.makeProxyWrapper(WINDOWS_IFACE);
        WindowsProxy(
            Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Windows',
            (p, error) => {
                if (disposed) return;
                if (error) { showIdle(); return; }
                proxy = p;
                // The properties are EmitsChangedSignal=false, so the cache never
                // updates by itself. The core sends Changed for any window list or
                // title change and FocusChanged for focus moves: each one re-reads
                // the properties, instead of a GetAll every few seconds.
                ctx.subscribeSignal(proxy, 'FocusChanged', refreshProps);
                ctx.subscribeSignal(proxy, 'Changed', refreshProps);
                // A restarted core sends nothing until something changes.
                ctx.connect(proxy, 'notify::g-name-owner', refreshProps);
                refreshProps();
            });
    } catch (e) {
        ctx.logError(e, 'window-title: Windows1 unavailable');
        showIdle();
    }

    // The host caches properties at proxy init; force-refresh via Properties.Get
    // (dotted name → the GIO proxy routes it to the Properties interface).
    // One GetAll in flight at a time: a terminal retitling itself on every
    // keystroke sends a burst of Changed, and the burst gets one more read
    // after the current one, not one read each.
    let inFlight = false;
    let again = false;
    function refreshProps() {
        if (!proxy || disposed) return;
        if (inFlight) {
            again = true;
            return;
        }
        inFlight = true;
        again = false;
        proxy.call(
            'org.freedesktop.DBus.Properties.GetAll',
            new GLib.Variant('(s)', ['org.theshell.Windows1']),
            Gio.DBusCallFlags.NONE, -1, null,
            (p, res) => {
                inFlight = false;
                if (disposed) return;
                try {
                    const [props] = p.call_finish(res).deep_unpack();
                    for (const [k, v] of Object.entries(props)) {
                        proxy.set_cached_property(k, v);
                    }
                    sync();
                } catch (e) { /* Core absent: keep idle label */ }
                if (again) refreshProps();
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
