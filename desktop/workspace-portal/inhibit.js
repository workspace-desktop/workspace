// Keep the two ScreenSaver paths and portal requests in one bounded table.
// Core alone decides which of these callers has a visible window.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const SAVER = 'org.freedesktop.ScreenSaver';
const PATHS = ['/ScreenSaver', '/org/freedesktop/ScreenSaver'];
const PORTAL = 'org.freedesktop.impl.portal.Inhibit';
const DESKTOP = '/org/freedesktop/portal/desktop';
const ERROR = 'org.freedesktop.DBus.Error.';
const iface = (name, body) => Gio.DBusNodeInfo.new_for_xml(
    `<node><interface name="${name}">${body}</interface></node>`).interfaces[0];
const saver = iface(SAVER, `
  <method name="Inhibit"><arg type="s"/><arg type="s"/><arg type="u" direction="out"/></method>
  <method name="UnInhibit"><arg type="u"/></method>
  <method name="GetActive"><arg type="b" direction="out"/></method>
  <method name="GetActiveTime"><arg type="u" direction="out"/></method>
  <signal name="ActiveChanged"><arg type="b"/></signal>`);
const portal = iface(PORTAL, `
  <method name="Inhibit"><arg type="o"/><arg type="s"/><arg type="s"/><arg type="u"/><arg type="a{sv}"/></method>
  <method name="CreateMonitor"><arg type="o"/><arg type="o"/><arg type="s"/><arg type="s"/><arg type="u" direction="out"/></method>
  <method name="QueryEndResponse"><arg type="o"/></method>`);
const request = iface('org.freedesktop.impl.portal.Request', '<method name="Close"/>');

export function exportInhibitors(bus, trustedFrontend, sendIdle) {
    const holds = new Map();
    let next = GLib.random_int();
    let last = 'IDLE';
    let activeSince = 0;

    function publish(reply) {
        const owners = new Set();
        for (const h of holds.values()) {
            if (!h.owner) continue;
            if (h.flags & 8) owners.add(h.owner);
            if (h.flags & 4) owners.add('SLEEP');
        }
        const line = ['IDLE', ...owners].join(' ');
        if (line === last) return;
        try {
            sendIdle(line);
            last = line;
        } catch (e) {
            logError(e, 'Could not update idle requests');
            reply?.return_dbus_error(ERROR + 'Failed', 'Could not update idle requests');
            try {
                if (reply) bus.flush_sync(null);
            } finally {
                imports.system.exit(1);
            }
        }
    }

    function drop(key, reply) {
        const h = holds.get(key);
        if (!h) return;
        holds.delete(key);
        if (h.object) bus.unregister_object(h.object);
        for (const watch of h.watches) Gio.bus_unwatch_name(watch);
        if (h.owner) publish(reply);
    }

    function call(_conn, sender, _path, name, method, params, reply) {
        const fail = (kind, message) => reply.return_dbus_error(ERROR + kind, message);
        if (params.get_size() > 4096) return fail('LimitsExceeded', 'Request too large');
        if (method === 'GetActive')
            return reply.return_value(new GLib.Variant('(b)', [activeSince !== 0]));
        if (method === 'GetActiveTime') {
            const seconds = activeSince ? Math.floor((GLib.get_monotonic_time() - activeSince) / 1e6) : 0;
            return reply.return_value(new GLib.Variant('(u)', [seconds]));
        }
        if (method === 'UnInhibit') {
            const [cookie] = params.deepUnpack();
            if (holds.get(cookie)?.sender !== sender) return fail('InvalidArgs', 'Unknown cookie');
            drop(cookie, reply);
            return reply.return_value(null);
        }
        if (method === 'CreateMonitor') return reply.return_value(new GLib.Variant('(u)', [2]));
        if (method === 'QueryEndResponse') return reply.return_value(null);

        let client = sender;
        let key;
        let sandbox = '';
        let flags = 8;
        if (name === PORTAL) {
            const [handle, app, window, requested, options] = params.deepUnpack();
            if (!trustedFrontend(sender)) return fail('AccessDenied', 'Expected the desktop portal');
            if (![4, 8, 12].includes(requested))
                return fail('NotSupported', 'Only idle and sleep requests are available');
            flags = requested;
            // xdg-desktop-portal constructs the path with the original unique bus name. It adds
            // a random part when the app has used the token before, or never sends one.
            const match = handle.match(/^\/org\/freedesktop\/portal\/desktop\/request\/(\d+)_(\d+)(?:\/[a-zA-Z0-9_]+){1,2}$/);
            if (!match || handle.length > 512 || app.length > 255 || window.length > 512 ||
                (options.reason?.get_size() ?? 0) > 1025 || holds.has(handle))
                return fail('InvalidArgs', 'Invalid idle request');
            client = `:${match[1]}.${match[2]}`;
            if (!Gio.dbus_is_unique_name(client)) return fail('InvalidArgs', 'Invalid client');
            key = handle;
            // Flatpak uses a bus proxy. Only use an ID supplied by the verified frontend.
            if (/^[A-Za-z0-9_-]+(?:\.[A-Za-z0-9_-]+){2,}$/.test(app) && app.length <= 96)
                sandbox = app;
        } else {
            if (params.get_child_value(0).get_size() > 256 || params.get_child_value(1).get_size() > 1025)
                return fail('LimitsExceeded', 'Name or reason too long');
            do { next = (next + 1) >>> 0; } while (!next || holds.has(next));
            key = next;
        }
        if (holds.size >= 32 || [...holds.values()].filter(h => h.client === client).length >= 8)
            return fail('LimitsExceeded', 'Too many idle requests');

        const h = { sender, client, flags, watches: [] };
        holds.set(key, h);
        for (const peer of new Set([sender, client]))
            h.watches.push(Gio.bus_watch_name_on_connection(bus, peer, Gio.BusNameWatcherFlags.NONE,
                null, () => { if (holds.get(key) === h) drop(key); }));
        if (name === PORTAL) {
            h.object = bus.register_object(key, request, (_c, who, _p, _i, _m, _a, close) => {
                if (who !== sender) return close.return_dbus_error(ERROR + 'AccessDenied', 'Wrong owner');
                drop(key, close);
                close.return_value(null);
            }, null, null);
        }
        bus.call('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
            'GetConnectionUnixProcessID', new GLib.Variant('(s)', [client]), null, 0, 2000, null,
            (conn, res) => {
                let pid;
                try { [pid] = conn.call_finish(res).deepUnpack(); } catch { /* disconnected */ }
                if (!pid || holds.get(key) !== h) {
                    if (holds.get(key) === h) drop(key);
                    return fail('Failed', 'Idle request ended');
                }
                // By program too: each connection of an app counts from zero, and a
                // few of them would take every place.
                h.program = sandbox || pid;
                if ([...holds.values()].filter(o => o.program === h.program).length > 8) {
                    drop(key);
                    return fail('LimitsExceeded', 'Too many idle requests');
                }
                h.owner = sandbox ? `${pid}:${sandbox}` : String(pid);
                publish(reply);
                reply.return_value(name === PORTAL ? null : new GLib.Variant('(u)', [key]));
            });
    }
    bus.register_object(DESKTOP, portal, call, null, null);
    for (const path of PATHS) bus.register_object(path, saver, call, null, null);
    bus.own_name(SAVER, Gio.BusNameOwnerFlags.DO_NOT_QUEUE, null, null);

    const sync = (status) => {
        if (!status || !!activeSince === status[3]) return;
        activeSince = status[3] ? GLib.get_monotonic_time() : 0;
        for (const path of PATHS)
            bus.emit_signal(null, path, SAVER, 'ActiveChanged', new GLib.Variant('(b)', [!!activeSince]));
    };
    bus.signal_subscribe('org.workspacedesktop.Core', 'org.freedesktop.DBus.Properties', 'PropertiesChanged',
        '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1', 0,
        (_c, _s, _p, _i, _m, params) =>
            // Core reports many other properties here. Unpack only this one.
            sync(params.get_child_value(1).lookup_value('IdleStatus', null)?.deepUnpack()));
    bus.call('org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.freedesktop.DBus.Properties', 'Get',
        new GLib.Variant('(ss)', ['org.workspacedesktop.Core1', 'IdleStatus']), null,
        Gio.DBusCallFlags.NO_AUTO_START, 2000, null, (conn, res) => {
            try { sync(conn.call_finish(res).deepUnpack()[0].deepUnpack()); } catch { /* Core offline */ }
        });
}
