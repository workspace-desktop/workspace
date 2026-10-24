// The bar's screencast indicator follows Core1.ScreencastActive. The Core sets it
// while the screencast portal reads the screen (wlr-screencopy is offered to the
// portal and nothing else) and clears it about two seconds after the screencast
// stops. Plain JS with no gi imports: the caller passes Gio in, so node can still
// load the extensions that import this.
// Test: dbus-run-session -- gjs -m m0/the-bar/tests/screencast.test.gjs

export const SCREENCAST_PROPERTY = 'ScreencastActive';
export const SCREENCAST_ICON = 'media-record-symbolic';
export const SCREENCAST_TOOLTIP = 'Your screen is being shared';

// Follow Core1.ScreencastActive through one cached proxy. The value arrives with the
// proxy's GetAll and with every PropertiesChanged after it, and the proxy reloads
// it when the Core restarts. Nothing polls. `onChange(active)` runs once the proxy
// is up and again on every change after that. No Core, or a Core too old to have
// the property, reads false. A throw in `onChange` is passed to `onError` (when
// given) and goes no further, since the proxy's signal handlers run straight from
// the main loop. Returns a stop function.
export function watchScreencast(Gio, onChange, onError = null) {
    let proxy = null;
    let sigs = [];
    let stopped = false;
    let last = null;
    const report = (v) => {
        if (stopped || v === last) return;
        last = v;
        try {
            onChange(v);
        } catch (e) {
            if (onError) onError(e);
        }
    };
    const read = () => {
        let v = false;
        try {
            const c = proxy?.get_cached_property(SCREENCAST_PROPERTY);
            v = c ? c.unpack() === true : false;
        } catch (e) {
            v = false;
        }
        report(v);
    };
    try {
        Gio.DBusProxy.new_for_bus(
            Gio.BusType.SESSION,
            Gio.DBusProxyFlags.DO_NOT_AUTO_START | Gio.DBusProxyFlags.GET_INVALIDATED_PROPERTIES,
            null, 'org.theshell.Core', '/org/theshell/Core', 'org.theshell.Core1', null,
            (_src, res) => {
                try {
                    proxy = Gio.DBusProxy.new_for_bus_finish(res);
                } catch (e) {
                    report(false);
                    return;
                }
                if (stopped) {
                    proxy = null;
                    return;
                }
                sigs = [proxy.connect('g-properties-changed', read), proxy.connect('notify::g-name-owner', read)];
                read();
            });
    } catch (e) {
        report(false);
    }
    return () => {
        stopped = true;
        if (proxy) for (const id of sigs) proxy.disconnect(id);
        sigs = [];
        proxy = null;
    };
}
