// The D-Bus part of the backend of actions.js and power.js. The bar uses only this
// part, for its power menus.

/** Longest a D-Bus call may take. Confirm waits for the user, logind for a password when polkit asks. */
const CALL_TIMEOUT_MS = 10000;
/** logind answers a question about its state from memory. */
const STATE_TIMEOUT_MS = 2000;
const NO_TIMEOUT = 0x7fffffff;

function timeoutFor(name, method) {
    if (name !== 'org.freedesktop.login1') return method === 'Confirm' ? NO_TIMEOUT : CALL_TIMEOUT_MS;
    return /^(Can|List)/.test(method) ? STATE_TIMEOUT_MS : NO_TIMEOUT;
}

export function busBackend({ GLib, Gio }) {
    return {
        uid: new Gio.Credentials().get_unix_user(),
        call(bus, name, path, iface, method, args) {
            return new Promise((resolve, reject) => {
                // This throws without the bus. In here that rejects like any failed call.
                const conn = bus === 'system' ? Gio.DBus.system : Gio.DBus.session;
                const params = args ? new GLib.Variant(args.sig, args.values) : null;
                // SuspendWithFlags and the like have no `interactive` argument, they read it from here.
                const flags = method.endsWith('WithFlags')
                    ? Gio.DBusCallFlags.ALLOW_INTERACTIVE_AUTHORIZATION : Gio.DBusCallFlags.NONE;
                conn.call(name, path, iface, method, params, null, flags, timeoutFor(name, method), null, (c, res) => {
                    try {
                        resolve(c.call_finish(res).recursiveUnpack());
                    } catch (e) {
                        reject(e);
                    }
                });
            });
        },
        variant: (signature, value) => new GLib.Variant(signature, value),
        /** Did the other side go away before it answered? */
        gone(e) {
            return e instanceof GLib.Error && (e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.CLOSED)
                || e.matches(Gio.DBusError, Gio.DBusError.NO_REPLY));
        },
    };
}
