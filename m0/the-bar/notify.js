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

/** Take a notification down (no-op for id 0). Fire-and-forget. */
export function closeNotification(id) {
    if (!id) return;
    Gio.DBus.session.call(
        BUS, PATH, BUS, 'CloseNotification', new GLib.Variant('(u)', [id]),
        null, Gio.DBusCallFlags.NONE, 2000, null,
        (conn, res) => {
            try {
                conn.call_finish(res);
            } catch (e) { /* already gone, or no daemon: nothing to close */ }
        });
}

/**
 * @param summary  one line
 * @param body     a sentence or two
 * @param actions  [{ key, label }] — rendered as buttons
 * @param onAction (key) => void — called once, for the button pressed
 * @param onClose  (reason) => void — called once if it closed WITHOUT a button
 * @param icon     icon name (default: the shell's)
 * @param replaces id of an earlier notification to replace, or 0
 * @param timeoutMs -1 = the daemon's default, 0 = never expire
 * @returns {Promise<number>} the notification id (0 if the daemon is unreachable)
 */
export function sendNotification({ summary, body, actions = [], onAction, onClose, icon = 'video-display-symbolic', replaces = 0, timeoutMs = -1 }) {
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
                if (!id || (!onAction && !onClose) || (actions.length === 0 && !onClose)) {
                    resolve(id);
                    return;
                }
                // Subscribe to the daemon's UNIQUE name, looked up now: a daemon that
                // restarts hands out ids from 1 again, and a subscription on the
                // well-known name would match the new daemon's reuse of this id
                // against the old handler (review). The old notification died with
                // the old daemon; its handler should too, and the lease sees to that.
                Gio.DBus.session.call(
                    'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
                    'GetNameOwner', new GLib.Variant('(s)', [BUS]), new GLib.VariantType('(s)'),
                    Gio.DBusCallFlags.NONE, 2000, null,
                    (c2, r2) => {
                        let sender = BUS;
                        try {
                            sender = c2.call_finish(r2).deep_unpack()[0] || BUS;
                        } catch (e) { /* fall back to the well-known name */ }
                        subscribe(sender);
                    });
                resolve(id);
                return;
                function subscribe(sender) {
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
                        // A sticky notice must not outlive its handler with a button that
                        // does nothing (review): take it down with the subscriptions.
                        closeNotification(id);
                        done();
                        return GLib.SOURCE_REMOVE;
                    });
                    // Sender = the well-known name: GDBus matches signals against its
                    // CURRENT owner, so only the daemon can answer. With a null sender
                    // any bus peer could forge an ActionInvoked with a guessed id and
                    // re-enable a crash-quarantined extension at will (review).
                    subA = Gio.DBus.session.signal_subscribe(
                        sender, BUS, 'ActionInvoked', PATH, null, Gio.DBusSignalFlags.NONE,
                        (_c, _s, _p, _i, _sig, params) => {
                            const [nid, key] = params.deep_unpack();
                            if (nid !== id) return;
                            done();
                            try {
                                if (onAction) onAction(key);
                            } catch (e) {
                                logError(e, '[bar/notify] action handler threw');
                            }
                        });
                    subC = Gio.DBus.session.signal_subscribe(
                        sender, BUS, 'NotificationClosed', PATH, null, Gio.DBusSignalFlags.NONE,
                        (_c, _s, _p, _i, _sig, params) => {
                            const [nid, reason] = params.deep_unpack();
                            if (nid !== id) return;
                            done();
                            // Closed WITHOUT a button: dismissed (2), expired (1), or
                            // taken down by a caller (3). The caller may want to know
                            // that its question went unanswered (review).
                            try {
                                if (onClose) onClose(reason);
                            } catch (e) {
                                logError(e, '[bar/notify] close handler threw');
                            }
                        });
                }
            });
    });
}
