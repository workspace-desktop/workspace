// An app stand-in for daemon.test.sh. Prints `key=value` lines.
//   own <bar.js>
//           post, have other connections (busctl) replace and close the id,
//           then replace and close it from here (all on ONE bus connection, so
//           the daemon sees one sender)
//   burst   post 30 at once from one connection, counting Changed signals
//   concurrent
//           open two new connections; send 64 Notify calls at once from the
//           first and one from the second, and print whether all were answered
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const bus = Gio.DBus.session;
function notify(summary, replacesId = 0) {
    return bus.call_sync('org.freedesktop.Notifications', '/org/freedesktop/Notifications',
        'org.freedesktop.Notifications', 'Notify',
        new GLib.Variant('(susssasa{sv}i)', ['app-caller', replacesId, '', summary, '', [], {}, 0]),
        new GLib.VariantType('(u)'), Gio.DBusCallFlags.NONE, 5000, null).deep_unpack()[0];
}
function wait(ms) {
    const loop = new GLib.MainLoop(null, false);
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { loop.quit(); return GLib.SOURCE_REMOVE; });
    loop.run();
}

if (ARGV[0] === 'own') {
    const id = notify('owned by app-caller');
    print(`id=${id}`);
    // Another host connection (busctl) naming this id gets a fresh one under a
    // different app_name, and replaces it under the same one, whether or not
    // the poster is still connected (this one is).
    const busctl = (app, summary) => {
        const [, out] = GLib.spawn_command_line_sync(
            'busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications '
            + `org.freedesktop.Notifications Notify susssasa{sv}i ${app} ${id} '' `
            + `${GLib.shell_quote(summary)} '' 0 0 0`);
        return Number(new TextDecoder().decode(out).trim().split(/\s+/)[1]);
    };
    print(`foreign_same_id=${busctl('other', 'foreign replace') === id}`);
    print(`same_app_same_id=${busctl('app-caller', 'same app replace') === id}`);
    print(`own_replace_same_id=${notify('replaced by owner', id) === id}`);
    const history = () => {
        const [, out] = GLib.spawn_command_line_sync(`gjs -m ${GLib.shell_quote(ARGV[1])} history`);
        return new TextDecoder().decode(out).trim();
    };
    // CloseNotification from another host connection does nothing; from the
    // connection that last posted it, it removes the notification.
    GLib.spawn_command_line_sync('busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications '
        + `org.freedesktop.Notifications CloseNotification u ${id}`);
    print(`after_foreign_close=${history()}`);
    bus.call_sync('org.freedesktop.Notifications', '/org/freedesktop/Notifications',
        'org.freedesktop.Notifications', 'CloseNotification', new GLib.Variant('(u)', [id]),
        null, Gio.DBusCallFlags.NONE, 5000, null);
    print(`after_owner_close=${history()}`);
} else if (ARGV[0] === 'burst') {
    let changed = 0;
    bus.signal_subscribe(null, 'org.workspacedesktop.Notifications1', 'Changed', '/org/workspacedesktop/Notifications',
        null, Gio.DBusSignalFlags.NONE, () => { changed += 1; });
    const ids = [];
    for (let i = 0; i < 30; i++) ids.push(notify(`burst ${i}`));
    wait(400);
    // Thirty posts span a few 100 ms windows at most, even on a slow machine;
    // without coalescing this would be twenty or more.
    print(`changed_ok=${changed >= 1 && changed <= 8} (${changed})`);
    print(`ids_unique=${new Set(ids).size === ids.length && !ids.includes(0)}`);
} else if (ARGV[0] === 'concurrent') {
    // New connections, so the daemon has not read either identity yet.
    const address = Gio.dbus_address_get_for_bus_sync(Gio.BusType.SESSION, null);
    const open = () => Gio.DBusConnection.new_for_address_sync(address,
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
        null, null);
    const first = open();
    const second = open();
    const loop = new GLib.MainLoop(null, false);
    const ids = { first: [], second: [] };
    let errors = 0;
    let pending = 65;
    const send = (conn, key, summary) => conn.call('org.freedesktop.Notifications', '/org/freedesktop/Notifications',
        'org.freedesktop.Notifications', 'Notify',
        new GLib.Variant('(susssasa{sv}i)', [key, 0, '', summary, '', [], {}, 0]),
        new GLib.VariantType('(u)'), Gio.DBusCallFlags.NONE, 10000, null, (c, res) => {
            try {
                ids[key].push(c.call_finish(res).deep_unpack()[0]);
            } catch (e) {
                errors += 1;
                printerr(`${key}: ${e.message}`);
            }
            pending -= 1;
            if (pending === 0) loop.quit();
        });
    for (let i = 0; i < 64; i++) send(first, 'first', `first ${i}`);
    send(second, 'second', 'second 0');
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 15000, () => { loop.quit(); return GLib.SOURCE_REMOVE; });
    loop.run();
    const all = [...ids.first, ...ids.second];
    print(`first_answered=${ids.first.length}`);
    print(`second_answered=${ids.second.length}`);
    print(`errors=${errors}`);
    print(`ids_unique=${new Set(all).size === all.length && !all.includes(0)}`);
}
