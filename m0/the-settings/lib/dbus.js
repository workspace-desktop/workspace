import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

export function call(bus, name, path, iface, method, params, reply, {
    flags = Gio.DBusCallFlags.NONE, timeout = 8_000, cancellable = null,
} = {}) {
    return new Promise((resolve, reject) => {
        bus.call(name, path, iface, method, params, reply ? new GLib.VariantType(reply) : null,
            flags, timeout, cancellable, (conn, res) => {
                try { resolve(conn.call_finish(res).recursiveUnpack()); }
                catch (error) { reject(error); }
            });
    });
}

export function getBus(type, cancellable = null) {
    return new Promise((resolve, reject) => {
        Gio.bus_get(type, cancellable, (_source, result) => {
            try { resolve(Gio.bus_get_finish(result)); }
            catch (error) { reject(error); }
        });
    });
}

export async function mapBounded(items, limit, fn) {
    const results = new Array(items.length);
    let next = 0;
    const workers = Math.min(Math.max(1, limit), items.length);
    await Promise.all(Array.from({ length: workers }, async () => {
        while (next < items.length) {
            const index = next++;
            results[index] = await fn(items[index], index);
        }
    }));
    return results;
}
