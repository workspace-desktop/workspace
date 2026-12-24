// Who is calling Notify: the caller's sandbox identity.
//
// app_name is whatever the client writes into the call, so it cannot decide
// alone who may replace a notification. The sandbox an app runs in can: the
// bus daemon reports each connection's process id and security label, and
// from those this module reads the identity the way xdg-desktop-portal does.
//
//   snap:<name>        the AppArmor label "snap.<name>.<app> (enforce)", where
//                      <name> is the instance name ("vlc", or "vlc_test" for
//                      a parallel install)
//   flatpak:<app id>   /proc/<pid>/root/.flatpak-info, [Application] name=
//   host               neither: an ordinary process of this user
//   unknown            anything that could not be read for certain
//
// A read that fails for any reason other than "this file or label does not
// exist" gives unknown, never host. An unknown caller can replace only what
// its own connection posted.
//
// What this is not: a defence between host processes. They run as the same
// user and can ptrace or impersonate one another (one can even start itself in
// a user namespace with a made-up .flatpak-info). The boundary that matters is
// the one around sandboxed apps, which cannot do either.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

export const HOST = 'host';
export const UNKNOWN = 'unknown';

// Flatpak app ids are reverse-DNS: at least two dot-separated parts of
// [A-Za-z0-9_-], the first not starting with a digit, at most 255 bytes.
const FLATPAK_ID = /^[A-Za-z_][A-Za-z0-9_-]*(\.[A-Za-z0-9_-]+)+$/;
// Snap names, as snapd checks them: at most 40 lower case letters, digits and
// single dashes, not at either end, with at least one letter. A parallel
// install adds "_" and an instance key of 1 to 10 lower case letters or digits.
const SNAP_NAME = /^[a-z0-9]+(-[a-z0-9]+)*$/;
const SNAP_INSTANCE_KEY = /^[a-z0-9]{1,10}$/;

function validSnapInstance(instance) {
    const [name, key, ...rest] = instance.split('_');
    return rest.length === 0 && name.length <= 40 && SNAP_NAME.test(name) && /[a-z]/.test(name)
        && (key === undefined || SNAP_INSTANCE_KEY.test(key));
}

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

// The identity in a security label: snap:<instance name> for a snap's AppArmor
// label, UNKNOWN for a snap label that does not parse, and null for any other
// label (unconfined, an SELinux context, empty), which says nothing about a
// sandbox. The instance key stays in the identity, so two installs of one snap
// do not match each other.
export function parseSnapLabel(label) {
    if (typeof label !== 'string') return null;
    // "snap.firefox.firefox (enforce)", maybe with a trailing NUL or newline.
    const text = label.replace(/\0.*$/s, '').trim().replace(/\s+\([a-z]+\)$/, '');
    if (!text.startsWith('snap.')) return null;
    const instance = text.split('.')[1] ?? '';
    return validSnapInstance(instance) ? `snap:${instance}` : UNKNOWN;
}

// May `caller` ({sender, identity}) replace a notification whose owner
// ({sender, identity, app}) is stored with it, giving `app` as its app_name?
//  - The connection that posted it may.
//  - Another connection may when it has the same identity and the same
//    non-empty app_name. That keeps `notify-send -r` working, each run being a
//    new process, and lets a Flatpak or snap update its own notifications from
//    any of its connections.
//  - An unknown caller matches nothing but its own connection.
// A host program can give another host app's app_name and replace that app's
// notification. That is accepted: a host program already runs as the user and
// can do worse. A sandboxed app never matches a host one, or another app id.
export function mayReplace(owner, caller, app) {
    if (!owner || !caller) return false;
    if (owner.sender === caller.sender) return true;
    if (caller.identity === UNKNOWN || owner.identity !== caller.identity) return false;
    return typeof app === 'string' && app !== '' && owner.app === app;
}

// May `caller` close the notification? Only from the connection that posted
// it: CloseNotification carries no app_name to check.
export function mayClose(owner, caller) {
    return !!owner && !!caller && owner.sender === caller.sender;
}

// ---- reading it from the system ---------------------------------------------------------

const MAX_READ = 64 * 1024;

// The first MAX_READ bytes of a regular file as text. Rejects with the GIO
// error. Anything else (a FIFO in place of .flatpak-info would block the read
// in a GIO worker for good) is refused before it is opened. A swap between
// the check and the open needs control of the mount, which a Flatpak or snap
// app does not have over its own /.flatpak-info.
function readSmall(path) {
    return new Promise((resolve, reject) => {
        const file = Gio.File.new_for_path(path);
        file.query_info_async('standard::type', Gio.FileQueryInfoFlags.NONE, GLib.PRIORITY_DEFAULT, null, (qf, qres) => {
            try {
                if (qf.query_info_finish(qres).get_file_type() !== Gio.FileType.REGULAR) {
                    reject(new GLib.Error(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_REGULAR_FILE, `${path} is not a regular file`));
                    return;
                }
            } catch (e) {
                reject(e);
                return;
            }
            readOpened(file, resolve, reject);
        });
    });
}

function readOpened(file, resolve, reject) {
    file.read_async(GLib.PRIORITY_DEFAULT, null, (f, res) => {
        let stream;
        try {
            stream = f.read_finish(res);
        } catch (e) {
            reject(e);
            return;
        }
        stream.read_bytes_async(MAX_READ, GLib.PRIORITY_DEFAULT, null, (st, r) => {
            try {
                const bytes = st.read_bytes_finish(r);
                resolve(new TextDecoder().decode(bytes.toArray()));
            } catch (e) {
                reject(e);
            } finally {
                try { st.close(null); } catch (e) { /* closed */ }
            }
        });
    });
}

// "No such file" and "no label here" (EINVAL from an LSM attr file when that
// LSM is not active) are answers; every other error is not.
const isAbsent = (e) => e instanceof GLib.Error
    && (e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND)
        || e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.INVALID_ARGUMENT));

// GetConnectionCredentials for `sender`: {creds, pidfd, release}. `creds` is
// the unpacked dictionary. `pidfd` is a pidfd for the connection's process
// when the bus sends one (ProcessFD), else -1. release() closes every fd the
// reply carried.
function busCredentials(conn, sender) {
    return new Promise((resolve, reject) => {
        conn.call_with_unix_fd_list('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
            'GetConnectionCredentials', new GLib.Variant('(s)', [sender]), new GLib.VariantType('(a{sv})'),
            Gio.DBusCallFlags.NONE, 2000, null, null, (c, res) => {
                let fds = [];
                try {
                    const [reply, list] = c.call_with_unix_fd_list_finish(res);
                    fds = list ? list.steal_fds() : [];
                    const creds = reply.get_child_value(0).deep_unpack();
                    const index = creds.ProcessFD?.deep_unpack?.();
                    const pidfd = Number.isInteger(index) && index >= 0 && index < fds.length ? fds[index] : -1;
                    resolve({ creds, pidfd, release: () => closeAll(fds) });
                } catch (e) {
                    closeAll(fds);
                    reject(e);
                }
            });
    });
}

function closeAll(fds) {
    for (const fd of fds) {
        try { GLib.close(fd); } catch (e) { /* already closed */ }
    }
}

// True when `pidfd` still refers to a live process with id `pid`. The kernel
// writes "Pid: -1" in the fdinfo once that process has exited, so a live pid
// here cannot have been handed to another process.
async function pidfdAlive(pidfd, pid, readFile) {
    try {
        const m = /^Pid:\s*(-?\d+)\s*$/m.exec(await readFile(`/proc/self/fdinfo/${pidfd}`));
        return m !== null && Number(m[1]) === pid;
    } catch (e) {
        return false;
    }
}

// Reads the identity of the process behind `sender`. `credentials` and
// `readFile` are for the tests.
//
// The bus daemon reports the connection's security label and pid
// (GetConnectionCredentials), both recorded when the connection was made. A
// snap label decides at once: it does not depend on the process still being
// there. Otherwise the pid leads to /proc, and the pid can be stale: a
// sandboxed app can fork, keep the connection in the child, let the process
// that opened it exit, and wait for a host process to get its pid. The files
// read would then be the host process's. So the reads count only with a pidfd
// from the bus (ProcessFD), and only if its process is still alive after
// them: a pid cannot be reused while its process lives. A bus that sends no
// pidfd gives UNKNOWN to every caller without a snap label. dbus-daemon sends
// it from 1.16 (1.15.8 in the development series) and dbus-broker from version
// 34. On an older bus a notification can then be replaced only from the
// connection that posted it, so `notify-send -r` from a new process, or a
// Flatpak that reconnects, posts a new one instead.
export async function readIdentity(conn, sender, {
    credentials = busCredentials, readFile = readSmall,
} = {}) {
    let got;
    try {
        got = await credentials(conn, sender);
    } catch (e) {
        return UNKNOWN;
    }
    try {
        return await identityFrom(got.creds, got.pidfd, readFile);
    } finally {
        got.release?.();
    }
}

async function identityFrom(creds, pidfd, readFile) {
    let label = null;
    try {
        const raw = creds.LinuxSecurityLabel?.deep_unpack?.();
        if (raw) label = new TextDecoder().decode(raw instanceof Uint8Array ? raw : Uint8Array.from(raw));
    } catch (e) {
        return UNKNOWN;
    }
    const snap = parseSnapLabel(label);
    if (snap !== null) return snap;

    let pid;
    try {
        pid = creds.ProcessID?.deep_unpack?.();
    } catch (e) {
        return UNKNOWN;
    }
    if (!Number.isInteger(pid) || pid <= 0) return UNKNOWN;
    if (!Number.isInteger(pidfd) || pidfd < 0) return UNKNOWN;
    try {
        // A missing /proc/<pid> would make every read below look like "no such
        // file", so the process must be there first.
        await readFile(`/proc/${pid}/stat`);
    } catch (e) {
        return UNKNOWN;
    }
    let identity = null;
    try {
        identity = parseFlatpakInfo(await readFile(`/proc/${pid}/root/.flatpak-info`));
    } catch (e) {
        if (!isAbsent(e)) return UNKNOWN;
    }
    if (identity === null && label === null) {
        // A bus that does not report the label: read it from /proc instead.
        for (const path of [`/proc/${pid}/attr/apparmor/current`, `/proc/${pid}/attr/current`]) {
            try {
                identity = parseSnapLabel(await readFile(path));
                break;
            } catch (e) {
                if (!isAbsent(e)) return UNKNOWN;
            }
        }
    }
    if (!await pidfdAlive(pidfd, pid, readFile)) return UNKNOWN;
    return identity ?? HOST;
}

// Identities by unique bus name. Each name is read once and forgotten when it
// leaves the bus (unique names are never reused). All calls from one name wait
// on the same read, so a sender that sends many calls at once costs one read.
// Nothing here refuses a caller. Bounded:
//  - past `maxCached` names the oldest is forgotten (a name still waiting for
//    its read gets UNKNOWN);
//  - at most `maxReading` reads run at once, and the other names wait their
//    turn in order. A read past its deadline keeps its slot until it really
//    ends: GIO cannot cancel a read stuck in a worker thread (a hung FUSE
//    mount), so freeing the slot early would let stuck reads pile up;
//  - a name not answered `timeoutMs` after its first call, queue time
//    included, gives UNKNOWN. That holds when every slot is taken by a stuck
//    read too. It is below the 2 s a client such as workspace-bar's notify.js waits
//    for its Notify reply, so a call never goes ahead after its client gave
//    up on it;
//  - at most `maxWaitingPerSender` calls from one name wait for its read. Its
//    calls past that go ahead at once as UNKNOWN.
// `read(conn, sender)` and `watch(conn, sender, onGone)` are for the tests;
// the defaults read /proc and watch the bus.
export class IdentityCache {
    constructor({
        read = readIdentity,
        watch = watchName,
        maxCached = 512,
        maxReading = 16,
        maxWaitingPerSender = 64,
        timeoutMs = 1500,
    } = {}) {
        this.read = read;
        this.watch = watch;
        this.maxCached = maxCached;
        this.maxReading = maxReading;
        this.maxWaitingPerSender = maxWaitingPerSender;
        this.timeoutMs = timeoutMs;
        // sender -> {value, promise, resolve, conn, unwatch, waiting, timer, reading, done}
        this.entries = new Map();
        this.reading = 0;
        this.queue = new Map(); // sender -> entry, waiting for a read slot, oldest first
    }

    // The identity already known for `sender`, or undefined.
    peek(sender) {
        return this.entries.get(sender)?.value;
    }

    // True while `sender`'s identity is being read or waits to be.
    pending(sender) {
        const e = this.entries.get(sender);
        return e !== undefined && e.value === undefined;
    }

    // Calls `then(identity)` with `sender`'s identity: at once when it is
    // known, else after its read. Calls from one name keep their order while
    // they wait.
    withIdentity(conn, sender, then) {
        const known = this.peek(sender);
        if (known !== undefined) {
            then(known);
            return;
        }
        const pending = this.entries.get(sender);
        if (pending && pending.waiting >= this.maxWaitingPerSender) {
            then(UNKNOWN);
            return;
        }
        const promise = this.get(conn, sender);
        const entry = this.entries.get(sender);
        if (entry) entry.waiting += 1;
        promise.then(then).catch((e) => logError(e, 'workspace-notifications: a call failed after its identity read'));
    }

    // A promise of `sender`'s identity. Never rejects.
    get(conn, sender) {
        if (typeof sender !== 'string' || !sender.startsWith(':')) return Promise.resolve(UNKNOWN);
        const hit = this.entries.get(sender);
        if (hit) return hit.value !== undefined ? Promise.resolve(hit.value) : hit.promise;
        const entry = {
            value: undefined, promise: null, resolve: null, conn, unwatch: null, waiting: 0,
            timer: 0, reading: false, done: false,
        };
        entry.promise = new Promise((resolve) => { entry.resolve = resolve; });
        this.entries.set(sender, entry);
        this.queue.set(sender, entry);
        // The deadline runs from the first call, through the queue and the
        // read. A read can stall (a hung mount under /proc/<pid>/root, a bus
        // that does not answer): its callers get UNKNOWN then, and the read
        // keeps its slot until it ends.
        entry.timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, this.timeoutMs, () => {
            entry.timer = 0;
            this._settle(sender, entry, UNKNOWN);
            return GLib.SOURCE_REMOVE;
        });
        // Forget the name when it leaves the bus. If it has left already, the
        // watch reports that at once.
        const unwatch = this.watch(conn, sender, () => this.forget(sender, entry));
        if (this.entries.get(sender) === entry) entry.unwatch = unwatch;
        else unwatch?.(); // the watch reported the name gone before it returned
        while (this.entries.size > this.maxCached) {
            const [oldest, e] = this.entries.entries().next().value;
            this.forget(oldest, e);
        }
        this._next();
        return entry.promise;
    }

    _start(sender, entry) {
        this.reading += 1;
        entry.reading = true;
        const ended = (id) => {
            // The read has really ended: only now its slot is free.
            entry.reading = false;
            this.reading -= 1;
            this._settle(sender, entry, id);
            this._next();
        };
        Promise.resolve()
            .then(() => this.read(entry.conn, sender))
            .then(ended, () => ended(UNKNOWN));
    }

    // Answers `entry` once: from its read, its deadline, or its name leaving.
    _settle(sender, entry, id) {
        if (entry.done) return;
        entry.done = true;
        if (entry.timer) GLib.source_remove(entry.timer);
        entry.timer = 0;
        if (this.queue.get(sender) === entry) this.queue.delete(sender);
        const identity = typeof id === 'string' && id !== '' ? id : UNKNOWN;
        if (this.entries.get(sender) === entry) entry.value = identity;
        entry.resolve(identity);
        this._next();
    }

    _next() {
        while (this.reading < this.maxReading && this.queue.size) {
            const [sender, entry] = this.queue.entries().next().value;
            this.queue.delete(sender);
            this._start(sender, entry);
        }
    }

    forget(sender, entry) {
        if (this.entries.get(sender) !== entry) return;
        this.entries.delete(sender);
        // Gone from the bus (or evicted) before its read started: nothing to
        // read, and its calls go ahead as UNKNOWN. A read already running
        // keeps its slot until it ends.
        if (this.queue.get(sender) === entry) this._settle(sender, entry, UNKNOWN);
        const unwatch = entry.unwatch;
        entry.unwatch = null;
        unwatch?.();
    }
}

// Calls `onGone` once `sender` has left the bus (at once if it already has).
// Returns a function that stops watching.
function watchName(conn, sender, onGone) {
    let id = Gio.bus_watch_name_on_connection(conn, sender, Gio.BusNameWatcherFlags.NONE, null, () => onGone());
    return () => {
        if (!id) return;
        const w = id;
        id = 0;
        // Not from inside the watcher's own callback.
        GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
            Gio.bus_unwatch_name(w);
            return GLib.SOURCE_REMOVE;
        });
    };
}
