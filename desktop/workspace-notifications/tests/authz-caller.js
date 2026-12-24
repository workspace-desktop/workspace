// A caller for authz-harness.js. Copied to <root>/workspace-bar/bar.js (a shell
// component by path) and to an unrelated path (not one) by authz.test.sh.
import Gio from 'gi://Gio';
try {
    const r = Gio.DBus.session.call_sync(
        'org.workspacedesktop.NotificationsAuthzTest', '/test', 'org.workspacedesktop.AuthzTest', 'Probe',
        null, null, Gio.DBusCallFlags.NONE, 5000, null);
    print(`allowed:${r.deep_unpack()[0]}`);
} catch (e) {
    print(`denied:${e.message}`);
}
