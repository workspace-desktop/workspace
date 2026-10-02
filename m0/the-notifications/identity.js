// Who is calling Notify: the caller's sandbox identity.
//
// app_name is whatever the client writes into the call, so it cannot decide
// who may touch a notification. The sandbox an app runs in can: the bus
// daemon reports each connection's process id and security label, and from
// those this module reads the identity the way xdg-desktop-portal does.
//
//   flatpak:<app id>   /proc/<pid>/root/.flatpak-info, [Application] name=
//   snap:<name>        an AppArmor label "snap.<name>.<app> (enforce)"
//   host               neither: an ordinary process of this user
//   sandbox:unknown    anything that could not be read for certain
//
// A read that fails for any reason other than "this file or label does not
// exist" gives sandbox:unknown, the most restricted identity, and never host.
//
// What this is not: a defence between host processes. They run as the same
// user and can ptrace or impersonate one another (one can even start itself in
// a user namespace with a made-up .flatpak-info). The boundary that matters is
// the one around sandboxed apps, which cannot do either.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

export const HOST = 'host';
export const UNKNOWN = 'sandbox:unknown';

// A sandboxed app with a known id: its notifications are its own, across
// all of its connections.
export const isAppIdentity = (id) => typeof id === 'string'
    && (id.startsWith('flatpak:') || id.startsWith('snap:'));

// Flatpak app ids are reverse-DNS: at least two dot-separated parts of
// [A-Za-z0-9_-], the first not starting with a digit, at most 255 bytes.
const FLATPAK_ID = /^[A-Za-z_][A-Za-z0-9_-]*(\.[A-Za-z0-9_-]+)+$/;
// Snap names: lower case letters, digits and dashes.
const SNAP_NAME = /^[a-z0-9][a-z0-9-]*$/;

// The identity in a .flatpak-info file's text: flatpak:<id>, or UNKNOWN when
// the file has no valid [Application] name (a runtime run on its own has only
// [Runtime]).
export function parseFlatpakInfo(text) {
    if (typeof text !== 'string') return UNKNOWN;
    try {
        const kf = new GLib.KeyFile();
        kf.load_from_bytes(new GLib.Bytes(new TextEncoder().encode(text)), GLib.KeyFileFlags.NONE);
        const name = kf.get_string('Application', 'name');
        if (typeof name === 'string' && name.length <= 255 && FLATPAK_ID.test(name)) return `flatpak:${name}`;
    } catch (e) { /* malformed, or no [Application] name */ }
    return UNKNOWN;
}

// The identity in a security label: snap:<name> for a snap's AppArmor label,
// UNKNOWN for a snap label that does not parse, and null for any other label
// (unconfined, an SELinux context, empty), which says nothing about a sandbox.
export function parseSnapLabel(label) {
    if (typeof label !== 'string') return null;
    // "snap.firefox.firefox (enforce)", maybe with a trailing NUL or newline.
    const text = label.replace(/\0.*$/s, '').trim().replace(/\s+\([a-z]+\)$/, '');
    if (!text.startsWith('snap.')) return null;
    const name = text.split('.')[1] ?? '';
    return SNAP_NAME.test(name) ? `snap:${name}` : UNKNOWN;
}

// May a caller replace (or, with `app` null, close) a notification it did not
// post from this connection? `owner` is {sender, identity, app} as stored with
// the notification; `caller` is {sender, identity}.
//  - The connection that posted it may.
//  - A sandboxed app with a known id may touch its own notifications from any
//    of its connections, and never another app's.
//  - A host caller may replace a host notification with the same non-empty
//    app_name. That is what keeps `notify-send -r` working, each run being a
//    new process. Host processes could impersonate each other anyway, so the
//    name check only keeps one host app from updating another by mistake.
//    Closing has no app_name to check, so a host caller closes only what its
//    own connection posted.
//  - sandbox:unknown matches nothing but its own connection.
export function mayTouch(owner, caller, app = null) {
    if (!owner || !caller) return false;
    if (owner.sender === caller.sender) return true;
    if (owner.identity !== caller.identity) return false;
    if (isAppIdentity(caller.identity)) return true;
    return caller.identity === HOST && typeof app === 'string' && app !== '' && owner.app === app;
}

// ---- reading it from the system ---------------------------------------------------------

const MAX_READ = 64 * 1024;

// The first MAX_READ bytes of a file as text. Rejects with the GIO error.
function readSmall(path) {
    return new Promise((resolve, reject) => {
        const file = Gio.File.new_for_path(path);
        file.read_async(GLib.PRIORITY_DEFAULT, null, (f, res) => {
            let stream;
            try {
                stream = f.read_finish(res);
            } catch (e) {
                reject(e);
                return;
            }
            stream.read_bytes_async(MAX_READ, GLib.PRIORITY_DEFAULT, null, (s, r) => {
                try {
                    const bytes = s.read_bytes_finish(r);
                    resolve(new TextDecoder().decode(bytes.toArray()));
                } catch (e) {
                    reject(e);
                } finally {
                    try { s.close(null); } catch (e) { /* closed */ }
                }
            });
        });
    });
}

// "No such file" and "no label here" (EINVAL from an LSM attr file when that
// LSM is not active) are answers; every other error is not.
const isAbsent = (e) => e instanceof GLib.Error
    && (e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND)
        || e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.INVALID_ARGUMENT));

function busCall(conn, method, args, type) {
    return new Promise((resolve, reject) => {
        conn.call('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', method,
            args, new GLib.VariantType(type), Gio.DBusCallFlags.NONE, 2000, null, (c, res) => {
                try {
                    resolve(c.call_finish(res));
                } catch (e) {
                    reject(e);
                }
            });
    });
}

// Reads the identity of the process behind `sender`.
//
// The pid comes from the bus daemon (GetConnectionCredentials), which recorded
// it when the connection was made. One race remains: if that process has
// exited and its pid has been reused, the files read here belong to the new
// process. The connection would normally have closed with the process, so the
// name is checked again after the reads and an identity read for a name that
// has gone is UNKNOWN. A connection handed to another process (by fork or fd
// passing) can outlive the pid; a sandboxed app cannot hand its connection to
// a host process, so this does not let it read as host by itself.
async function readIdentity(conn, sender) {
    let creds;
    try {
        creds = (await busCall(conn, 'GetConnectionCredentials', new GLib.Variant('(s)', [sender]), '(a{sv})'))
            .get_child_value(0).deep_unpack();
    } catch (e) {
        return UNKNOWN;
    }
    const pid = creds.ProcessID?.deep_unpack?.();
    if (!Number.isInteger(pid) || pid <= 0) return UNKNOWN;
    let label = null;
    try {
        const raw = creds.LinuxSecurityLabel?.deep_unpack?.();
        if (raw) label = new TextDecoder().decode(raw instanceof Uint8Array ? raw : Uint8Array.from(raw));
    } catch (e) { label = null; }

    let identity = null;
    try {
        // A missing /proc/<pid> would make every read below look like "no such
        // file", so the process must be there first.
        await readSmall(`/proc/${pid}/stat`);
    } catch (e) {
        return UNKNOWN;
    }
    try {
        identity = parseFlatpakInfo(await readSmall(`/proc/${pid}/root/.flatpak-info`));
    } catch (e) {
        if (!isAbsent(e)) return UNKNOWN;
    }
    if (identity === null) {
        // The bus daemon's label is the one taken when the connection was
        // made; /proc is the fallback for a bus that does not report it.
        let snap = parseSnapLabel(label);
        if (snap === null && label === null) {
            for (const path of [`/proc/${pid}/attr/apparmor/current`, `/proc/${pid}/attr/current`]) {
                try {
                    snap = parseSnapLabel(await readSmall(path));
                    break;
                } catch (e) {
                    if (!isAbsent(e)) return UNKNOWN;
                }
            }
        }
        identity = snap ?? HOST;
    }
    try {
        const [owned] = (await busCall(conn, 'NameHasOwner', new GLib.Variant('(s)', [sender]), '(b)')).deep_unpack();
        if (!owned) return UNKNOWN;
    } catch (e) {
        return UNKNOWN;
    }
    return identity;
}

// Identities by unique bus name. Each name is read once and forgotten when it
// leaves the bus (unique names are never reused). Bounded: past MAX_CACHED the
// oldest is forgotten, and past MAX_READING reads in flight a new name is
// UNKNOWN for that call instead of starting another.
const MAX_CACHED = 512;
const MAX_READING = 16;

export class IdentityCache {
    constructor() {
        this.entries = new Map(); // sender -> {value, promise, watch}
        this.reading = 0;
    }

    // The identity already known for `sender`, or undefined.
    peek(sender) {
        return this.entries.get(sender)?.value;
    }

    // A promise of `sender`'s identity.
    get(conn, sender) {
        if (typeof sender !== 'string' || !sender.startsWith(':')) return Promise.resolve(UNKNOWN);
        const hit = this.entries.get(sender);
        if (hit) return hit.value !== undefined ? Promise.resolve(hit.value) : hit.promise;
        if (this.reading >= MAX_READING) return Promise.resolve(UNKNOWN);
        this.reading += 1;
        const entry = { value: undefined, promise: null, watch: 0 };
        entry.promise = readIdentity(conn, sender)
            .catch(() => UNKNOWN)
            .then((id) => {
                this.reading -= 1;
                if (this.entries.get(sender) === entry) entry.value = id;
                return id;
            });
        this.entries.set(sender, entry);
        // Forget the name when it leaves the bus. If it has left already, the
        // watch reports that at once.
        entry.watch = Gio.bus_watch_name_on_connection(conn, sender, Gio.BusNameWatcherFlags.NONE,
            null, () => this.forget(sender, entry));
        while (this.entries.size > MAX_CACHED) {
            const [oldest, e] = this.entries.entries().next().value;
            this.forget(oldest, e);
        }
        return entry.promise;
    }

    forget(sender, entry) {
        if (this.entries.get(sender) !== entry) return;
        this.entries.delete(sender);
        if (entry.watch) {
            const w = entry.watch;
            entry.watch = 0;
            // Not from inside the watcher's own callback.
            GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
                Gio.bus_unwatch_name(w);
                return GLib.SOURCE_REMOVE;
            });
        }
    }
}
