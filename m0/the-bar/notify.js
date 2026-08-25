// A desktop notification with buttons, from the bar process itself.
//
// The bar has two things to tell the user that it used to keep to the log: an
// extension was auto-disabled (the quick-settings menu vanished for a whole day
// before anyone knew why), and a screen with bars on it went away. Both go
// through the session's notification daemon (the-notifications, or whatever
// owns org.freedesktop.Notifications), with actions routed back here.
//
// Order of operations matters (review): the daemon's UNIQUE name is looked up
// and the signals are subscribed BEFORE the notification is sent, so a button
// pressed the instant it appears is not lost in the gap, and a daemon that
// restarts (and hands out ids from 1 again) cannot reach an old handler.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const BUS = 'org.freedesktop.Notifications';
const PATH = '/org/freedesktop/Notifications';
const DBUS = 'org.freedesktop.DBus';
/** NotificationClosed reason for "a CloseNotification call" — i.e. us. */
export const CLOSED_BY_CALL = 3;

/**
 * Take a notification down (no-op for id 0). Fire-and-forget. `owner` is the
 * daemon's unique name the notification was sent to; with a different owner
 * now on the bus the id belongs to someone else's notification, so nothing is
 * sent (review).
 */
export function closeNotification(id, owner = null) {
    if (!id) return;
    const close = () => Gio.DBus.session.call(
        BUS, PATH, BUS, 'CloseNotification', new GLib.Variant('(u)', [id]),
        null, Gio.DBusCallFlags.NONE, 2000, null,
        (conn, res) => {
            try {
                conn.call_finish(res);
            } catch (e) { /* already gone, or no daemon: nothing to close */ }
        });
    if (!owner) {
        close();
        return;
    }
    // GDBusConnection has no owner lookup of its own; ask the bus. A different
    // owner now means the daemon restarted and this id is someone else's.
    Gio.DBus.session.call(
        DBUS, '/org/freedesktop/DBus', DBUS, 'GetNameOwner',
        new GLib.Variant('(s)', [BUS]), new GLib.VariantType('(s)'),
        Gio.DBusCallFlags.NONE, 2000, null,
        (c, r) => {
            let current = null;
            try {
                current = c.call_finish(r).deep_unpack()[0] || null;
            } catch (e) {
                current = null; // no daemon at all: nothing to close
            }
            if (current === owner) close();
        });
}

/**
 * @param summary  one line
 * @param body     a sentence or two
 * @param actions  [{ key, label }] — rendered as buttons
 * @param onAction (key) => void — called once, for the button pressed
 * @param onClose  (reason) => void — called once if it closed WITHOUT a button
 *                 (1 expired, 2 dismissed, 3 closed by a CloseNotification call, 4 undefined)
 * @param icon     icon name (default: the shell's)
 * @param replaces id of an earlier notification to replace, or 0
 * @param timeoutMs -1 = the daemon's default, 0 = never expire
 * @returns {Promise<number>} the notification id (0 if the daemon is unreachable)
 */
export function sendNotification({ summary, body, actions = [], onAction, onClose, icon = 'video-display-symbolic', replaces = 0, timeoutMs = -1 }) {
    return new Promise((resolve) => {
        const flat = [];
        for (const a of actions) flat.push(String(a.key), String(a.label));
        const wantsSignals = (actions.length > 0 && !!onAction) || !!onClose;

        // --- the signal side: armed BEFORE the send, torn down once ---------
        let id = 0; // 0 until the daemon answers; signals seen meanwhile are queued
        let subA = 0;
        let subC = 0;
        let lease = 0;
        let owner = null; // the daemon's unique name, if it could be resolved
        const early = []; // [nid, kind, arg] seen before the id was known
        const done = () => {
            if (subA) Gio.DBus.session.signal_unsubscribe(subA);
            if (subC) Gio.DBus.session.signal_unsubscribe(subC);
            if (lease) GLib.source_remove(lease);
            subA = subC = lease = 0;
        };
        const handle = (nid, kind, arg) => {
            if (id === 0) {
                early.push([nid, kind, arg]);
                return;
            }
            if (nid !== id) return;
            done();
            try {
                if (kind === 'action') {
                    if (onAction) onAction(arg);
                } else if (onClose) {
                    onClose(arg);
                }
            } catch (e) {
                logError(e, `[bar/notify] ${kind} handler threw`);
            }
        };
        const subscribe = (sender) => {
            // One answer, then stop listening; also stop when the daemon closes it
            // (dismissed, expired) so a late signal for a REUSED id can't fire a
            // stale handler. And stop after a day regardless: a daemon that crashed
            // never sends NotificationClosed, and a subscription with nothing to
            // hear must not outlive the process's interest. A sticky notice must
            // not outlive its handler with a button that does nothing either, so
            // the lease takes it down — from the daemon it was sent to (review).
            lease = GLib.timeout_add_seconds(GLib.PRIORITY_LOW, 24 * 3600, () => {
                lease = 0;
                if (owner) closeNotification(id, owner);
                done();
                return GLib.SOURCE_REMOVE;
            });
            subA = Gio.DBus.session.signal_subscribe(
                sender, BUS, 'ActionInvoked', PATH, null, Gio.DBusSignalFlags.NONE,
                (_c, _s, _p, _i, _sig, params) => {
                    const [nid, key] = params.deep_unpack();
                    handle(nid, 'action', key);
                });
            subC = Gio.DBus.session.signal_subscribe(
                sender, BUS, 'NotificationClosed', PATH, null, Gio.DBusSignalFlags.NONE,
                (_c, _s, _p, _i, _sig, params) => {
                    const [nid, reason] = params.deep_unpack();
                    handle(nid, 'close', reason);
                });
        };

        // --- the send ---------------------------------------------------------
        const send = () => {
            Gio.DBus.session.call(
                BUS, PATH, BUS, 'Notify',
                new GLib.Variant('(susssasa{sv}i)', ['Workspace', replaces, icon, summary, body, flat, {}, timeoutMs]),
                new GLib.VariantType('(u)'), Gio.DBusCallFlags.NONE, 2000, null,
                (conn, res) => {
                    let got = 0;
                    try {
                        got = conn.call_finish(res).deep_unpack()[0];
                    } catch (e) {
                        log(`[bar/notify] could not send "${summary}": ${e.message ?? e}`);
                    }
                    if (!got) {
                        done();
                        resolve(0);
                        return;
                    }
                    id = got;
                    // Anything that arrived for THIS id while it was unknown.
                    for (const [nid, kind, arg] of early.splice(0)) {
                        if (nid === id) handle(nid, kind, arg);
                    }
                    resolve(id);
                });
        };
        if (!wantsSignals) {
            send();
            return;
        }
        Gio.DBus.session.call(
            DBUS, '/org/freedesktop/DBus', DBUS, 'GetNameOwner',
            new GLib.Variant('(s)', [BUS]), new GLib.VariantType('(s)'),
            Gio.DBusCallFlags.NONE, 2000, null,
            (c2, r2) => {
                try {
                    owner = c2.call_finish(r2).deep_unpack()[0] || null;
                } catch (e) {
                    // Not running yet: Notify below auto-starts it. Match on the
                    // well-known name then — the owner is whoever answers.
                    owner = null;
                }
                subscribe(owner ?? BUS);
                send();
            });
    });
}
