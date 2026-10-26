// the-shot's end of the Core's PRIVATE control channel: a socket the Core hands it
// at spawn by fd inheritance (THESHELL_CONTROL_FD), never the session bus, so no
// other app can reach the compositor's captures. Line protocol (see
// the-core/src/control.rs):
//   FULL [<connector>] <name> | AREA <x> <y> <w> <h> <name> | WINDOW <id> <name>
//   ->  OK <path> | ERR <msg>
// AREA takes GLOBAL layout coordinates. OK means the capture was queued: the Core
// renders it afterwards and writes the file on another thread.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

// The Core drops a capture that comes within 50 ms of the previous one
// (state.rs, screenshot_rate_ok). It still answers OK, so the dropped capture only
// shows as a file that never appears. Freezing several screens sends several
// captures in a row, so every request leaves at least this long after the last.
export const CAPTURE_GAP_US = 100 * 1000;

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
        const fdStr = GLib.getenv('THESHELL_CONTROL_FD');
        if (!fdStr) return false;
        const fd = parseInt(fdStr, 10);
        // Guard NaN / stdio: GJS coerces NaN to 0 crossing into C, so an unguarded
        // value would wrap stdin (fd 0) as the "control socket". The Core passes fd 3.
        if (!Number.isInteger(fd) || fd < 3) {
            logError(new Error(`invalid THESHELL_CONTROL_FD: ${fdStr}`), 'the-shot');
            return false;
        }
        let sock;
        try {
            sock = Gio.Socket.new_from_fd(fd);
        } catch (e) {
            logError(e, 'the-shot: control channel unavailable');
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
            logError(e, 'the-shot: control channel unavailable');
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
 * Requests in order, one on the wire at a time, at least `gapUs` apart.
 *
 * The reply is simply the next line on the socket, so a second request sent before
 * the first reply would read the first one's answer. The rest wait here.
 * `send(line, cb)` must call cb exactly once; `ready()` says whether the channel is
 * up (a channel that is down fails at once instead of waiting out the gap).
 */
export class ControlQueue {
    constructor({ send, ready, gapUs = CAPTURE_GAP_US }) {
        this._send = send;
        this._ready = ready;
        this._gapUs = gapUs;
        this._queue = [];
        this._busy = false;
        this._timer = 0;
        this._lastSent = -Infinity;
    }

    /**
     * Queue `line`. cb(path, err) runs once with the reply. `wanted()` is asked again
     * right before sending: when it says no, the request is never sent and cb gets
     * the error 'canceled'.
     */
    request(line, cb, wanted = () => true) {
        this._queue.push({ line, cb, wanted });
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
            const wait = this._lastSent + this._gapUs - GLib.get_monotonic_time();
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
            this._lastSent = GLib.get_monotonic_time();
            this._send(next.line, (path, err) => {
                this._busy = false;
                this._reply(next, path, err);
                this._pump();
            });
        }
    }

    _reply(entry, path, err) {
        try {
            entry.cb(path, err);
        } catch (e) {
            logError(e, 'the-shot: control reply handler failed');
        }
    }
}
