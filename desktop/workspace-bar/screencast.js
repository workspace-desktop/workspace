// The bar's screencast indicator follows Core1.ScreencastActive. The Core sets it
// while the screencast portal reads the screen (the capture protocols are offered
// to the portal and nothing else). It clears it when the portal's last capture
// session ends, or about two seconds after the last wlr-screencopy frame. Plain JS
// with no gi imports: the caller passes Gio in, so node can still load the
// extensions that import this.
// Test: dbus-run-session -- gjs -m desktop/workspace-bar/tests/screencast.test.gjs

const SCREENCAST_PROPERTY = 'ScreencastActive';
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
    return watchCoreFlag(Gio, SCREENCAST_PROPERTY, onChange, onError);
}

// Voice's sign follows Core1.VoiceLooking the same way. The Core sets it while a
// Voice task looks at or uses the real screens. A click calls StopVoiceWork,
// which ends Voice's work there as Escape twice does.
export const VOICE_PROPERTY = 'VoiceLooking';
export const VOICE_TOOLTIP = 'Voice is looking at your screen. Click to stop.';

export function stopVoiceWork(Gio, onError = null) {
    Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1',
        'StopVoiceWork', null, null, Gio.DBusCallFlags.NO_AUTO_START, 2000, null, (conn, res) => {
            try {
                conn.call_finish(res);
            } catch (e) {
                if (onError) onError(e);
            }
        });
}

// Follow one boolean property of Core1, as described above for ScreencastActive.
export function watchCoreFlag(Gio, property, onChange, onError = null) {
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
            const c = proxy?.get_cached_property(property);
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
            null, 'org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1', null,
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
