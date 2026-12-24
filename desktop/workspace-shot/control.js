// workspace-shot's end of the Core's PRIVATE control channel: a socket the Core hands it
// at spawn by fd inheritance (WORKSPACE_CONTROL_FD), never the session bus, so no
// other app can reach the compositor's captures. Line protocol (see
// workspace-core/src/control.rs):
//   FULL [+pointer|+pointer-also] [<connector>] <name>
//   AREA [+pointer] <x> <y> <w> <h> <name> | WINDOW [+pointer] <id> <name>
//   ->  OK <path> | ERR <msg>
//   REC [flags] FULL <connector> | REC [flags] AREA <x> <y> <w> <h>
//   REC [flags] WINDOW <id>  ->  OK recording | OK recording indicator | ERR <msg>
//     (flags: +pointer, +audio=desktop or +audio=desktop+mic, and +encoder=<name>)
//     ("indicator": the Core started the stop control, rec-indicator.js, and the
//     recording belongs to it now)
//   REC_STOP -> OK stopped | OK idle;  REC_STATE -> OK recording <ms> | OK idle
// AREA takes GLOBAL layout coordinates. OK means the capture was queued: the Core
// renders it afterwards and writes the file on another thread.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

// The Core drops a capture that it runs within 50 ms of the previous one
// (state.rs, screenshot_rate_ok). It still answers OK, so the dropped capture only
// shows as a file that never appears. Freezing several screens sends several
// captures in a row, so every request leaves at least this long after the last one
// has landed (ControlQueue).
export const CAPTURE_GAP_US = 100 * 1000;

let captureSeq = 0;

/**
 * A name for a capture file, unique in this process and across restarts: a counter
 * for names taken back to back (the monotonic clock can read the same microsecond
 * twice, and two freezes are queued in one loop), and the monotonic time for a
 * process that started again, whose counter starts over. The Core makes the path
 * from the name alone (screenshot.rs, path_for): two equal names would be one file,
 * and one screen's freeze would overwrite the other's.
 */
export function captureName(prefix) {
    captureSeq += 1;
    return `${prefix}-${captureSeq}-${GLib.get_monotonic_time()}`;
}

// How long the queue waits for a capture's file before it sends the next request
// anyway: a capture that never lands (its screen went away, the GPU was lost) must
// not hold the queue for good.
const LAND_TIMEOUT_MS = 2000;

/** The socket itself. One request, one reply. */
export class ControlChannel {
    constructor() {
        this._out = null; // Gio.OutputStream
        this._in = null; // Gio.DataInputStream
        this._conn = null; // kept alive
        this._used = false; // a socket was adopted; see open()
    }

    get ready() {
        return this._out !== null;
    }

    /**
     * Wrap the inherited fd. False when there is none or it is unusable, and always
     * after a first success: once poison() has closed the fd, its number can belong to
     * any socket opened since (the Wayland or the bus connection), and wrapping it
     * again would write capture requests into that.
     */
    open() {
        if (this._used) return false;
        const fdStr = GLib.getenv('WORKSPACE_CONTROL_FD');
        if (!fdStr) return false;
        const fd = parseInt(fdStr, 10);
        // Guard NaN / stdio: GJS coerces NaN to 0 crossing into C, so an unguarded
        // value would wrap stdin (fd 0) as the "control socket". The Core passes fd 3.
        if (!Number.isInteger(fd) || fd < 3) {
            logError(new Error(`invalid WORKSPACE_CONTROL_FD: ${fdStr}`), 'workspace-shot');
            return false;
        }
        // Used from here on, even if wrapping it fails: a later try could find the
        // same number on another socket.
        this._used = true;
        let sock;
        try {
            sock = Gio.Socket.new_from_fd(fd);
        } catch (e) {
            logError(e, 'workspace-shot: control channel unavailable');
            return false;
        }
        return this.adopt(sock);
    }

    /** Use `sock` as the channel (open() does, with the inherited fd; tests directly). */
    adopt(sock) {
        this._used = true;
        try {
            this._conn = sock.connection_factory_create_connection();
            this._out = this._conn.get_output_stream();
            this._in = new Gio.DataInputStream({ base_stream: this._conn.get_input_stream() });
            return true;
        } catch (e) {
            logError(e, 'workspace-shot: control channel unavailable');
            this.poison();
            return false;
        }
    }

    // Tear down the channel after a fault: a timeout, the Core closing its end, a read
    // or write error. The fd is inherited from the Core (single fd, not
    // reconnectable), so the streams are simply closed and nulled; `ready` turns false,
    // and the next capture reports "no control channel" and hides cleanly instead of
    // reading a stale, desynced reply off a reused stream or waiting out the timeout.
    poison() {
        try { this._conn?.close(null); } catch (e) { /* already gone */ }
        this._conn = null;
        this._out = null;
        this._in = null;
    }

    /** Write one request. cb(path, null) on OK, cb(null, message) on error. */
    send(line, cb) {
        if (!this._out) return cb(null, 'no control channel');
        // Fire the callback EXACTLY ONCE, and cap the wait: without a deadline, a
        // Core that never replies (wedged serve thread, dropped reply) leaves the
        // capture caller's `hide()` unreached, so the invisible fullscreen ghost
        // overlay keeps blocking ALL input with no recovery (resilience audit).
        let done = false;
        const cancel = new Gio.Cancellable();
        let timeoutId = 0;
        const finish = (path, err) => {
            if (done) return;
            done = true;
            if (timeoutId) { GLib.source_remove(timeoutId); timeoutId = 0; }
            cb(path, err);
        };
        // The channel is no good after any of these: down first, then the answer.
        const fail = (err) => {
            this.poison();
            finish(null, err);
        };
        timeoutId = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 10, () => {
            timeoutId = 0;
            cancel.cancel();
            this.poison(); // prevent a late reply from desyncing the next request
            finish(null, 'control request timed out');
            return GLib.SOURCE_REMOVE;
        });
        try {
            this._out.write_all(new TextEncoder().encode(`${line}\n`), null);
            this._in.read_line_async(GLib.PRIORITY_DEFAULT, cancel, (stream, res) => {
                try {
                    const [reply] = stream.read_line_finish_utf8(res);
                    if (reply === null) return fail('control channel closed');
                    if (reply.startsWith('OK ')) return finish(reply.slice(3), null);
                    // An ERR is an answer: the channel itself is fine.
                    return finish(null, reply.startsWith('ERR ') ? reply.slice(4) : reply);
                } catch (e) {
                    fail(e.message);
                }
            });
        } catch (e) {
            fail(e.message);
        }
    }
}

/**
 * Capture requests in order, one at a time, each sent only once the one before has
 * landed, and then at least `gapUs` later.
 *
 * The reply is simply the next line on the socket, so a second request sent before
 * the first reply would read the first one's answer. And the Core answers OK when it
 * has queued a capture, not when it has run it (control.rs, handle): after a stall
 * (a busy frame, several screens to render) it runs whatever queued up in one go, and
 * two captures run less than 50 ms apart lose the second. A capture has run once its
 * file exists, so the next request waits for that, or for `landMs`, and the gap
 * counts from there.
 * `send(line, cb)` must call cb exactly once; `ready()` says whether the channel is
 * up (a channel that is down fails at once instead of waiting out the gap);
 * `landed(path)` whether a capture's file exists.
 */
export class ControlQueue {
    constructor({
        send,
        ready,
        gapUs = CAPTURE_GAP_US,
        landed = (path) => GLib.file_test(path, GLib.FileTest.EXISTS),
        landMs = LAND_TIMEOUT_MS,
        pollMs = 25,
    }) {
        this._send = send;
        this._ready = ready;
        this._gapUs = gapUs;
        this._landed = landed;
        this._landMs = landMs;
        this._pollMs = pollMs;
        this._queue = [];
        this._busy = false;
        this._timer = 0;
        this._lastDone = -Infinity;
    }

    /**
     * Queue `line`. cb(path, err) runs once with the reply, as soon as it comes; the
     * queue then waits for the file on its own. `wanted()` is asked again right before
     * sending: when it says no, the request is never sent and cb gets the error
     * 'canceled'. `sent()` runs when the request goes out. `landing: false` is for
     * a request that makes no file (the recording verbs): the next one goes out
     * right after its reply, with no wait for a file and no capture gap.
     */
    request(line, cb, { wanted = () => true, sent = null, landing = true } = {}) {
        this._queue.push({ line, cb, wanted, sent, landing });
        this._pump();
    }

    _pump() {
        while (!this._busy && !this._timer && this._queue.length) {
            const next = this._queue[0];
            if (!next.wanted()) {
                this._queue.shift();
                this._reply(next, null, 'canceled');
                continue;
            }
            const wait = this._lastDone + this._gapUs - GLib.get_monotonic_time();
            if (wait > 0 && this._ready()) {
                this._timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, Math.ceil(wait / 1000), () => {
                    this._timer = 0;
                    this._pump();
                    return GLib.SOURCE_REMOVE;
                });
                return;
            }
            this._queue.shift();
            this._busy = true;
            if (next.sent) {
                try {
                    next.sent();
                } catch (e) {
                    logError(e, 'workspace-shot: control send hook failed');
                }
            }
            this._send(next.line, (path, err) => {
                this._reply(next, path, err);
                // Answered with a path: the Core will run the capture, when it gets
                // to it. Not answered (an error): nothing will run.
                if (path && !err && next.landing) this._awaitLanding(path);
                else if (next.landing) this._done();
                else this._next();
            });
        }
    }

    _awaitLanding(path) {
        const deadline = GLib.get_monotonic_time() + this._landMs * 1000;
        const check = () => {
            let landed = false;
            try {
                landed = this._landed(path);
            } catch (e) {
                landed = false;
            }
            if (landed || GLib.get_monotonic_time() >= deadline) {
                this._done();
                return GLib.SOURCE_REMOVE;
            }
            return GLib.SOURCE_CONTINUE;
        };
        if (check() === GLib.SOURCE_CONTINUE) GLib.timeout_add(GLib.PRIORITY_DEFAULT, this._pollMs, check);
    }

    _done() {
        this._busy = false;
        this._lastDone = GLib.get_monotonic_time();
        this._pump();
    }

    /** After a request without a file: the gap still counts from the last capture. */
    _next() {
        this._busy = false;
        this._pump();
    }

    _reply(entry, path, err) {
        try {
            entry.cb(path, err);
        } catch (e) {
            logError(e, 'workspace-shot: control reply handler failed');
        }
    }
}

/**
 * Delete a capture nobody wants any more, once it exists. The Core answers before
 * it renders and writes the file on another thread, so deleting right away could
 * miss it and leave a frame of the screen behind in the private dir.
 */
export function reapLater(path) {
    let ticks = 0;
    reaps++;
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 100, () => {
        const landed = GLib.file_test(path, GLib.FileTest.EXISTS);
        if (landed) {
            try {
                Gio.File.new_for_path(path).delete(null);
            } catch (e) { /* already gone */ }
        }
        if (!landed && ++ticks <= 50) return GLib.SOURCE_CONTINUE;
        reaps--;
        return GLib.SOURCE_REMOVE;
    });
}

let reaps = 0;

/** Does reapLater still wait for a file? The process must not end before it has. */
export const reaping = () => reaps > 0;

/**
 * Wait for a capture's file at `path`, checking every `tickMs`, and run exactly one of:
 * - `dropped()` once `current()` says the capture is no longer wanted (its opening
 *   closed: a screen came or went). Checked before the file, so a file that lands
 *   late is never saved for an opening that is gone; it is deleted once it lands.
 * - `landed()` once the file exists.
 * - `gaveUp()` after `maxTicks` without either; the file is deleted should it land
 *   later.
 */
export function awaitCapture(path, { current, landed, dropped, gaveUp, tickMs = 150, maxTicks = 34 }) {
    let tries = 0;
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, tickMs, () => {
        tries += 1;
        if (!current()) {
            reapLater(path);
            dropped();
            return GLib.SOURCE_REMOVE;
        }
        if (GLib.file_test(path, GLib.FileTest.EXISTS)) {
            landed();
            return GLib.SOURCE_REMOVE;
        }
        if (tries > maxTicks) {
            reapLater(path);
            gaveUp();
            return GLib.SOURCE_REMOVE;
        }
        return GLib.SOURCE_CONTINUE;
    });
}
