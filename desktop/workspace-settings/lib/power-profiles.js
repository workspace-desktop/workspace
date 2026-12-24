const DAEMONS = [
    ['org.freedesktop.UPower.PowerProfiles', '/org/freedesktop/UPower/PowerProfiles'],
    ['net.hadess.PowerProfiles', '/net/hadess/PowerProfiles'],
];

export const DAEMON_MISSING = 'The power profiles daemon is not running.';

function fetchPowerProfileProperties({ Gio, GLib }, conn, name, path, cancellable, onReply) {
    conn.call(name, path, 'org.freedesktop.DBus.Properties', 'GetAll',
        new GLib.Variant('(s)', [name]), new GLib.VariantType('(a{sv})'),
        Gio.DBusCallFlags.NONE, -1, cancellable, (_conn, result) => {
            let reply;
            try {
                reply = conn.call_finish(result);
            } catch (e) {
                if (cancellable?.is_cancelled() || e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED)) return;
                onReply(null);
                return;
            }
            if (cancellable?.is_cancelled()) return;
            const map = new Map();
            const dict = reply.get_child_value(0).unpack();
            for (const [key, value] of Object.entries(dict)) map.set(key, value.unpack());
            onReply(map);
        });
}

// Asynchronous power-profiles client with explicit close(). Uses async bus_get
// and Properties.GetAll so absent daemons install no match rules, and calls
// signal_unsubscribe in close() so match rules drop without waiting for GC.
export function watchPowerProfiles({ Gio, GLib }, cancellable, listeners, done) {
    if (cancellable?.is_cancelled()) return;
    const propsChangedType = new GLib.VariantType('(sa{sv}as)');
    const nameOwnerChangedType = new GLib.VariantType('(sss)');

    Gio.bus_get(Gio.BusType.SYSTEM, cancellable, (_source, busResult) => {
        let conn;
        try {
            conn = Gio.bus_get_finish(busResult);
        } catch (e) {
            if (cancellable?.is_cancelled() || e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED)) return;
            done(null);
            return;
        }
        if (cancellable?.is_cancelled()) return;

        const attempt = (index) => {
            if (cancellable?.is_cancelled()) return;
            if (index >= DAEMONS.length) {
                done(null);
                return;
            }
            const [name, path] = DAEMONS[index];
            fetchPowerProfileProperties({ Gio, GLib }, conn, name, path, cancellable, (initial) => {
                if (cancellable?.is_cancelled()) return;
                if (!initial?.has('Profiles')) {
                    attempt(index + 1);
                    return;
                }

                let closed = false;
                let owner = name;
                let cache = initial;
                let refreshCancel = null;
                let ownerNews = false; // A newer refresh must not swallow this.
                let propsSub = 0;
                let ownerSub = 0;

                const cancelRefresh = () => {
                    if (!refreshCancel) return;
                    refreshCancel.cancel();
                    refreshCancel = null;
                };
                const refresh = (notify) => {
                    cancelRefresh();
                    const myCancel = new Gio.Cancellable();
                    refreshCancel = myCancel;
                    fetchPowerProfileProperties({ Gio, GLib }, conn, name, path, myCancel, (fresh) => {
                        if (refreshCancel === myCancel) refreshCancel = null;
                        if (closed || myCancel.is_cancelled()) return;
                        if (fresh) cache = fresh;
                        const news = ownerNews;
                        ownerNews = false;
                        notify?.();
                        if (news) listeners?.onOwnerChanged?.(owner);
                    });
                };

                propsSub = conn.signal_subscribe(
                    name, 'org.freedesktop.DBus.Properties', 'PropertiesChanged',
                    path, name, Gio.DBusSignalFlags.NONE,
                    (_c, _sender, _path, _iface, _signal, params) => {
                        if (closed || !params?.is_of_type(propsChangedType)) return;
                        const changed = params.get_child_value(1).unpack();
                        const invalidated = params.get_child_value(2).deepUnpack();
                        const keys = new Set();
                        for (const [key, value] of Object.entries(changed)) {
                            cache.set(key, value.unpack());
                            keys.add(key);
                        }
                        for (const key of invalidated) {
                            cache.delete(key);
                            keys.add(key);
                        }
                        if (invalidated.length > 0) {
                            refresh(() => listeners?.onChanged?.(null));
                            return;
                        }
                        if (keys.size > 0) listeners?.onChanged?.(keys);
                    });

                ownerSub = conn.signal_subscribe(
                    'org.freedesktop.DBus', 'org.freedesktop.DBus', 'NameOwnerChanged',
                    '/org/freedesktop/DBus', name, Gio.DBusSignalFlags.NONE,
                    (_c, _sender, _path, _iface, _signal, params) => {
                        if (closed || !params?.is_of_type(nameOwnerChangedType)) return;
                        const [, , newOwner] = params.deepUnpack();
                        if (!newOwner) {
                            cancelRefresh();
                            owner = null;
                            ownerNews = false;
                            cache.clear();
                            listeners?.onOwnerChanged?.(null);
                            return;
                        }
                        owner = newOwner;
                        ownerNews = true;
                        refresh();
                    });

                done({
                    get_connection: () => conn,
                    get_name: () => name,
                    get_object_path: () => path,
                    get_interface_name: () => name,
                    get_name_owner: () => owner,
                    get_cached_property: (property) => cache.get(property) ?? null,
                    close: () => {
                        if (closed) return;
                        closed = true;
                        cancelRefresh();
                        if (propsSub) {
                            try { conn.signal_unsubscribe(propsSub); } catch (e) { /* connection gone */ }
                            propsSub = 0;
                        }
                        if (ownerSub) {
                            try { conn.signal_unsubscribe(ownerSub); } catch (e) { /* connection gone */ }
                            ownerSub = 0;
                        }
                        cache.clear();
                    },
                });
            });
        };
        attempt(0);
    });
}

export function readPowerProfileProperty(proxy, property) {
    return proxy.get_cached_property(property)?.deepUnpack();
}

export function availablePowerProfiles(proxy) {
    return (readPowerProfileProperty(proxy, 'Profiles') ?? [])
        .map((entry) => entry.Profile?.deepUnpack())
        .filter(Boolean);
}

function switchError(Gio, error) {
    const matches = (code) => error.matches(Gio.DBusError, code);
    if (matches(Gio.DBusError.SERVICE_UNKNOWN) || matches(Gio.DBusError.NAME_HAS_NO_OWNER))
        return DAEMON_MISSING;
    if (/no authentication agent/i.test(error.message))
        return 'This session has no authentication agent to show the permission prompt.';
    if (matches(Gio.DBusError.ACCESS_DENIED) || matches(Gio.DBusError.AUTH_FAILED)
        || error.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.PERMISSION_DENIED)
        || /not authorized/i.test(error.message))
        return 'This session is not allowed to switch power profiles.';
    if (matches(Gio.DBusError.NO_REPLY) || matches(Gio.DBusError.TIMEOUT)
        || error.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.TIMED_OUT))
        return 'The power profiles daemon did not respond.';
    Gio.DBusError.strip_remote_error(error);
    return `The power profiles daemon could not apply the change. ${error.message}`;
}

export function setPowerProfile({ Gio, GLib }, proxy, id, cancellable, done) {
    const params = new GLib.Variant('(ssv)', [
        proxy.get_interface_name(), 'ActiveProfile', new GLib.Variant('s', id),
    ]);
    proxy.get_connection().call(proxy.get_name(), proxy.get_object_path(),
        'org.freedesktop.DBus.Properties', 'Set', params, new GLib.VariantType('()'),
        Gio.DBusCallFlags.ALLOW_INTERACTIVE_AUTHORIZATION, 120000, cancellable,
        (connection, result) => {
            let message = null;
            try {
                connection.call_finish(result);
            } catch (e) {
                if (e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED)) return;
                message = switchError(Gio, e);
            }
            if (!cancellable?.is_cancelled()) done(message);
        });
}
