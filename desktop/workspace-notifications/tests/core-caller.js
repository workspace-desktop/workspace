// A Core stand-in for daemon.test.sh: emits `Core1.DialogWaits`. With `stranger` it does not
// own the Core's name, as any other program on the bus.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
const bus = Gio.DBus.session;
if (ARGV[0] !== 'stranger') {
    bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
        'RequestName', new GLib.Variant('(su)', ['org.workspacedesktop.Core', 0]), null,
        Gio.DBusCallFlags.NONE, 5000, null);
}
bus.emit_signal(null, '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1', 'DialogWaits', null);
bus.flush_sync(null);
