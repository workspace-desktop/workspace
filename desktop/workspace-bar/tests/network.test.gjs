// The quick settings network icon against a fake NetworkManager. watchNetwork
// reaches the system bus through ctx.Gio, so the test hands it a fake bus that
// holds every call until the test answers or fails it.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/network.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { watchNetwork } from '../extensions/system-control@workspace/extension.js';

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

const calls = [];
let noAutoStart = true; // every call so far asked D-Bus not to start NetworkManager
const signals = [];
const sys = {
    call(_name, path, _iface, method, _params, _type, flags, _timeout, _cancel, cb) {
        if (!(flags & Gio.DBusCallFlags.NO_AUTO_START)) noAutoStart = false;
        calls.push({ path, method, cb });
    },
    call_finish(res) {
        if (res.error) throw new Error(res.error);
        return res.value;
    },
    signal_subscribe(_sender, _iface, member, _path, arg0, _flags, cb) {
        signals.push({ member, arg0, cb });
        return signals.length;
    },
    signal_unsubscribe() {},
};
const next = (method) => {
    const c = calls.shift();
    if (!c || c.method !== method) {
        printerr(`FAIL expected a ${method} call, got ${c ? c.method : 'none'}`);
        imports.system.exit(1);
    }
    return c;
};
const answer = (method, value) => next(method).cb(sys, { value });
const fail = (method) => next(method).cb(sys, { error: 'org.freedesktop.DBus.Error.NoReply' });
const activeConnections = (paths) => new GLib.Variant('(v)', [new GLib.Variant('ao', paths)]);
const active = (type, devices = []) => new GLib.Variant('(a{sv})', [{
    Type: new GLib.Variant('s', type),
    State: new GLib.Variant('u', 2),
    Devices: new GLib.Variant('ao', devices),
}]);
const ownerChanged = (owner) => {
    for (const s of signals) {
        if (s.member === 'NameOwnerChanged' && s.arg0 === 'org.freedesktop.NetworkManager') {
            s.cb(sys, 'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'NameOwnerChanged',
                new GLib.Variant('(sss)', ['org.freedesktop.NetworkManager', owner ? '' : ':1.7', owner]));
        }
    }
};

const cleanups = [];
const cancel = new Gio.Cancellable();
const life = { alive: () => !cancel.is_cancelled(), cancel, onCleanup: (f) => cleanups.push(f) };
const ctx = {
    Gio: { DBus: { system: sys }, DBusCallFlags: Gio.DBusCallFlags, DBusSignalFlags: Gio.DBusSignalFlags },
    GLib,
    timeoutAdd: (ms, cb) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, cb),
    logError: (e, m) => printerr(`${m}: ${e}`),
};
let shown = null;
let strength = null;
const refresh = watchNetwork(ctx, life, (kind, signal) => {
    shown = kind;
    strength = signal;
});

answer('Get', activeConnections(['/ac/1']));
answer('GetAll', active('802-3-ethernet'));
check(shown === 'wired', `a wired connection shows: ${shown}`);

// A Get that fails or times out keeps the icon and reads again.
refresh();
fail('Get');
check(shown === 'wired', `a failed Get keeps the icon: ${shown}`);
check(calls.length === 0, 'no retry before its delay');
spin(1200);
answer('Get', activeConnections(['/ac/1', '/ac/2']));

// So does a GetAll that fails for one of the active connections.
answer('GetAll', active('802-11-wireless'));
fail('GetAll');
check(shown === 'wired', `a failed GetAll keeps the icon: ${shown}`);
spin(2200);
answer('Get', activeConnections([]));
check(shown === 'offline', `the retry shows the new state: ${shown}`);

// A failed ActiveAccessPoint read shows Wi-Fi without a strength and reads again.
refresh();
answer('Get', activeConnections(['/ac/4']));
answer('GetAll', active('802-11-wireless', ['/dev/1']));
fail('Get');
check(shown === 'wifi' && strength === null, `a failed access point read: ${shown} ${strength}`);
spin(1200);
answer('Get', activeConnections(['/ac/4']));
answer('GetAll', active('802-11-wireless', ['/dev/1']));
answer('Get', new GLib.Variant('(v)', [new GLib.Variant('o', '/ap/1')]));
answer('Get', new GLib.Variant('(v)', [new GLib.Variant('y', 70)]));
check(shown === 'wifi' && strength === 70, `the retry reads the strength: ${shown} ${strength}`);

// NetworkManager leaving the bus hides the icon at once, and an answer still on
// its way does not bring it back.
refresh();
ownerChanged('');
check(shown === 'hidden', `NetworkManager gone: ${shown}`);
answer('Get', activeConnections(['/ac/1']));
check(shown === 'hidden' && calls.length === 0, `a late answer is ignored: ${shown}`);

// NetworkManager coming back reads everything again.
ownerChanged(':1.8');
spin(400);
answer('Get', activeConnections(['/ac/3']));
answer('GetAll', active('802-3-ethernet'));
check(shown === 'wired', `NetworkManager back: ${shown}`);
check(noAutoStart, 'no read can start NetworkManager');

cancel.cancel();
for (const f of cleanups) f();
imports.system.exit(0);
