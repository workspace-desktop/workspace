// A desktop notification with buttons, from the bar process itself.
//
// The bar has two things to tell the user that it used to keep to the log: an
// extension was auto-disabled (the quick-settings menu vanished for a whole day
// before anyone knew why), and a screen with bars on it went away. Both go
// through the session's notification daemon (the-notifications, or whatever
// owns org.freedesktop.Notifications), with actions routed back here.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const BUS = 'org.freedesktop.Notifications';
const PATH = '/org/freedesktop/Notifications';

/**
 * @param summary  one line
 * @param body     a sentence or two
 * @param actions  [{ key, label }] — rendered as buttons
 * @param onAction (key) => void — called once, for the button pressed
 * @param icon     icon name (default: the shell's)
 * @param replaces id of an earlier notification to replace, or 0
 * @param timeoutMs -1 = the daemon's default, 0 = never expire
 * @returns {Promise<number>} the notification id (0 if the daemon is unreachable)
 */
export function sendNotification({ summary, body, actions = [], onAction, icon = 'video-display-symbolic', replaces = 0, timeoutMs = -1 }) {
    return new Promise((resolve) => {
        const flat = [];
        for (const a of actions) flat.push(String(a.key), String(a.label));
        Gio.DBus.session.call(
            BUS, PATH, BUS, 'Notify',
            new GLib.Variant('(susssasa{sv}i)', ['Workspace', replaces, icon, summary, body, flat, {}, timeoutMs]),
            new GLib.VariantType('(u)'), Gio.DBusCallFlags.NONE, 2000, null,
            (conn, res) => {
                let id = 0;
                try {
                    id = conn.call_finish(res).deep_unpack()[0];
                } catch (e) {
                    log(`[bar/notify] could not send "${summary}": ${e.message ?? e}`);
                    resolve(0);
                    return;
                }
                if (!id || !onAction || actions.length === 0) {
                    resolve(id);
                    return;
                }
                // One answer, then stop listening; also stop when the daemon closes
                // it (dismissed, expired) so a late signal for a REUSED id can't fire
                // a stale handler. And stop after a day regardless: a daemon that
                // crashed never sends NotificationClosed, and a subscription with
                // nothing to hear must not outlive the process's interest (review).
                let subA = 0;
                let subC = 0;
                let lease = 0;
                const done = () => {
                    if (subA) Gio.DBus.session.signal_unsubscribe(subA);
                    if (subC) Gio.DBus.session.signal_unsubscribe(subC);
                    if (lease) GLib.source_remove(lease);
                    subA = subC = lease = 0;
                };
                lease = GLib.timeout_add_seconds(GLib.PRIORITY_LOW, 24 * 3600, () => {
                    lease = 0;
                    done();
                    return GLib.SOURCE_REMOVE;
                });
                subA = Gio.DBus.session.signal_subscribe(
                    null, BUS, 'ActionInvoked', PATH, null, Gio.DBusSignalFlags.NONE,
                    (_c, _s, _p, _i, _sig, params) => {
                        const [nid, key] = params.deep_unpack();
                        if (nid !== id) return;
                        done();
                        try {
                            onAction(key);
                        } catch (e) {
                            logError(e, '[bar/notify] action handler threw');
                        }
                    });
                subC = Gio.DBus.session.signal_subscribe(
                    null, BUS, 'NotificationClosed', PATH, null, Gio.DBusSignalFlags.NONE,
                    (_c, _s, _p, _i, _sig, params) => {
                        const [nid] = params.deep_unpack();
                        if (nid === id) done();
                    });
                resolve(id);
            });
    });
}
