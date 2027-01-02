// Whether a fullscreen window covers the screen the notifications show on, as the Core
// reports it. Asked when a sound is due and notifications are hidden over fullscreen.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

const CORE = 'org.workspacedesktop.Core';
const ROOT = '/org/workspacedesktop';
const IFACE = 'org.workspacedesktop';
const TIMEOUT_MS = 1000;

// `windows` is Windows1.Windows unpacked, `workspace` the active one and `outputs`
// those of Outputs1.GetState. Notifications show on the primary screen.
export function coversNotifications(windows, workspace, outputs) {
    const primary = outputs.find((o) => o.primary)?.name;
    return windows.some((w) => w.workspace === workspace && w.output === primary &&
        w.states.includes('fullscreen') && !w.states.includes('minimized'));
}

// Calls `then` with true or false. Without a Core that answers, nothing covers them.
export function askCovered(bus, then) {
    const call = (path, iface, method, args) => new Promise((resolve, reject) => {
        bus.call(CORE, `${ROOT}/${path}`, iface, method, args, null,
            Gio.DBusCallFlags.NO_AUTO_START, TIMEOUT_MS, null, (connection, result) => {
                try {
                    resolve(connection.call_finish(result).recursiveUnpack()[0]);
                } catch (e) {
                    reject(e);
                }
            });
    });
    const property = (object, name) => call(object, 'org.freedesktop.DBus.Properties', 'Get',
        new GLib.Variant('(ss)', [`${IFACE}.${object}1`, name]));
    Promise.all([
        property('Windows', 'Windows'),
        property('Workspaces', 'ActiveWorkspace'),
        call('Outputs', `${IFACE}.Outputs1`, 'GetState', null),
        property('Overview', 'State'),
    ]).then(
        // The open overview brings back what a fullscreen window covers.
        ([windows, workspace, state, overview]) => overview === 0 &&
            coversNotifications(windows, workspace, JSON.parse(state).outputs),
    ).catch(() => false).then(then);
}
