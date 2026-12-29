// workspace-bar fault ledger + crash-attribution breadcrumb — Stage 1 of extension
// isolation. In-process extensions can hard-crash the bar (native abort, sync
// infinite loop, OOM) in ways a JS try/catch can't contain. This module makes
// those failures ATTRIBUTABLE and SELF-HEALING without any out-of-process work:
//
//   - Breadcrumb: a tiny file in $XDG_RUNTIME_DIR naming the extension currently
//     executing. Set before every extension entry (enable/load/callback), cleared
//     after. If the bar process dies mid-entry, the file survives (tmpfs, outlives
//     the process) and names the culprit. The next bar start reads it and strikes
//     that extension. A hang (Stage 2 watchdog kills the bar) is attributed the
//     same way — the breadcrumb is still set because the callback never returned.
//
//   - Ledger (faults.json, persistent): per-uuid hard/soft strike counts on a
//     sliding window. HARD strike = a crash attributed to the extension. SOFT
//     strike = a callback that blocked the main loop past a threshold. At
//     QUARANTINE_HARD hard strikes (or QUARANTINE_SOFT soft), the extension is
//     quarantined: the host skips loading it until the user clears it. Quarantine
//     persists across restarts (that's the point — a crash-looping extension must
//     not take the bar down every login).
//
// Everything here degrades to a no-op on I/O error: a broken ledger must never be
// worse than no ledger.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

// v1 counted WALL-CLOCK time for soft strikes, so a machine busy with something
// else (a release build on every core) struck whatever extension happened to be
// running. v2 counts the callback's own CPU time. Loading a v1 ledger lifts every
// quarantine that soft strikes alone had tripped — those verdicts were built on
// the wrong ruler — and keeps the crash-attributed (hard) ones.
const LEDGER_VERSION = 2;
// Quarantine thresholds. Hard crashes are serious → 3 attributed crashes. Slow
// callbacks are a nuisance → tolerate more before quarantine.
const QUARANTINE_HARD = 3;
const QUARANTINE_SOFT = 12;
// A quarantine for this reason gets another try in every new bar process.
export const LOAD_FAILED = 'load failed';
// Sliding window for strike accumulation: strikes stop counting toward quarantine
// once the window since the FIRST strike elapses with no new strike, so a rare
// blip weeks apart never adds up. Quarantine, once tripped, is sticky regardless.
const WINDOW_MS = 10 * 60 * 1000; // 10 minutes
// A callback that holds the main loop longer than this earns a soft strike.
export const SLOW_CALLBACK_MS = 250;

function stateDir() {
    return GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'bar']);
}
function ledgerPath() {
    return GLib.build_filenamev([stateDir(), 'faults.json']);
}
// Runtime dir ($XDG_RUNTIME_DIR, tmpfs) — the breadcrumb must survive a process
// crash but not a reboot, and must never touch spinning disk on the hot path.
function breadcrumbPath() {
    const rt = GLib.get_user_runtime_dir();
    return GLib.build_filenamev([rt, 'workspace', 'bar-current-ext']);
}

function nowMs() {
    return GLib.get_real_time() / 1000;
}

// ---------------------------------------------------------------------------
// Breadcrumb — process-global (the whole bar process shares one fate).
// ---------------------------------------------------------------------------

let _crumbFile = null;
let _lastWritten = null; // dedup identical consecutive writes (hot path)
// Active-entry STACK (not a depth counter): sync nesting pushes/pops in order,
// while ASYNC holders (a module import awaiting evaluation) can be removed out
// of order by token — the file always names the most recent still-active entry,
// so an interleaved callback that hangs is attributed to ITSELF, not to whichever
// import happens to be in flight.
const _crumbStack = [];

function crumbFile() {
    if (_crumbFile) return _crumbFile;
    try {
        const dir = GLib.path_get_dirname(breadcrumbPath());
        GLib.mkdir_with_parents(dir, 0o700);
    } catch (e) {}
    _crumbFile = Gio.File.new_for_path(breadcrumbPath());
    return _crumbFile;
}

// Every guarded callback writes the breadcrumb twice (mark, then clear), and the
// bar runs many callbacks a second. Replacing the file each time cost a temp-file
// create, a write, a close and a rename. Instead the file stays open and each
// record is written over it in place at offset 0, padded with spaces to the
// longest record so far, and crumbReadStale trims the padding. A record is a few
// hundred bytes at most, which one write() to the runtime tmpfs lands whole, so a
// killed process leaves the old record or the new one. (A split write, which
// write_all would retry, could leave a mix that names no installed extension:
// the crash then goes unattributed, never blamed on the wrong one.)
// `_crumbInPlace` turns false after an in-place write failed: back to replacing.
let _crumbStream = null;
let _crumbInPlace = true;
let _crumbHigh = 0; // bytes in the file, at least as long as any record written
// Something else may delete or replace the file while it is open (a cleaner, an
// older bar mid-update writing it the old way), and writes would then go to an
// inode nobody reads. So every write first checks that the path still names the
// inode the stream has open, and reopens if not. One lstat: about 5 us, measured
// in gjs on tmpfs; the in-place write is about 4 us, the old replace about 19 us.
let _crumbIno = null;

function pathInode() {
    try {
        return crumbFile()
            .query_info('unix::inode', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null)
            .get_attribute_uint64('unix::inode');
    } catch (e) {
        return null; // deleted
    }
}

function crumbStream() {
    if (_crumbStream) {
        if (_crumbIno !== null && pathInode() === _crumbIno) return _crumbStream;
        try { _crumbStream.close(null); } catch (e) { /* already gone */ }
        _crumbStream = null;
    }
    const f = crumbFile();
    if (!f.query_exists(null)) {
        f.replace_contents(new TextEncoder().encode('\n'), null, false,
            Gio.FileCreateFlags.REPLACE_DESTINATION, null);
    }
    const stream = f.open_readwrite(null);
    const info = stream.query_info('unix::inode,standard::size', null);
    _crumbIno = info.get_attribute_uint64('unix::inode');
    // A previous process's record may be longer than any we write: cover it.
    _crumbHigh = info.get_size();
    _crumbStream = stream;
    // A new or replaced file does not hold our last record: write it again.
    _lastWritten = null;
    return stream;
}

function writeCrumbInPlace(stream, text) {
    const record = new TextEncoder().encode(text + '\n');
    const buf = new Uint8Array(Math.max(record.length, _crumbHigh)).fill(0x20);
    buf.set(record);
    stream.seek(0, GLib.SeekType.SET, null);
    const [ok, written] = stream.get_output_stream().write_all(buf, null);
    if (!ok || written !== buf.length) throw new Error('short breadcrumb write');
    _crumbHigh = buf.length;
}

function writeCrumb(text) {
    if (_crumbInPlace) {
        try {
            // Checks the path first, so a deleted file gets even an unchanged record.
            const stream = crumbStream();
            if (text === _lastWritten) return; // no-op: state unchanged
            writeCrumbInPlace(stream, text);
            _lastWritten = text;
            return;
        } catch (e) {
            _crumbInPlace = false;
            try { _crumbStream?.close(null); } catch (e2) { /* already gone */ }
            _crumbStream = null;
        }
    }
    if (text === _lastWritten) return; // no-op: state unchanged
    try {
        // Always write at least one byte (a trailing newline): g_file_replace_contents
        // asserts on a NULL/zero-length buffer, and an empty clear must still land as
        // an empty file — crumbReadStale trims the newline back to "" → no crash.
        crumbFile().replace_contents(
            new TextEncoder().encode(text + '\n'), null, false,
            Gio.FileCreateFlags.REPLACE_DESTINATION, null);
        // Only a record that landed counts, so a failed write is retried next time.
        _lastWritten = text;
    } catch (e) {
        // A breadcrumb we can't write just means this crash won't be attributed —
        // never a reason to disrupt the extension.
    }
}

// Mark the extension about to run. `phase` is import|enable|cb — informational,
// so the log/notice can say what it was doing. Returns a TOKEN that must be
// passed back to crumbClear — pairs of mark/clear can then overlap freely
// (async imports) without corrupting each other's attribution.
export function crumbMark(uuid, phase) {
    // No timestamp in the payload: it would defeat the writeCrumb dedup and force
    // two file replacements on every callback. uuid+phase is all attribution needs.
    const token = { text: `${uuid}\t${phase}` };
    _crumbStack.push(token);
    writeCrumb(token.text);
    return token;
}

// Leave the extension: remove THAT entry (wherever it sits) and re-write the
// file to the most recent still-active one — or empty, so a crash in the idle
// GTK loop (not extension code) isn't misattributed.
export function crumbClear(token) {
    const i = _crumbStack.indexOf(token);
    if (i >= 0) _crumbStack.splice(i, 1);
    writeCrumb(_crumbStack.length ? _crumbStack[_crumbStack.length - 1].text : '');
}

// The bar is about to end on purpose, maybe with an import of another extension
// under way. The next bar must not hold that one responsible.
export function crumbDrop() {
    writeCrumb('');
}

// Read (and consume) a breadcrumb left by a PREVIOUS bar process. Returns
// { uuid, phase } if the last process died mid-entry, else null.
export function crumbReadStale() {
    let parsed = null;
    try {
        const [ok, bytes] = GLib.file_get_contents(breadcrumbPath());
        if (ok) {
            const s = new TextDecoder().decode(bytes).trim();
            if (s) {
                const [uuid, phase] = s.split('\t');
                if (uuid) parsed = { uuid, phase: phase || 'unknown' };
            }
        }
    } catch (e) { /* no breadcrumb / unreadable → nothing to attribute */ }
    // Consume it so we never attribute the same crash twice.
    _lastWritten = null;
    writeCrumb('');
    return parsed;
}

// ---------------------------------------------------------------------------
// Fault ledger — persistent per-uuid strike accounting.
// ---------------------------------------------------------------------------

// Rebuild the per-uuid map from parsed JSON into a NULL-PROTOTYPE object with only
// well-typed records. Two things this defends against: (1) a `__proto__` (or other
// inherited-name) uuid — JSON.parse makes it an OWN key, and a null-proto target
// has no setter to hijack, so it lands as an ordinary entry instead of mutating
// Object.prototype or aliasing the prototype; (2) a malformed ledger where `ext`
// or a record is a non-object, which would otherwise make `_rec` throw.
function sanitizeExt(raw) {
    const ext = Object.create(null);
    if (raw && typeof raw === 'object' && !Array.isArray(raw)) {
        for (const k of Object.keys(raw)) {
            const v = raw[k];
            if (v && typeof v === 'object' && !Array.isArray(v)) {
                ext[k] = {
                    hard: Number(v.hard) || 0,
                    soft: Number(v.soft) || 0,
                    last: Number(v.last) || 0,
                    quarantined: !!v.quarantined,
                    lastReason: typeof v.lastReason === 'string' ? v.lastReason : '',
                };
            }
        }
    }
    return ext;
}

export class FaultLedger {
    constructor() {
        this._data = { version: LEDGER_VERSION, ext: Object.create(null) };
        this._load();
    }

    _load() {
        try {
            const [ok, bytes] = GLib.file_get_contents(ledgerPath());
            if (ok) {
                const parsed = JSON.parse(new TextDecoder().decode(bytes));
                if (parsed && typeof parsed === 'object') {
                    const ext = sanitizeExt(parsed.ext);
                    // No version, or one that is not a finite number, is v1 too (a
                    // hand-edited or pre-version file): a ledger that cannot say it
                    // is v2 keeps no v1 strikes.
                    const version = Number(parsed.version);
                    const fromV1 = !Number.isInteger(version) || version < 2;
                    if (fromV1) {
                        for (const uuid of Object.keys(ext)) {
                            const r = ext[uuid];
                            // Every v1 soft strike was measured with the wrong ruler, not
                            // only the ones that tripped: eleven of them left behind would
                            // make the first genuinely slow v2 callback a quarantine.
                            const lifted = r.quarantined && r.hard < QUARANTINE_HARD;
                            r.soft = 0;
                            if (lifted) {
                                // `last` stays: `_decay` needs it for any hard strikes
                                // left to keep ageing.
                                r.quarantined = false;
                                log(`[bar/faults] lifting the quarantine of ${uuid}: it was `
                                    + `tripped by slow-callback strikes counted on the wall `
                                    + `clock (ledger v1), which blamed extensions for a busy `
                                    + `machine (last reason: ${r.lastReason || 'none'})`);
                            }
                        }
                    }
                    // An update replaces the files under a running bar. The new
                    // extension then loads against modules the old process still has
                    // in memory, and can fail. A new process has the right ones. If
                    // the load fails again, the reason left here brings the
                    // quarantine back.
                    for (const uuid of Object.keys(ext)) {
                        const r = ext[uuid];
                        if (r.quarantined && r.lastReason.startsWith(`${LOAD_FAILED}:`)
                            && r.hard < QUARANTINE_HARD && r.soft < QUARANTINE_SOFT) {
                            r.quarantined = false;
                            log(`[bar/faults] trying ${uuid} again: ${r.lastReason}`);
                        }
                    }
                    this._data = { version: LEDGER_VERSION, ext };
                    if (fromV1) this._save();
                }
            }
        } catch (e) {
            // Corrupt/absent ledger → start clean. Never fatal.
        }
    }

    _save() {
        try {
            GLib.mkdir_with_parents(stateDir(), 0o700);
            GLib.file_set_contents(ledgerPath(), JSON.stringify(this._data, null, 2));
        } catch (e) { /* best-effort persistence */ }
    }

    // Own-property lookup on the null-proto map (no `__proto__`/inherited surprises).
    _rec(uuid) {
        let r = this._data.ext[uuid];
        if (!r || typeof r !== 'object') {
            r = { hard: 0, soft: 0, last: 0, quarantined: false, lastReason: '' };
            this._data.ext[uuid] = r;
        }
        return r;
    }

    // Leaky-bucket decay: drain one strike of each kind per WINDOW_MS elapsed since
    // the last strike, so isolated blips far apart are forgotten BUT a steady drip
    // (e.g. one slow callback a minute) still accumulates to the threshold instead
    // of being wiped by a hard window reset. A tripped quarantine stays sticky.
    _decay(r) {
        if (!r.last) return;
        const drained = Math.floor((nowMs() - r.last) / WINDOW_MS);
        if (drained > 0) {
            r.hard = Math.max(0, r.hard - drained);
            r.soft = Math.max(0, r.soft - drained);
        }
    }

    _strike(uuid, kind, reason) {
        const r = this._rec(uuid);
        if (r.quarantined) return false;
        this._decay(r);
        r.last = nowMs();
        if (kind === 'hard') r.hard++;
        else r.soft++;
        if (reason) r.lastReason = reason;
        const trip = r.hard >= QUARANTINE_HARD || r.soft >= QUARANTINE_SOFT;
        let newlyQuarantined = false;
        if (trip && !r.quarantined) {
            r.quarantined = true;
            newlyQuarantined = true;
        }
        this._save();
        return newlyQuarantined;
    }

    // A crash was attributed to `uuid`. Returns true if this tripped quarantine.
    hardStrike(uuid, reason) {
        return this._strike(uuid, 'hard', reason);
    }

    // A callback blocked the main loop too long. Returns true if it tripped quarantine.
    softStrike(uuid, reason) {
        return this._strike(uuid, 'soft', reason);
    }

    isQuarantined(uuid) {
        const r = this._data.ext[uuid];
        return !!(r && r.quarantined);
    }

    // The set of quarantined uuids (for the editor palette / a "N disabled" badge).
    quarantinedUuids() {
        return Object.keys(this._data.ext).filter((u) => this._data.ext[u].quarantined);
    }

    reason(uuid) {
        const r = this._data.ext[uuid];
        return r ? r.lastReason : '';
    }

    // Read-only strike counts for inspection; does not allocate or save a record.
    strikes(uuid) {
        const r = this._data.ext[uuid];
        if (!r) return { hard: 0, soft: 0, quarantined: false, reason: '' };
        return {
            hard: Number.isFinite(r.hard) ? r.hard : 0,
            soft: Number.isFinite(r.soft) ? r.soft : 0,
            quarantined: !!r.quarantined,
            reason: r.lastReason || '',
        };
    }

    // Re-flag a quarantine WITHOUT adding strikes — used when a user-initiated
    // re-enable fails to reload the extension: the ⚠/Re-enable affordance must
    // survive an editor rebuild, and the next re-enable should retry cleanly
    // (strikes stay at whatever clearQuarantine left them).
    requarantine(uuid, reason) {
        const r = this._rec(uuid);
        r.quarantined = true;
        if (reason) r.lastReason = reason;
        this._save();
    }

    // User (or an integration) clears a quarantine — reset its strikes too, giving
    // the extension a clean slate on the next load.
    clearQuarantine(uuid) {
        const r = this._data.ext[uuid];
        if (!r) return;
        r.quarantined = false;
        r.hard = 0;
        r.soft = 0;
        r.last = 0;
        this._save();
    }
}

// ---------------------------------------------------------------------------
// Stage 2: liveness heartbeat. A sync extension callback that hangs the single
// main-loop thread makes the bar UNRESPONSIVE while still alive — `kill -0` can't
// see it. A timer on the main loop pings every WATCHDOG_MS; if the loop hangs the
// ping stops, and the supervisor (systemd WatchdogSec, or the dev-supervisor via
// the heartbeat file's staleness) kills + restarts the bar. The breadcrumb, still
// set from inside the hung callback, then attributes the hang on the next start.
// ---------------------------------------------------------------------------

const WATCHDOG_MS = 2000;
// How long systemd waits for a ping of a bar that runs. The start has more time, see
// WatchdogSec in workspace-bar.service.
const HANG_MS = 15_000;

// Heartbeat file the dev-supervisor stat()s for staleness (the systemd path uses
// the sd_notify socket instead, but touching this too is harmless). The supervisor
// passes a per-run path via WORKSPACE_BAR_HEARTBEAT so a second, unrelated bar
// process can't refresh the file it watches; default path otherwise.
function heartbeatPath() {
    const override = GLib.getenv('WORKSPACE_BAR_HEARTBEAT');
    if (override) return override;
    return GLib.build_filenamev([GLib.get_user_runtime_dir(), 'workspace', 'bar-heartbeat']);
}

let _notifySock = null;
let _notifyAddr = null;
let _notifyDead = false;

// Minimal sd_notify(3): send a datagram to $NOTIFY_SOCKET. No-op off systemd.
// Pre-encoded systemd watchdog payload reused on every 2 s tick.
const WATCHDOG_BYTES = new TextEncoder().encode('WATCHDOG=1');

function sdNotify(state) {
    if (_notifyDead) return;
    const sockPath = GLib.getenv('NOTIFY_SOCKET');
    if (!sockPath) return;
    // Build the socket + address ONCE. A failure here is structural (no systemd, or
    // an unusable address) → give up permanently so we don't churn every 2s.
    if (!_notifySock) {
        try {
            _notifySock = new Gio.Socket({
                family: Gio.SocketFamily.UNIX,
                type: Gio.SocketType.DATAGRAM,
                protocol: Gio.SocketProtocol.DEFAULT,
            });
            _notifySock.init(null);
            // '@' prefixes an abstract-namespace socket; otherwise a filesystem path.
            _notifyAddr = sockPath.startsWith('@')
                ? Gio.UnixSocketAddress.new_with_type(
                    sockPath.slice(1), -1, Gio.UnixSocketAddressType.ABSTRACT)
                : Gio.UnixSocketAddress.new(sockPath);
        } catch (e) {
            _notifyDead = true;
            _notifySock = null;
            return;
        }
    }
    // A send failure is TRANSIENT (e.g. EAGAIN): swallow it and retry next tick.
    // Muting the watchdog here would make systemd abort a perfectly healthy bar.
    try {
        const bytes = state === 'WATCHDOG=1' ? WATCHDOG_BYTES : new TextEncoder().encode(state);
        _notifySock.send_to(_notifyAddr, bytes, null);
    } catch (e) { /* transient — try again in 2s */ }
}

function shouldWriteHeartbeat() {
    // When NOTIFY_SOCKET is set under systemd, sdNotify drives the watchdog.
    // Skip writing a runtime heartbeat file every 2 s unless a supervisor
    // explicitly asks for it via WORKSPACE_BAR_HEARTBEAT.
    return Boolean(GLib.getenv('WORKSPACE_BAR_HEARTBEAT')) || !GLib.getenv('NOTIFY_SOCKET');
}

function touchHeartbeat() {
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(heartbeatPath()), 0o700);
        // Content = unix seconds, so a watcher can read staleness without stat().
        GLib.file_set_contents(heartbeatPath(), String(Math.round(nowMs() / 1000)));
    } catch (e) {}
}

// Start the heartbeat. Call once, from the bar's process-once startup.
export function startWatchdog() {
    const writeFile = shouldWriteHeartbeat();
    sdNotify('WATCHDOG=1'); // systemd wants a prompt first ping
    if (writeFile) touchHeartbeat();
    // PRIORITY_HIGH so ordinary paint/idle load doesn't delay the ping and trip a
    // false timeout — only a genuine main-loop hang stops it.
    let starts = true;
    GLib.timeout_add(GLib.PRIORITY_HIGH, WATCHDOG_MS, () => {
        // The first time here, the bar and its extensions are up.
        if (starts) sdNotify(`WATCHDOG_USEC=${HANG_MS * 1000}`);
        starts = false;
        sdNotify('WATCHDOG=1');
        if (writeFile) touchHeartbeat();
        return GLib.SOURCE_CONTINUE;
    });
}
