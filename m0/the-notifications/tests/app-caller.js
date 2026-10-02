// An app stand-in for daemon.test.sh: everything here runs on ONE bus
// connection, so the daemon sees one sender. Prints `key=value` lines.
//   own <bar.js>
//           post, have other connections (busctl) replace and close the id,
//           then replace and close it from here
//   post <app> <summary>
//           post once and print "<id> <this connection's unique name>"
//   flood <bar.js>
//           post 30 at once, counting Changed signals, and print the history;
//           then wait for the rate limit to refill and post 20 more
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

if (ARGV[0] === 'post') {
    const id = bus.call_sync('org.freedesktop.Notifications', '/org/freedesktop/Notifications',
        'org.freedesktop.Notifications', 'Notify',
        new GLib.Variant('(susssasa{sv}i)', [ARGV[1], 0, '', ARGV[2], '', [], {}, 0]),
        new GLib.VariantType('(u)'), Gio.DBusCallFlags.NONE, 5000, null).deep_unpack()[0];
    print(`${id} ${bus.get_unique_name()}`);
} else if (ARGV[0] === 'own') {
    const id = notify('owned by app-caller');
    print(`id=${id}`);
    // Another connection (busctl) naming this id gets a fresh one, under a
    // different app_name and under the same one too: this connection, the
    // poster, is still on the bus. (daemon.test.sh covers a poster that left.)
    const busctl = (app, summary) => {
        const [, out] = GLib.spawn_command_line_sync(
            'busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications '
            + `org.freedesktop.Notifications Notify susssasa{sv}i ${app} ${id} '' `
            + `${GLib.shell_quote(summary)} '' 0 0 0`);
        return Number(new TextDecoder().decode(out).trim().split(/\s+/)[1]);
    };
    print(`foreign_same_id=${busctl('other', 'foreign replace') === id}`);
    print(`live_same_app_same_id=${busctl('app-caller', 'same app replace') === id}`);
    print(`own_replace_same_id=${notify('replaced by owner', id) === id}`);
    const history = () => {
        const [, out] = GLib.spawn_command_line_sync(`gjs -m ${GLib.shell_quote(ARGV[1])} history`);
        return new TextDecoder().decode(out).trim();
    };
    // CloseNotification from another connection does nothing; from the poster
    // it removes the notification.
    GLib.spawn_command_line_sync('busctl --user call org.freedesktop.Notifications /org/freedesktop/Notifications '
        + `org.freedesktop.Notifications CloseNotification u ${id}`);
    print(`after_foreign_close=${history()}`);
    bus.call_sync('org.freedesktop.Notifications', '/org/freedesktop/Notifications',
        'org.freedesktop.Notifications', 'CloseNotification', new GLib.Variant('(u)', [id]),
        null, Gio.DBusCallFlags.NONE, 5000, null);
    print(`after_owner_close=${history()}`);
} else if (ARGV[0] === 'flood') {
    let changed = 0;
    bus.signal_subscribe(null, 'org.theshell.Notifications1', 'Changed', '/org/theshell/Notifications',
        null, Gio.DBusSignalFlags.NONE, () => { changed += 1; });
    const ids = [];
    for (let i = 0; i < 30; i++) ids.push(notify(`flood ${i}`));
    wait(400);
    // Thirty posts span a few 100 ms windows at most, even on a slow machine;
    // without coalescing this would be twenty or more.
    print(`changed_ok=${changed >= 1 && changed <= 8} (${changed})`);
    print(`ids_unique=${new Set(ids).size === ids.length && !ids.includes(0)}`);
    // The bar's view between the two batches (ARGV[1] is the stand-in bar.js).
    const [, hist] = GLib.spawn_command_line_sync(`gjs -m ${GLib.shell_quote(ARGV[1])} history`);
    print(`mid_history=${new TextDecoder().decode(hist).trim()}`);
    // 20 tokens back after five seconds at four a second.
    wait(5500);
    for (let i = 0; i < 20; i++) notify(`second ${i}`);
    wait(200);
}
