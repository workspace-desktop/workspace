// The quick settings Bluetooth count against a fake BlueZ on a private bus.
// watchBluetooth talks to the system bus, so the test points that at the private
// bus too, and refuses to run otherwise:
// dbus-run-session -- sh -c 'DBUS_SYSTEM_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS gjs -m desktop/workspace-bar/tests/bluetooth.test.gjs'
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { watchBluetooth } from '../extensions/system-control@workspace/extension.js';

if (Gio.DBus.system.get_guid() !== Gio.DBus.session.get_guid()) {
    printerr('bluetooth.test: run with DBUS_SYSTEM_BUS_ADDRESS set to the private session bus (see the top of this file)');
    imports.system.exit(1);
}

const spin = (ms) => {
    const end = Date.now() + ms;
    while (Date.now() < end) GLib.MainContext.default().iteration(false);
};
const check = (c, m) => {
    if (!c) {
        printerr(`FAIL ${m}`);
        imports.system.exit(1);
    }
    print(`ok ${m}`);
};

// A fake bluetoothd on its own connection. GetManagedObjects calls are held in
// `calls` so the test decides when and how each one is answered.
const xml = `<node><interface name="org.freedesktop.DBus.ObjectManager">
  <method name="GetManagedObjects"><arg type="a{oa{sa{sv}}}" direction="out"/></method>
</interface></node>`;
const bluez = Gio.DBusConnection.new_for_address_sync(GLib.getenv('DBUS_SESSION_BUS_ADDRESS'),
    Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, null, null);
const calls = [];
bluez.register_object('/', Gio.DBusNodeInfo.new_for_xml(xml).interfaces[0], (_c, _s, _p, _i, _m, _a, inv) => calls.push(inv), null, null);
const busCall = (method, args) => bluez.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
    method, args, null, 0, -1, null);
busCall('RequestName', new GLib.Variant('(su)', ['org.bluez', 4]));

const dev = (connected) => ({ 'org.bluez.Device1': { Connected: new GLib.Variant('b', connected) } });
const answer = (devices) => calls.shift().return_value(new GLib.Variant('(a{oa{sa{sv}}})', [devices]));
const fail = () => calls.shift().return_dbus_error('org.freedesktop.DBus.Error.Failed', 'test');
const added = (path, connected) => bluez.emit_signal(null, '/', 'org.freedesktop.DBus.ObjectManager', 'InterfacesAdded',
    new GLib.Variant('(oa{sa{sv}})', [path, dev(connected)]));
const changed = (path, connected) => bluez.emit_signal(null, path, 'org.freedesktop.DBus.Properties', 'PropertiesChanged',
    new GLib.Variant('(sa{sv}as)', ['org.bluez.Device1', { Connected: new GLib.Variant('b', connected) }, []]));

const cleanups = [];
const cancel = new Gio.Cancellable();
const life = { alive: () => !cancel.is_cancelled(), cancel, onCleanup: (f) => cleanups.push(f) };
const ctx = {
    Gio, GLib,
    timeoutAdd: (ms, cb) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, cb),
    logError: (e, m) => printerr(`${m}: ${e}`),
};
let shown = null;
const resync = watchBluetooth(ctx, life, (n) => {
    shown = n;
});
spin(200);
check(calls.length === 1, `one snapshot requested: ${calls.length}`);

// A device that connects while the snapshot is out is not lost to it.
added('/org/bluez/hci0/dev_A', true);
spin(200);
answer({ '/org/bluez/hci0/dev_B': dev(true), '/org/bluez/hci0/dev_C': dev(false) });
spin(200);
check(shown === 2, `snapshot plus a device added during the call: ${shown}`);

// A failed snapshot keeps the count and tries again.
resync();
spin(200);
fail();
spin(200);
check(shown === 2, `a failed snapshot keeps the count: ${shown}`);
spin(1200);
check(calls.length === 1, 'and is retried');
changed('/org/bluez/hci0/dev_B', false);
spin(200);
answer({ '/org/bluez/hci0/dev_A': dev(true), '/org/bluez/hci0/dev_B': dev(true) });
spin(200);
check(shown === 1, `a disconnect during the retry wins over the older snapshot: ${shown}`);

// Thousands of known but disconnected devices do not crowd out a connected one.
resync();
spin(200);
const many = {};
for (let i = 0; i < 5000; i++) many[`/org/bluez/hci0/dev_old${i}`] = dev(false);
answer(many);
spin(300);
check(shown === 0, `only connected devices count: ${shown}`);
changed('/org/bluez/hci0/dev_headset', true);
spin(200);
check(shown === 1, `a headset connecting after 5000 known devices shows: ${shown}`);

// bluetoothd stopping clears the count.
busCall('ReleaseName', new GLib.Variant('(s)', ['org.bluez']));
spin(300);
check(shown === 0, `bluetoothd gone: ${shown}`);

cancel.cancel();
for (const f of cleanups) f();
imports.system.exit(0);
