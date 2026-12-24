// A shell-component stand-in for daemon.test.sh: copied to <root>/workspace-bar/bar.js
// so the daemon's authz sees a bar. `setdnd` turns DND on (so the Notify the
// test posts lands in history without a toast window); `history` prints it.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
const call = (method, args) => Gio.DBus.session.call_sync(
    'org.workspacedesktop.Notifications', '/org/workspacedesktop/Notifications', 'org.workspacedesktop.Notifications1',
    method, args, null, Gio.DBusCallFlags.NONE, 5000, null);
try {
    if (ARGV[0] === 'setdnd') { call('SetDnd', new GLib.Variant('(b)', [true])); print('ok'); }
    else print(call(ARGV[0] === 'apps' ? 'GetApps' : 'History', null).deep_unpack()[0]);
} catch (e) {
    print(`denied:${e.message}`);
}
