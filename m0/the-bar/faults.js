// the-bar fault ledger + crash-attribution breadcrumb — Stage 1 of extension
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

const LEDGER_VERSION = 1;
// Quarantine thresholds. Hard crashes are serious → 3 attributed crashes. Slow
// callbacks are a nuisance → tolerate more before quarantine.
const QUARANTINE_HARD = 3;
const QUARANTINE_SOFT = 12;
// Sliding window for strike accumulation: strikes stop counting toward quarantine
// once the window since the FIRST strike elapses with no new strike, so a rare
// blip weeks apart never adds up. Quarantine, once tripped, is sticky regardless.
const WINDOW_MS = 10 * 60 * 1000; // 10 minutes
// A callback that holds the main loop longer than this earns a soft strike.
export const SLOW_CALLBACK_MS = 250;

function stateDir() {
    return GLib.build_filenamev([GLib.get_user_state_dir(), 'theshell', 'bar']);
}
function ledgerPath() {
    return GLib.build_filenamev([stateDir(), 'faults.json']);
}
// Runtime dir ($XDG_RUNTIME_DIR, tmpfs) — the breadcrumb must survive a process
// crash but not a reboot, and must never touch spinning disk on the hot path.
function breadcrumbPath() {
    const rt = GLib.get_user_runtime_dir();
    return GLib.build_filenamev([rt, 'theshell', 'bar-current-ext']);
}

function nowMs() {
    return GLib.get_real_time() / 1000;
}

// ---------------------------------------------------------------------------
// Breadcrumb — process-global (the whole bar process shares one fate).
// ---------------------------------------------------------------------------

let _crumbFile = null;
let _lastWritten = null; // dedup identical consecutive writes (hot path)
let _depth = 0; // nesting: a callback can enter another extension's callback

function crumbFile() {
    if (_crumbFile) return _crumbFile;
    try {
        const dir = GLib.path_get_dirname(breadcrumbPath());
        GLib.mkdir_with_parents(dir, 0o700);
    } catch (e) {}
    _crumbFile = Gio.File.new_for_path(breadcrumbPath());
    return _crumbFile;
}

function writeCrumb(text) {
    if (text === _lastWritten) return; // no-op: state unchanged
    _lastWritten = text;
    try {
        // Always write at least one byte (a trailing newline): g_file_replace_contents
        // asserts on a NULL/zero-length buffer, and an empty clear must still land as
        // an empty file — crumbReadStale trims the newline back to "" → no crash.
        crumbFile().replace_contents(
            new TextEncoder().encode(text + '\n'), null, false,
            Gio.FileCreateFlags.REPLACE_DESTINATION, null);
    } catch (e) {
        // A breadcrumb we can't write just means this crash won't be attributed —
        // never a reason to disrupt the extension.
    }
}

// Mark the extension about to run. `phase` is enable|load|cb — informational, so
// the log/notice can say what it was doing. Nesting-safe: only the OUTERMOST
// entry's uuid is recorded (that's the one on the stack if we abort).
export function crumbMark(uuid, phase) {
    if (_depth === 0) writeCrumb(`${uuid}\t${phase}\t${Math.round(nowMs())}`);
    _depth++;
}

// Leave the extension. When the last frame unwinds, clear the breadcrumb so a
// crash in the idle GTK loop (not our code) isn't misattributed.
export function crumbClear() {
    if (_depth > 0) _depth--;
    if (_depth === 0) writeCrumb('');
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

export class FaultLedger {
    constructor() {
        this._data = { version: LEDGER_VERSION, ext: {} };
        this._load();
    }

    _load() {
        try {
            const [ok, bytes] = GLib.file_get_contents(ledgerPath());
            if (ok) {
                const parsed = JSON.parse(new TextDecoder().decode(bytes));
                if (parsed && typeof parsed === 'object' && parsed.ext)
                    this._data = { version: LEDGER_VERSION, ext: parsed.ext };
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

    _rec(uuid) {
        let r = this._data.ext[uuid];
        if (!r) {
            r = { hard: 0, soft: 0, windowStart: 0, quarantined: false, lastReason: '' };
            this._data.ext[uuid] = r;
        }
        return r;
    }

    // Expire the strike window if it has gone quiet, so blips far apart don't
    // accumulate. Leaves a tripped quarantine untouched (sticky).
    _decay(r) {
        if (r.windowStart && nowMs() - r.windowStart > WINDOW_MS) {
            r.hard = 0;
            r.soft = 0;
            r.windowStart = 0;
        }
    }

    _strike(uuid, kind, reason) {
        const r = this._rec(uuid);
        this._decay(r);
        if (!r.windowStart) r.windowStart = nowMs();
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

    // User (or an integration) clears a quarantine — reset its strikes too, giving
    // the extension a clean slate on the next load.
    clearQuarantine(uuid) {
        const r = this._data.ext[uuid];
        if (!r) return;
        r.quarantined = false;
        r.hard = 0;
        r.soft = 0;
        r.windowStart = 0;
        this._save();
    }
}
