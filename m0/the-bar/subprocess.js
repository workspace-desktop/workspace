const PROBE_TIMEOUT_MS = 5000;
const UTF8_DECODER = new TextDecoder('utf-8', { fatal: false });

// Collects stdout chunks up to `max` bytes. push(chunk) returns false once the
// total passes `max`, drops what it held, and keeps refusing from then on.
export function boundedCollector(max) {
    let chunks = [];
    let total = 0;
    let over = false;
    return {
        push(chunk) {
            if (over) return false;
            total += chunk.length;
            if (total > max) {
                over = true;
                chunks = [];
                return false;
            }
            chunks.push(chunk);
            return true;
        },
        get total() {
            return total;
        },
        text() {
            if (over || chunks.length === 0) return '';
            if (chunks.length === 1) return UTF8_DECODER.decode(chunks[0]);
            const all = new Uint8Array(total);
            let at = 0;
            for (const c of chunks) {
                all.set(c, at);
                at += c.length;
            }
            return UTF8_DECODER.decode(all);
        },
    };
}

// Like spawn, for a command whose output size a PipeWire client controls (the
// mixer's stream listings). stdout is read in LISTING_CHUNK_BYTES chunks, and once
// it passes maxBytes the child is killed and onDone(false, '', true) runs, so the
// bar never holds more than maxBytes of it. Passing maxBytes === 0 silences stdout
// and waits for exit directly without opening a pipe or read buffer. A child still
// running after PROBE_TIMEOUT_MS is killed and onDone(false, '', false) runs.
// Otherwise onDone(ok, stdout, false). onDone runs at most once. stderr is
// discarded. A reload kills the child and cancels its timeout. Every path closes
// the stdout pipe, so a read leaves no file descriptor behind for GC.
const LISTING_CHUNK_BYTES = 64 * 1024;
export function spawnBounded(ctx, life, argv, maxBytes, onDone, { localeC = false } = {}) {
    const { Gio, GLib } = ctx;
    if (!life.boundedProcs) {
        life.boundedProcs = new Set();
        life.onCleanup(() => {
            for (const abort of life.boundedProcs) abort();
            life.boundedProcs.clear();
        });
    }
    const readOutput = maxBytes > 0;
    const flags = (readOutput ? Gio.SubprocessFlags.STDOUT_PIPE : Gio.SubprocessFlags.STDOUT_SILENCE)
        | Gio.SubprocessFlags.STDERR_SILENCE;
    let proc;
    try {
        if (localeC) {
            const launcher = new Gio.SubprocessLauncher({ flags });
            launcher.setenv('LC_ALL', 'C', true);
            proc = launcher.spawnv(argv);
        } else {
            proc = Gio.Subprocess.new(argv, flags);
        }
    } catch (e) {
        if (life.alive()) onDone(false, '', false);
        return;
    }
    let settled = false;
    let timer = 0;
    const kill = () => {
        try { proc.force_exit(); } catch (e) { /* already gone */ }
    };
    const clearTimer = () => {
        if (timer) {
            if (ctx.timeoutRemove) ctx.timeoutRemove(timer);
            timer = 0;
        }
    };
    const abort = () => {
        settled = true;
        clearTimer();
        kill();
    };
    life.boundedProcs.add(abort);
    const finish = (ok, out, tooBig) => {
        if (settled) return;
        settled = true;
        clearTimer();
        life.boundedProcs.delete(abort);
        if (life.alive()) onDone(ok, out, tooBig);
    };
    // A hung pactl must not hold the mixer's read open. Killing it ends its
    // stdout, so the pending read sees end of stream and closes the pipe.
    timer = ctx.timeoutAdd(PROBE_TIMEOUT_MS, () => {
        timer = 0;
        if (!settled) {
            kill();
            finish(false, '', false);
        }
        return GLib.SOURCE_REMOVE;
    });
    const waitExit = (sink) => {
        proc.wait_async(life.cancel, (p, r) => {
            let ok = false;
            try {
                p.wait_finish(r);
                ok = p.get_successful();
            } catch (e) {
                ok = false;
            }
            finish(ok, ok && sink ? sink.text() : '', false);
        });
    };
    if (!readOutput) {
        waitExit(null);
        return;
    }
    const stdout = proc.get_stdout_pipe();
    const sink = boundedCollector(maxBytes);
    const chunkBytes = Math.min(LISTING_CHUNK_BYTES, maxBytes + 1);
    // Only called from a read callback, when no read is pending: closing a
    // stream with a read in flight fails and leaves it open.
    const closeOut = () => {
        try { stdout.close(null); } catch (e) { /* already closed */ }
    };
    const stop = (tooBig) => {
        kill();
        closeOut();
        finish(false, '', tooBig);
    };
    const loop = () => stdout.read_bytes_async(chunkBytes, GLib.PRIORITY_DEFAULT, life.cancel, (s, res) => {
        let bytes;
        try {
            bytes = s.read_bytes_finish(res);
        } catch (e) {
            stop(false);
            return;
        }
        if (!life.alive() || settled) {
            // A reload killed the child, or the timeout already answered.
            kill();
            closeOut();
            clearTimer();
            life.boundedProcs.delete(abort);
            return;
        }
        if (bytes.get_size() > 0) {
            if (sink.push(bytes.toArray())) loop();
            else stop(true);
            return;
        }
        // End of stream: the exit status says whether the listing is whole.
        closeOut();
        waitExit(sink);
    });
    loop();
}

// lineChild reads a child's stdout this many bytes at a time, and drops any line
// longer than MAX_LINE_BYTES. The lines the bar acts on (pactl subscribe events,
// pw-mon headers, ids and types) are under 100 bytes.
const READ_CHUNK_BYTES = 8192;
export const MAX_LINE_BYTES = 4096;

// Returns a feeder for raw byte chunks that calls onLine(Uint8Array) for each
// complete line, without its newline. A line longer than maxLen is dropped, along
// with everything up to its newline, so at most maxLen bytes are ever buffered.
export function lineSplitter(maxLen, onLine) {
    let parts = [];
    let size = 0;
    let skipping = false;
    return (chunk) => {
        let start = 0;
        while (start < chunk.length) {
            const nl = chunk.indexOf(0x0a, start);
            const end = nl === -1 ? chunk.length : nl;
            if (!skipping) {
                if (size + end - start > maxLen) {
                    skipping = true;
                    parts = [];
                    size = 0;
                } else if (end > start) {
                    // A copy, because the caller may reuse the chunk's memory.
                    parts.push(chunk.slice(start, end));
                    size += end - start;
                }
            }
            if (nl === -1) return;
            if (!skipping) {
                const line = new Uint8Array(size);
                let at = 0;
                for (const part of parts) {
                    line.set(part, at);
                    at += part.length;
                }
                onLine(line);
            }
            parts = [];
            size = 0;
            skipping = false;
            start = nl + 1;
        }
    };
}

// A long-lived child whose stdout is read line by line (`pactl subscribe`, `pw-mon`).
// When it exits it is started again after a delay that doubles from 5 s up to 5 min,
// so a PipeWire restart does not leave the bar deaf for the rest of the session. The
// delay resets once a child has lived for a minute. A program that is not on PATH is
// never started. A reload kills the child. Lines are decoded without failing on bad
// UTF-8. pw-mon prints property strings that any PipeWire client can set, and a
// strict decode would end the stream on every restart. For the same reason a line
// longer than MAX_LINE_BYTES is dropped unread (see lineSplitter), and stdout is read
// in chunks at idle priority, so a client that sets a huge property can neither grow
// the bar's memory nor hold off its redraws. `onStart(restarted)` runs each time a
// child starts; returns false when the program is missing.
export function lineChild(ctx, life, argv, { onStart = null, onStop = null, onLine, localeC = false }) {
    const { Gio, GLib } = ctx;
    let have = false;
    try {
        have = !!GLib.find_program_in_path(argv[0]);
    } catch (e) {
        have = false;
    }
    if (!have) return false;
    let proc = null;
    let retryId = 0;
    let delay = 5;
    let starts = 0;
    life.onCleanup(() => {
        if (retryId) {
            GLib.source_remove(retryId);
            retryId = 0;
        }
        if (proc) {
            try { proc.force_exit(); } catch (e) { /* already gone */ }
            proc = null;
        }
    });
    const decoder = UTF8_DECODER;
    const scheduleRetry = () => {
        if (!life.alive() || retryId) return;
        retryId = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, delay, () => {
            retryId = 0;
            start();
            return GLib.SOURCE_REMOVE;
        });
        delay = Math.min(300, delay * 2);
    };
    const start = () => {
        if (!life.alive()) return;
        let p;
        try {
            const flags = Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE;
            if (localeC) {
                const launcher = new Gio.SubprocessLauncher({ flags });
                launcher.setenv('LC_ALL', 'C', true);
                p = launcher.spawnv(argv);
            } else {
                p = Gio.Subprocess.new(argv, flags);
            }
        } catch (e) {
            scheduleRetry();
            return;
        }
        proc = p;
        const startedAt = GLib.get_monotonic_time();
        try {
            onStart?.(starts++ > 0);
        } catch (e) {
            ctx.logError(e, `${argv[0]}: start handler threw`);
        }
        const stdout = p.get_stdout_pipe();
        const feed = lineSplitter(MAX_LINE_BYTES, (bytes) => {
            try {
                onLine(decoder.decode(bytes));
            } catch (e) {
                ctx.logError(e, `${argv[0]}: line handler threw`);
            }
        });
        const loop = () => stdout.read_bytes_async(READ_CHUNK_BYTES, GLib.PRIORITY_DEFAULT_IDLE, life.cancel, (s, res) => {
            let chunk = null;
            try {
                const bytes = s.read_bytes_finish(res);
                chunk = bytes && bytes.get_size() > 0 ? bytes.toArray() : null;
            } catch (e) {
                chunk = null;
            }
            if (chunk === null || !life.alive()) {
                // End of stream or a read error means the child is gone or going.
                try { p.force_exit(); } catch (e) { /* already gone */ }
                try { stdout.close(null); } catch (e) { /* already closed */ }
                if (proc === p) proc = null;
                if (!life.alive()) return;
                try {
                    onStop?.();
                } catch (e) {
                    ctx.logError(e, `${argv[0]}: stop handler threw`);
                }
                if (GLib.get_monotonic_time() - startedAt > 60 * 1e6) delay = 5;
                scheduleRetry();
                return;
            }
            feed(chunk);
            loop();
        });
        loop();
    };
    start();
    return true;
}

// A trailing debounce backed by a RAW GLib timer: kept OUT of the host's tracked-timeout
// Set (which isn't pruned on one-shot completion, so routing self-removing timers through
// ctx.timeoutAdd would leave stale ids + GLib-CRITICAL noise at dispose). Frees a pending
// timer on reload and no-ops once disposed.
export function debouncer(ctx, life, delay) {
    let id = 0;
    life.onCleanup(() => {
        if (id) {
            ctx.GLib.source_remove(id);
            id = 0;
        }
    });
    return (fn) => {
        if (id) ctx.GLib.source_remove(id);
        id = ctx.GLib.timeout_add(ctx.GLib.PRIORITY_DEFAULT, delay, () => {
            id = 0;
            if (life.alive()) {
                try {
                    fn();
                } catch (e) {
                    ctx.logError(e, 'debounced action threw');
                }
            }
            return ctx.GLib.SOURCE_REMOVE;
        });
    };
}

// Like debouncer, but the first call of a burst arms the timer and later calls
// leave it alone, so fn runs `delay` ms after the burst starts however long the
// burst goes on, and never sooner than `minGap` ms after the previous run. For
// triggers an app controls. A PipeWire client creating and destroying nodes faster
// than a debounce delay would otherwise hold the privacy probe off for as long as
// it liked, and without the gap a client that never stops could make the bar fork
// a probe every `delay` ms.
export function throttler(ctx, life, delay, minGap = 0) {
    let id = 0;
    let lastRun = -Infinity;
    life.onCleanup(() => {
        if (id) {
            ctx.GLib.source_remove(id);
            id = 0;
        }
    });
    return (fn) => {
        if (id) return;
        const now = ctx.GLib.get_monotonic_time() / 1000;
        const wait = Math.max(delay, Math.ceil(lastRun + minGap - now));
        id = ctx.GLib.timeout_add(ctx.GLib.PRIORITY_DEFAULT, wait, () => {
            id = 0;
            lastRun = ctx.GLib.get_monotonic_time() / 1000;
            if (life.alive()) {
                try {
                    fn();
                } catch (e) {
                    ctx.logError(e, 'throttled action threw');
                }
            }
            return ctx.GLib.SOURCE_REMOVE;
        });
    };
}

/** True when a D-Bus call failed because the peer closed or disconnected (expected on Quit). */
export function isClosedError(ctx, err) {
    try {
        return (
            err instanceof ctx.GLib.Error &&
            (err.matches(ctx.Gio.IOErrorEnum, ctx.Gio.IOErrorEnum.CLOSED) ||
                err.matches(ctx.Gio.DBusError, ctx.Gio.DBusError.DISCONNECTED))
        );
    } catch (e) {
        return false;
    }
}
