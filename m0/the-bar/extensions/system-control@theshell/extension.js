// System Control — a GNOME-quick-settings-style panel in one bar button.
//
// enable() returns a single Gtk.MenuButton whose popover holds a set of SECTIONS:
// header (settings placeholder + shutdown), brightness (internal via logind/sysfs +
// external monitors via ddcutil), volume (PipeWire/pactl), network (NetworkManager),
// and media (MPRIS players). Every section is OPTIONAL and self-probing: it starts
// hidden and reveals itself only once its subsystem answers, so a machine without
// e.g. a backlight, ddcutil, PipeWire, NetworkManager, or any media player simply
// shows fewer rows — never a dead control and never a blank panel.
//
// Reliability: nothing blocks the GTK main loop — every external call is async
// (Gio.Subprocess.communicate_utf8_async / Gio.DBus async / *_async file I/O). A
// per-instance `life` (a disposed flag + a shared Gio.Cancellable, both armed at
// enable() time) gates every deferred callback, so an async probe that resolves AFTER
// a hot-reload does nothing and acquires nothing — no orphaned pactl-subscribe child,
// no post-dispose widget mutation. Churny per-player MPRIS handlers are connected
// directly and disconnected when the player leaves. A throwing section builder is
// caught and dropped so one broken subsystem can't blank the panel.

const PANEL_WIDTH = 360;

// --- small async helpers --------------------------------------------------------

// A probe that has not answered in this long is hung (nmcli waiting on a wedged
// NetworkManager, bluetoothctl on a dead adapter): killed, so the next tick's
// spawn does not stack another one behind it.
const PROBE_TIMEOUT_MS = 5000;

// The indicator status probes go through here (see spawn's `probe`).
const probeSpawn = (ctx, life, argv, onDone) => spawn(ctx, life, argv, onDone, { probe: true });

// A status read that fails (a non-zero exit, a probe killed at PROBE_TIMEOUT_MS, a
// D-Bus error) is not an answer. The event sources that replaced the old poll do
// not fire again for a state that has not changed, so a failure taken as "nothing
// in use" would stay on screen. The read runs again after each of these delays.
const PROBE_RETRY_MS = [1000, 2000, 4000, 8000];

// Runs `again` after the delay for `attempt` (0 for the first retry) and returns
// true, or returns false once every retry is used up.
function retryLater(ctx, life, attempt, again) {
    if (attempt >= PROBE_RETRY_MS.length) return false;
    ctx.timeoutAdd(PROBE_RETRY_MS[attempt], () => {
        if (life.alive()) again();
        return ctx.GLib.SOURCE_REMOVE;
    });
    return true;
}

// Spawn argv, capture stdout, call back (ok, stdout). Never throws to the caller, never
// blocks. `life` gates the completion (a cancelled/disposed instance is a no-op) and its
// Cancellable aborts the in-flight op on reload. Returns the Subprocess (or null).
//
// `{ probe: true }` is for the indicator status commands, and ONLY those. When they
// ran on a 10 s poll, every tick spawned every probe whether or not the previous one
// had returned, so a hung nmcli accumulated a child per tick; and a reload cancelled
// the read but never the child. A probe that is still running is not spawned again. The new
// caller's callback is queued on the running one, so its generation still gets
// the answer. A probe past PROBE_TIMEOUT_MS is killed, and a reload kills every
// probe still running. A user action (`nmcli connection up`, `bluetoothctl
// connect`, `ddcutil setvcp`) legitimately takes longer than that and is never
// coalesced or killed.
function spawn(ctx, life, argv, onDone, { probe = false } = {}) {
    if (!life.inflight) {
        life.inflight = new Map(); // command line -> { proc, callbacks }
        life.onCleanup(() => {
            for (const { proc } of life.inflight.values()) {
                try { proc.force_exit(); } catch (e) { /* already gone */ }
            }
            life.inflight.clear();
        });
    }
    const key = probe ? argv.join('\0') : null;
    if (key !== null && life.inflight.has(key)) {
        // Still running: share its result rather than start another.
        if (onDone) life.inflight.get(key).callbacks.push(onDone);
        return life.inflight.get(key).proc;
    }
    let proc;
    try {
        proc = ctx.Gio.Subprocess.new(
            argv,
            ctx.Gio.SubprocessFlags.STDOUT_PIPE | ctx.Gio.SubprocessFlags.STDERR_SILENCE
        );
    } catch (e) {
        if (onDone && life.alive()) onDone(false, '');
        return null;
    }
    const entry = { proc, callbacks: onDone ? [onDone] : [] };
    if (key !== null) {
        life.inflight.set(key, entry);
        ctx.timeoutAdd(PROBE_TIMEOUT_MS, () => {
            if (life.inflight.get(key) === entry) {
                try { proc.force_exit(); } catch (e) { /* already gone */ }
                // Free the slot here as well: the next tick must be able to probe
                // again even if the read of the killed child never completes.
                life.inflight.delete(key);
            }
            return ctx.GLib.SOURCE_REMOVE;
        });
    }
    proc.communicate_utf8_async(null, life.cancel, (p, res) => {
        if (key !== null && life.inflight.get(key) === entry) life.inflight.delete(key);
        if (!life.alive()) return;
        let ok = false;
        let out = '';
        try {
            [, out] = p.communicate_utf8_finish(res);
            ok = p.get_exit_status() === 0;
        } catch (e) {
            ok = false;
        }
        for (const cb of entry.callbacks) cb(ok, out || '');
    });
    return proc;
}

// Is `exe` on PATH? (gates optional CLI backends like bluetoothctl.) The lookup runs in
// this process. It only stats the PATH directories, so it forks nothing and every bar
// can afford it at enable time.
function hasExe(ctx, life, exe, cb) {
    let found = false;
    try {
        found = !!ctx.GLib.find_program_in_path(exe);
    } catch (e) {
        found = false;
    }
    if (life.alive()) cb(found);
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
function lineChild(ctx, life, argv, { onStart = null, onLine }) {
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
    const decoder = new TextDecoder('utf-8', { fatal: false });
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
            p = Gio.Subprocess.new(argv, Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE);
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
            if (!life.alive()) return;
            let chunk = null;
            try {
                const bytes = s.read_bytes_finish(res);
                chunk = bytes && bytes.get_size() > 0 ? bytes.toArray() : null;
            } catch (e) {
                chunk = null;
            }
            if (chunk === null) {
                // End of stream or a read error means the child is gone or going.
                try { p.force_exit(); } catch (e) { /* already gone */ }
                if (proc === p) proc = null;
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

// Every mode string Workspaces1.SetLayout accepts that tiles something, as the
// core's LayoutKind::from_mode spells them (m0/the-core/src/layout/mod.rs). The
// Tiling pill sends `layout.tilingMode` from config.json, and a hand-edited value
// outside this list would only get an InvalidArgs error back, so it falls back to
// 'mixed' instead.
export const TILING_MODES = [
    'tiled', 'bsp', 'mixed', 'mixed-bsp', 'mixed-rows', 'mixed-row', 'rows', 'row',
    'monocle', 'stack', 'spiral', 'dwindle', 'smeary', 'smeary-horizontal',
    'smeary-vertical', 'rio',
];

// The mode the Tiling pill turns on is config's `layout.tilingMode` when the core
// accepts it, else 'mixed' (the Settings default).
export function tilingModeFrom(configured) {
    if (typeof configured !== 'string') return 'mixed';
    const m = configured.toLowerCase();
    return TILING_MODES.includes(m) ? m : 'mixed';
}

// The display numbers in `ddcutil detect --brief` output.
export function parseDdcDisplays(out) {
    const displays = [];
    for (const m of String(out).matchAll(/^Display\s+(\d+)/gm)) {
        const n = parseInt(m[1], 10);
        if (Number.isFinite(n) && n > 0 && n < 100 && !displays.includes(n)) displays.push(n);
    }
    return displays;
}

// pw-mon (run with -o -a) prints one block per PipeWire registry event: a header
// line ("added:", "changed:" or "removed:"), then "\tid: N", and for added objects
// "\ttype: PipeWire:Interface:<Kind> (version V)". A "removed:" block carries only
// the id. Returns a line feeder that answers true when a node was added or a known
// node was removed. Only nodes count, because every pw-cli or wpctl run adds and
// removes a Client object, so reacting to those would make the privacy probe
// trigger itself. Past PW_MAX_NODES an added node still triggers but is not stored,
// so its removal does not. A removal of an unknown id cannot trigger instead,
// because a "removed:" block carries no type, and every pw-cli run ends with one
// for its own client, so the probe would trigger itself forever. Opening the panel re-reads privacy anyway.
const PW_MAX_NODES = 8192;
export function pwMonNodeEvents() {
    const nodes = new Set();
    let kind = null; // header of the block being read, until its id/type is seen
    let id = null;
    return (line) => {
        const head = /^(added|changed|removed):$/.exec(line);
        if (head) {
            kind = head[1];
            id = null;
            return false;
        }
        if (kind === null) return false;
        if (id === null) {
            const m = /^\tid: (\d+)$/.exec(line);
            if (!m) return false;
            id = m[1];
            if (kind === 'removed') {
                kind = null;
                return nodes.delete(id);
            }
            return false;
        }
        if (/^\ttype: /.test(line)) {
            const isNode = /^\ttype: PipeWire:Interface:Node[ (]/.test(line) || line === '\ttype: PipeWire:Interface:Node';
            const added = kind === 'added';
            kind = null;
            if (!isNode || !added) return false;
            if (nodes.size < PW_MAX_NODES) nodes.add(id);
            return true;
        }
        return false;
    };
}

// What life.onAudioEvent listeners get when `pactl subscribe` starts again after
// it exited, and every AUDIO_POLL_S when there is no pactl to subscribe to.
// Anything could have changed in between, so re-read everything.
const AUDIO_RESTART = '\0restart';
const AUDIO_POLL_S = 10;

// `ddcutil detect` walks every I2C bus and takes seconds. Each bar ran it at enable,
// so three screens meant three probes of the same buses at login. Now the first bar
// that needs the answer takes a lock file in $XDG_RUNTIME_DIR/theshell, probes, and
// writes the output to a cache file. Other bars wait for the lock to go away and read
// the cache, which stays valid for DDC_CACHE_S. A detect still running after
// DDC_DETECT_MAX_S is killed, so a lock older than DDC_LOCK_STALE_S belongs to a bar
// that died mid-probe and is taken over. A waiting bar checks once a second for
// longer than that, so it either reads the cache or takes the lock over itself, and
// never gives up on a probe that is still running. Only a successful probe
// is cached, so a transient I2C failure is not handed to every other bar. `cb` gets
// the display numbers (an empty list when ddcutil ran and found none), or null when
// there is no answer. That happens when the probe failed, or when this bar gave up
// waiting for another bar's probe. The caller then tries again on the next panel open.
const DDC_CACHE_S = 300;
const DDC_DETECT_MAX_S = 120;
const DDC_LOCK_STALE_S = DDC_DETECT_MAX_S + 30;
const DDC_WAIT_TRIES = DDC_LOCK_STALE_S + 10; // one second apart

function ddcDetect(ctx, life, cb) {
    const { Gio, GLib } = ctx;
    const probe = (done) => {
        let finished = false;
        const proc = spawn(ctx, life, ['ddcutil', 'detect', '--brief'], (ok, out) => {
            finished = true;
            done(ok, ok ? out : '');
        });
        if (!proc) return;
        ctx.timeoutAddSeconds(DDC_DETECT_MAX_S, () => {
            // Killed, the probe answers as failed and the lock is released.
            if (!finished) {
                try { proc.force_exit(); } catch (e) { /* already gone */ }
            }
            return GLib.SOURCE_REMOVE;
        });
    };
    let dir = null;
    try {
        dir = GLib.build_filenamev([GLib.get_user_runtime_dir(), 'theshell']);
        if (GLib.mkdir_with_parents(dir, 0o700) !== 0) dir = null;
    } catch (e) {
        dir = null;
    }
    const answer = (ok, text) => cb(ok ? parseDdcDisplays(text) : null);
    if (!dir) {
        probe(answer);
        return;
    }
    const cache = Gio.File.new_for_path(GLib.build_filenamev([dir, 'ddcutil-detect.txt']));
    const lock = Gio.File.new_for_path(GLib.build_filenamev([dir, 'ddcutil-detect.lock']));
    // The lock holds a token unique to this attempt. A bar whose probe hung past
    // DDC_LOCK_STALE_S may have had its lock taken over, and must not delete the
    // lock of the bar that took it over when its own probe finally returns.
    const token = `${GLib.get_real_time()}-${GLib.random_int()}`;
    let held = false;
    // Whether the lock file still holds this attempt's token. A read of a few bytes
    // in the user's runtime dir (tmpfs), so it does not block.
    const owned = () => {
        try {
            const [ok, bytes] = GLib.file_get_contents(lock.get_path());
            return ok && new TextDecoder().decode(bytes) === token;
        } catch (e) {
            return false;
        }
    };
    const release = () => {
        if (!held) return;
        held = false;
        if (owned()) {
            try { lock.delete(null); } catch (e) { /* already gone */ }
        }
    };
    life.onCleanup(release);

    // Seconds since `file` was modified; Infinity when it is missing.
    const ageOf = (file, done) => file.query_info_async('time::modified', Gio.FileQueryInfoFlags.NONE,
        GLib.PRIORITY_DEFAULT, life.cancel, (f, res) => {
            if (!life.alive()) return;
            let age = Infinity;
            try {
                const mtime = f.query_info_finish(res).get_modification_date_time();
                if (mtime) age = GLib.get_real_time() / 1e6 - mtime.to_unix();
            } catch (e) { /* missing */ }
            done(age);
        });
    const fresh = (age) => age > -60 && age < DDC_CACHE_S; // a little clock skew is fine

    const readCache = (done) => cache.load_contents_async(life.cancel, (f, res) => {
        if (!life.alive()) return;
        try {
            const [ok, bytes] = f.load_contents_finish(res);
            done(ok ? new TextDecoder().decode(bytes) : null);
        } catch (e) {
            done(null);
        }
    });

    const probeAndShare = () => probe((ok, text) => {
        if (!ok) {
            release(); // a waiting bar takes the lock and probes for itself
            cb(null);
            return;
        }
        // A probe that outlived DDC_LOCK_STALE_S may have lost the lock to another
        // bar, whose newer answer must not be overwritten. Share only while the lock
        // is still ours. The write goes to a temporary file that is renamed over the
        // cache, so a reader never sees half of it.
        if (owned()) {
            const bytes = new GLib.Bytes(new TextEncoder().encode(text));
            cache.replace_contents_bytes_async(bytes, null, false, Gio.FileCreateFlags.PRIVATE, null, (f, res) => {
                try { f.replace_contents_finish(res); } catch (e) { /* the next bar probes itself */ }
                release();
            });
        } else {
            held = false; // the lock belongs to the bar that took it over
        }
        cb(parseDdcDisplays(text));
    });

    const attempt = (tries) => ageOf(cache, (age) => {
        if (fresh(age)) {
            readCache((text) => {
                if (text !== null) cb(parseDdcDisplays(text));
                else takeLock(tries);
            });
            return;
        }
        takeLock(tries);
    });

    const takeLock = (tries) => lock.create_async(Gio.FileCreateFlags.PRIVATE, GLib.PRIORITY_DEFAULT,
        life.cancel, (f, res) => {
            if (!life.alive()) return;
            let stream = null;
            try {
                stream = f.create_finish(res);
            } catch (e) {
                if (!(e instanceof GLib.Error) || !e.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.EXISTS)) {
                    probe(answer); // no lock possible: probe unshared
                    return;
                }
                if (tries <= 0) {
                    cb(null); // another bar's probe outlasted the wait: retry on a later open
                    return;
                }
                ageOf(lock, (lockAge) => {
                    // A lock dated far in the future (the clock was set back) would
                    // otherwise never go stale.
                    if (lockAge !== Infinity && (lockAge > DDC_LOCK_STALE_S || lockAge < -60)) {
                        try { lock.delete(null); } catch (e2) { /* someone else took it over */ }
                        attempt(tries - 1);
                        return;
                    }
                    ctx.timeoutAdd(1000, () => {
                        if (life.alive()) attempt(tries - 1);
                        return GLib.SOURCE_REMOVE;
                    });
                });
                return;
            }
            held = true;
            try {
                stream.write_all(new TextEncoder().encode(token), null);
                stream.close(null);
            } catch (e) { /* an empty lock still excludes; release() then leaves it to go stale */ }
            probeAndShare();
        });

    attempt(DDC_WAIT_TRIES);
}

// The bar's network icon from NetworkManager's active connections, each
// { type, state } as Connection.Active reports them. State 2 is ACTIVATED.
// Wi-Fi wins over wired, as the nmcli version had it.
export function netKind(conns) {
    const up = (t) => conns.some((c) => c && c.type === t && c.state === 2);
    if (up('802-11-wireless')) return 'wifi';
    if (up('802-3-ethernet')) return 'wired';
    return 'offline';
}

// A trailing debounce backed by a RAW GLib timer: kept OUT of the host's tracked-timeout
// Set (which isn't pruned on one-shot completion, so routing self-removing timers through
// ctx.timeoutAdd would leave stale ids + GLib-CRITICAL noise at dispose). Frees a pending
// timer on reload and no-ops once disposed.
function debouncer(ctx, life, delay) {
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
function throttler(ctx, life, delay, minGap = 0) {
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

function sliderRow(ctx, iconName) {
    const { Gtk } = ctx;
    const row = new Gtk.Box({ spacing: 8 });
    const icon = new Gtk.Image({ icon_name: iconName });
    const scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0, 100, 1);
    scale.set_hexpand(true);
    scale.set_draw_value(false);
    row.append(icon);
    row.append(scale);
    return { row, scale, icon };
}

function sectionHeading(ctx, text) {
    const l = new ctx.Gtk.Label({ label: text, xalign: 0 });
    l.add_css_class('dim-label');
    return l;
}

function section(ctx) {
    return new ctx.Gtk.Box({ orientation: ctx.Gtk.Orientation.VERTICAL, spacing: 6, visible: false });
}

// --- header: title + settings placeholder + shutdown ----------------------------

function buildHeader(ctx, life) {
    const { Gtk } = ctx;
    const row = new Gtk.Box({ spacing: 6 });
    const title = new Gtk.Label({ label: 'System', xalign: 0, hexpand: true });
    title.add_css_class('heading');
    row.append(title);

    // Settings — opens the-settings (unique GApplication: a plain spawn shows or
    // raises the resident instance). The wrapper script resolves via THESHELL_ROOT
    // (the supervisor exports it) with an in-tree fallback.
    const settingsBtn = new Gtk.Button({ icon_name: 'emblem-system-symbolic', has_frame: false });
    settingsBtn.add_css_class('qs-round');
    settingsBtn.set_tooltip_text('Settings');
    settingsBtn.update_property([Gtk.AccessibleProperty.LABEL], ['Settings']);
    settingsBtn.connect('clicked', () => {
        const { Gio, GLib } = ctx;
        life.close(); // out of the way of the window it opens
        try {
            const root = GLib.getenv('THESHELL_ROOT');
            const selfDir = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
            const script = root
                ? GLib.build_filenamev([root, 'the-settings', 'run-settings.sh'])
                : GLib.build_filenamev([selfDir, '..', '..', '..', 'the-settings', 'run-settings.sh']);
            const launcher = Gio.SubprocessLauncher.new(Gio.SubprocessFlags.NONE);
            const env = GLib.get_environ().filter((v) => !v.startsWith('CORE_WAYLAND_DISPLAY='));
            env.push(`CORE_WAYLAND_DISPLAY=${GLib.getenv('WAYLAND_DISPLAY') || 'wayland-1'}`);
            launcher.set_environ(env);
            launcher.spawnv(['setsid', script]);
        } catch (err) {
            ctx.logError(err, '[system-control] could not launch Settings');
        }
    });
    row.append(settingsBtn);

    const shot = new Gtk.Button({ icon_name: 'camera-photo-symbolic', has_frame: false });
    shot.add_css_class('qs-round');
    shot.set_tooltip_text('Screenshot');
    shot.update_property([Gtk.AccessibleProperty.LABEL], ['Screenshot']);
    shot.connect('clicked', () => {
        // Close FIRST and wait for the unmap: the tool freezes the frame at open,
        // and a still-fading popover would be in the frozen shot (user report).
        life.closeThen(() => fireShot(ctx));
    });
    const fireShot = (ctx) => {
        // Ask the Core to open the-shot — the Core must spawn it so it inherits the
        // private control fd captures flow over. Spawning run-shot.sh ourselves would
        // give the-shot no control channel (and no way to capture).
        ctx.Gio.DBus.session.call(
            'org.theshell.Core',
            '/org/theshell/Core',
            'org.theshell.Core1',
            'OpenScreenshotUI',
            null,
            null,
            ctx.Gio.DBusCallFlags.NONE,
            -1,
            null,
            (conn, res) => {
                try {
                    conn.call_finish(res);
                } catch (err) {
                    ctx.logError(err, 'system-control: could not open the screenshot UI');
                }
            }
        );
    };
    row.append(shot);


    // Power menu — Exit Workspace (Core1.Quit) plus real power actions through logind
    // (Suspend / Reboot / Power Off). Destructive entries confirm on the FULL-SCREEN
    // secure system modal (Core1.Confirm → the-prompt, un-spoofable + input-isolated),
    // never an inline popover. Suspend needs no confirm (it's fully recoverable).
    const power = new Gtk.Button({ icon_name: 'system-shutdown-symbolic', has_frame: false });
    power.add_css_class('qs-round');
    power.set_tooltip_text('Power');
    power.update_property([Gtk.AccessibleProperty.LABEL], ['Power']);
    const menu = new Gtk.Popover();
    menu.add_css_class('theshell-menu');
    menu.set_parent(power);
    const mbox = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 8,
        margin_top: 10,
        margin_bottom: 10,
        margin_start: 10,
        margin_end: 10,
    });
    {
        // GNOME's submenu header: a circular icon badge + a bold title.
        const head = new Gtk.Box({ spacing: 12 });
        head.add_css_class('qs-power-head');
        const badge = new Gtk.Image({ icon_name: 'system-shutdown-symbolic', pixel_size: 16 });
        badge.add_css_class('qs-power-badge');
        head.append(badge);
        const title = new Gtk.Label({ label: 'Power Off', xalign: 0 });
        title.add_css_class('qs-power-title');
        head.append(title);
        mbox.append(head);
    }

    const run = (action) => {
        if (action === 'exit') {
            try {
                // ctx.core is the org.theshell.Core1 proxy; Quit stops the compositor, which the
                // supervisor treats as "end the session" (exit code 42), not a crash to respawn.
                ctx.core.QuitRemote((_r, err) => {
                    // The Core exits the instant it processes Quit, so the method reply can race the
                    // socket close — an expected "connection closed" here means shutdown SUCCEEDED,
                    // not a failure. Only log something unexpected.
                    if (err && !isClosedError(ctx, err)) ctx.logError(err, 'Core1.Quit failed');
                });
            } catch (e) {
                ctx.logError(e, 'Core1.Quit threw');
            }
        } else {
            // logind Suspend/Reboot/PowerOff: (b interactive) — true lets polkit decide;
            // our session's polkit agent answers any prompt on the secure modal.
            ctx.Gio.DBus.system.call(
                'org.freedesktop.login1',
                '/org/freedesktop/login1',
                'org.freedesktop.login1.Manager',
                action,
                new ctx.GLib.Variant('(b)', [true]),
                null,
                ctx.Gio.DBusCallFlags.NONE,
                -1,
                null,
                (conn, res) => {
                    try {
                        conn.call_finish(res);
                    } catch (err) {
                        ctx.logError(err, `system-control: logind ${action} failed`);
                    }
                }
            );
        }
    };

    const addAction = (label, action, destructive, body) => {
        const btn = new Gtk.Button({ label });
        btn.add_css_class('flat');
        btn.add_css_class('qs-power-row');
        btn.get_child().set_halign(Gtk.Align.START);
        ctx.connect(btn, 'clicked', () => {
            menu.popdown();
            if (!destructive) {
                run(action);
                return;
            }
            // Confirm on the secure modal. The call blocks until the user decides; an
            // error or anything but 'confirm' means do nothing (fail closed).
            try {
                ctx.core.ConfirmRemote(label, body, (decision, err) => {
                    if (err) {
                        if (!isClosedError(ctx, err))
                            ctx.logError(err, `system-control: Confirm(${label}) failed`);
                        return;
                    }
                    const choice = Array.isArray(decision) ? decision[0] : decision;
                    if (choice === 'confirm') run(action);
                });
            } catch (e) {
                ctx.logError(e, `system-control: Confirm(${label}) threw`);
            }
        });
        mbox.append(btn);
    };
    addAction('Suspend', 'Suspend', false, '');
    addAction('Restart…', 'Reboot', true, 'Restart the computer.');
    addAction('Power Off…', 'PowerOff', true, 'Shut the computer down.');
    mbox.append(new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL }));
    addAction('Log Out…', 'exit', true, 'Log out of the Workspace session and return to the login screen.');

    menu.set_child(mbox);
    ctx.connect(power, 'clicked', () => menu.popup());
    life.onCleanup(() => menu.unparent());
    row.append(power);

    return row; // always visible
}

// A D-Bus/IO "the peer went away" error — expected when the Core exits mid-reply, so it means
// shutdown SUCCEEDED. NOT NO_REPLY: that only fires after the 25s call timeout, i.e. the Core got
// Quit but hung — a real failure we must still surface, not swallow.
function isClosedError(ctx, err) {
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

// --- volume: PipeWire via pactl -------------------------------------------------

function buildVolume(ctx, life) {
    const { Gtk, GLib } = ctx;
    const SINK = '@DEFAULT_SINK@';
    const SOURCE = '@DEFAULT_SOURCE@';
    const box = section(ctx);
    box.append(sectionHeading(ctx, 'Volume'));

    // One `wpctl status` section → [{id, name, isDefault}] (same parse as the
    // settings Sound page: any OTHER section header terminates ours).
    const parseDevices = (stdout, sectionName) => {
        const devices = [];
        let inside = false;
        for (const line of String(stdout).split('\n')) {
            const header = line.match(/^ [├└]─ (\w+):/);
            if (header) {
                inside = header[1] === sectionName.replace(':', '');
                continue;
            }
            if (!inside) continue;
            const m = line.match(/^ [│ ]\s+(\*)?\s*(\d+)\.\s+(.+?)\s*\[vol:/);
            if (m) devices.push({ id: m[2], name: m[3].trim(), isDefault: !!m[1] });
        }
        return devices;
    };

    // A volume ROW with a chevron flyout listing that direction's devices —
    // GNOME's QS anatomy: slider for level, chevron to move the default.
    const audioRow = (iconName, mutedIcon, dir) => {
        const { row, scale, icon } = sliderRow(ctx, iconName);
        const chev = new Gtk.ToggleButton({ icon_name: 'go-next-symbolic' });
        chev.add_css_class('qs-flat-chev'); // plain arrow on the popover background —
        // the split-pill half-capsule belongs to the toggle grid, not sliders.
        row.append(chev);
        const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        const rev = new Gtk.Revealer({
            transition_type: Gtk.RevealerTransitionType.SLIDE_DOWN,
            transition_duration: 160,
        });
        const pad = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        pad.add_css_class('qs-sub');
        pad.append(list);
        rev.set_child(pad);
        ctx.connect(chev, 'toggled', () => {
            rev.set_reveal_child(chev.get_active());
            chev.set_icon_name(chev.get_active() ? 'pan-down-symbolic' : 'go-next-symbolic');
            if (chev.get_active()) refreshDevices();
        });

        const wpSection = dir === 'sink' ? 'Sinks' : 'Sources';
        const refreshDevices = () => spawn(ctx, life, ['wpctl', 'status'], (ok, out) => {
            if (!ok || !life.alive()) return;
            const devices = parseDevices(out, wpSection);
            for (let c = list.get_first_child(); c; c = list.get_first_child()) list.remove(c);
            for (const d of devices) {
                const b = new Gtk.Button();
                b.add_css_class('flat');
                b.add_css_class('qs-sub-row');
                const hb = new Gtk.Box({ spacing: 8 });
                hb.append(new Gtk.Label({ label: d.name, xalign: 0, hexpand: true, ellipsize: 3, max_width_chars: 28 }));
                if (d.isDefault) hb.append(new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 14 }));
                b.set_child(hb);
                ctx.connect(b, 'clicked', () => {
                    spawn(ctx, life, ['wpctl', 'set-default', d.id], () => refreshDevices());
                });
                list.append(b);
            }
        });

        const getV = dir === 'sink' ? 'get-sink-volume' : 'get-source-volume';
        const setV = dir === 'sink' ? 'set-sink-volume' : 'set-source-volume';
        const getM = dir === 'sink' ? 'get-sink-mute' : 'get-source-mute';
        const target = dir === 'sink' ? SINK : SOURCE;
        let uiUpdating = false;
        const write = debouncer(ctx, life, 60);
        const refresh = () => {
            spawn(ctx, life, ['pactl', getV, target], (ok, out) => {
                if (ok) {
                    const m = out.match(/(\d+)%/); // integer % is locale-safe (dB uses a comma)
                    if (m) {
                        uiUpdating = true;
                        scale.set_value(Math.min(100, parseInt(m[1], 10)));
                        uiUpdating = false;
                    }
                    row.set_visible(true);
                } else if (dir === 'source') {
                    row.set_visible(false); // no microphone at all → no dead slider
                    rev.set_reveal_child(false);
                    rev.set_visible(false); // a lingering open flyout would orphan (bot)
                }
                spawn(ctx, life, ['pactl', getM, target], (ok2, out2) => {
                    if (ok2) {
                        const muted = /:\s*yes/i.test(out2);
                        scale.set_opacity(muted ? 0.5 : 1.0);
                        icon.set_from_icon_name(muted ? mutedIcon : iconName);
                    }
                });
            });
        };
        ctx.connect(scale, 'value-changed', () => {
            if (uiUpdating) return;
            const v = Math.round(scale.get_value());
            write(() => spawn(ctx, life, ['pactl', setV, target, `${v}%`], null));
        });
        return { row, rev, refresh, refreshDevices };
    };

    const out = audioRow('audio-volume-high-symbolic', 'audio-volume-muted-symbolic', 'sink');
    const mic = audioRow('audio-input-microphone-symbolic', 'microphone-sensitivity-muted-symbolic', 'source');
    box.append(out.row);
    box.append(out.rev);
    box.append(mic.row);
    box.append(mic.rev);

    const refresh = () => {
        out.refresh();
        mic.refresh();
    };
    life.onOpen(refresh);
    life.onOpen(() => {
        out.refreshDevices();
        mic.refreshDevices();
    });

    // Availability: `pactl info` succeeds only when PulseAudio/pipewire-pulse is reachable.
    spawn(ctx, life, ['pactl', 'info'], (ok) => {
        if (!ok || !life.alive()) {
            ctx.log('audio unavailable (pactl); hiding volume');
            return;
        }
        box.set_visible(true);
        refresh();

        // External changes arrive on the one `pactl subscribe` child enable() runs for
        // this bar (life.onAudioEvent). The sliders are only seen while the panel is
        // open, and opening it refreshes them, so events that land while it is closed
        // spawn nothing here.
        const bounce = debouncer(ctx, life, 150);
        life.onAudioEvent((line) => {
            if (!life.isOpen()) return;
            if (line === AUDIO_RESTART || / on (sink|source) | on server /.test(line)) bounce(refresh);
        });
    });

    return box;
}

// --- brightness: internal (logind/sysfs) + external monitors (ddcutil) ----------

function buildBrightness(ctx, life) {
    const { Gio, GLib } = ctx;
    const box = section(ctx);
    box.append(sectionHeading(ctx, 'Brightness'));

    const readNum = (path, cb) => {
        Gio.File.new_for_path(path).load_contents_async(life.cancel, (f, res) => {
            if (!life.alive()) return;
            try {
                const [ok, bytes] = f.load_contents_finish(res);
                cb(ok ? parseInt(new TextDecoder().decode(bytes).trim(), 10) : NaN);
            } catch (e) {
                cb(NaN);
            }
        });
    };

    // INTERNAL backlight: async-enumerate /sys/class/backlight (never block the loop), then
    // read actual/max async and write via logind SetBrightness (systemd is always present).
    const setupInternal = (dev) => {
        const base = `/sys/class/backlight/${dev}`;
        readNum(`${base}/max_brightness`, (max) => {
            if (!life.alive() || !Number.isFinite(max) || max <= 0) return;
            const { row, scale } = sliderRow(ctx, 'display-brightness-symbolic');
            let uiUpdating = false;
            const write = debouncer(ctx, life, 60);
            const refresh = () =>
                readNum(`${base}/actual_brightness`, (cur) => {
                    if (!Number.isFinite(cur)) return;
                    uiUpdating = true;
                    scale.set_value(Math.round((cur / max) * 100));
                    uiUpdating = false;
                });
            ctx.connect(scale, 'value-changed', () => {
                if (uiUpdating) return;
                const raw = Math.max(1, Math.round((scale.get_value() / 100) * max));
                write(() =>
                    Gio.DBus.system.call(
                        'org.freedesktop.login1',
                        '/org/freedesktop/login1/session/self',
                        'org.freedesktop.login1.Session',
                        'SetBrightness',
                        new GLib.Variant('(ssu)', ['backlight', dev, raw]),
                        null,
                        Gio.DBusCallFlags.NONE,
                        -1,
                        life.cancel,
                        (c, res) => {
                            if (!life.alive()) return;
                            try {
                                c.call_finish(res);
                            } catch (e) {
                                // A denied/failed write (e.g. a nested session that can't touch the
                                // real backlight) — snap the slider back to the hardware value.
                                ctx.logError(e, 'logind SetBrightness');
                                refresh();
                            }
                        }
                    )
                );
            });
            box.append(row);
            box.set_visible(true);
            life.onOpen(refresh); // pick up Fn-key / auto-dim changes when the panel opens
            refresh();
        });
    };

    try {
        Gio.File.new_for_path('/sys/class/backlight').enumerate_children_async(
            'standard::name',
            Gio.FileQueryInfoFlags.NONE,
            GLib.PRIORITY_DEFAULT,
            life.cancel,
            (d, res) => {
                if (!life.alive()) return;
                let en;
                try {
                    en = d.enumerate_children_finish(res);
                } catch (e) {
                    return; // no sysfs backlight
                }
                en.next_files_async(1, GLib.PRIORITY_DEFAULT, life.cancel, (e2, r2) => {
                    if (!life.alive()) return;
                    let infos = [];
                    try {
                        infos = e2.next_files_finish(r2);
                    } catch (e) {}
                    try {
                        e2.close_async(GLib.PRIORITY_DEFAULT, null, null);
                    } catch (e) {}
                    if (infos.length) setupInternal(infos[0].get_name());
                });
            }
        );
    } catch (e) {
        // no /sys/class/backlight — internal brightness simply doesn't appear
    }

    // EXTERNAL monitors via ddcutil (DDC/CI). Slow (i2c) so every call is async + writes are
    // debounced longer. One slider per detected display; the whole external part is absent when
    // ddcutil isn't installed or finds nothing (so a desktop without DDC shows no external row).
    // Detection waits for the first time this panel opens, and goes through
    // ddcDetect, which lets one bar probe at a time and shares the answer.
    let ddcStarted = false;
    life.onOpen(() => {
        if (ddcStarted) return;
        ddcStarted = true;
        hasExe(ctx, life, 'ddcutil', (has) => {
            if (has) ddcDetect(ctx, life, addDdcDisplays);
        });
    });
    const addDdcDisplays = (displays) => {
        if (!life.alive()) return;
        if (displays === null) {
            ddcStarted = false;
            return;
        }
        for (const d of displays) {
            const { row, scale } = sliderRow(ctx, 'video-display-symbolic');
            let uiUpdating = false;
            const write = debouncer(ctx, life, 250); // a DDC write is hundreds of ms of i2c
            ctx.connect(scale, 'value-changed', () => {
                if (uiUpdating) return;
                const v = Math.round(scale.get_value());
                write(() => spawn(ctx, life, ['ddcutil', 'setvcp', '10', String(v), '--display', String(d)], null));
            });
            box.append(row);
            box.set_visible(true);
            // Read VCP feature 10 (luminance). It is slow (i2c), so async + best-effort. Re-read when
            // the panel opens so an external change (another DDC tool, the monitor's OSD) shows.
            const refresh = () =>
                spawn(ctx, life, ['ddcutil', 'getvcp', '10', '--brief', '--display', String(d)], (rok, rout) => {
                    const m = rok && rout.match(/VCP\s+10\s+\S+\s+(\d+)\s+(\d+)/); // "VCP 10 C <cur> <max>"
                    if (m) {
                        const mx = parseInt(m[2], 10) || 100;
                        uiUpdating = true;
                        scale.set_value(Math.round((parseInt(m[1], 10) / mx) * 100));
                        uiUpdating = false;
                    }
                });
            life.onOpen(refresh);
            refresh();
        }
    };

    return box;
}

// --- media: MPRIS2 players ------------------------------------------------------

const MPRIS_PREFIX = 'org.mpris.MediaPlayer2.';
const MPRIS_NS = 'org.mpris.MediaPlayer2'; // arg0 namespace match (NO trailing dot)
const MPRIS_PATH = '/org/mpris/MediaPlayer2';
const PLAYER_IFACE = 'org.mpris.MediaPlayer2.Player';

function buildMedia(ctx, life) {
    const { Gio, GLib } = ctx;
    const box = section(ctx);
    box.append(sectionHeading(ctx, 'Media'));
    const stack = new ctx.Gtk.Box({ orientation: ctx.Gtk.Orientation.VERTICAL, spacing: 8 });
    box.append(stack);

    const cards = new Map(); // busName -> { widget, disconnectAll }
    const relayout = () => box.set_visible(cards.size > 0);

    const buildCard = (busName, proxy) => {
        const card = new ctx.Gtk.Box({ orientation: ctx.Gtk.Orientation.VERTICAL, spacing: 4 });
        card.add_css_class('card');
        const title = new ctx.Gtk.Label({ label: '', xalign: 0, hexpand: true, single_line_mode: true, max_width_chars: 30 });
        title.add_css_class('heading');
        const subtitle = new ctx.Gtk.Label({ label: '', xalign: 0, single_line_mode: true, max_width_chars: 30 });
        subtitle.add_css_class('dim-label');
        card.append(title);
        card.append(subtitle);
        const controls = new ctx.Gtk.Box({ spacing: 6, halign: ctx.Gtk.Align.CENTER });

        // Per-player handlers are connected DIRECTLY (not via ctx.connect) + tracked locally,
        // so a player leaving disconnects them immediately — ctx.connect would pin the proxy in
        // the host's handler list until reload, leaking a proxy + D-Bus match rule per churn.
        const hids = []; // [{obj, id}]
        const wire = (obj, sig, cb) => hids.push({ obj, id: obj.connect(sig, cb) });

        const mk = (iconName, method) => {
            const b = new ctx.Gtk.Button({ icon_name: iconName, has_frame: false });
            wire(b, 'clicked', () => {
                try {
                    proxy.call(method, null, Gio.DBusCallFlags.NONE, -1, life.cancel, (p, res) => {
                        if (!life.alive()) return;
                        try {
                            p.call_finish(res);
                        } catch (e) {
                            ctx.logError(e, `MPRIS ${method}`);
                        }
                    });
                } catch (e) {
                    ctx.logError(e, `MPRIS ${method}`);
                }
            });
            return b;
        };
        const prev = mk('media-skip-backward-symbolic', 'Previous');
        const playpause = mk('media-playback-start-symbolic', 'PlayPause');
        const next = mk('media-skip-forward-symbolic', 'Next');
        controls.append(prev);
        controls.append(playpause);
        controls.append(next);
        card.append(controls);

        // MPRIS metadata comes from arbitrary session apps: a malicious/buggy player
        // can publish xesam:title as an int, which would throw out of set_label. Coerce
        // every value to a string, and contain the whole render — this runs from a raw
        // (unguarded) g-properties-changed handler, so an escaped throw would land in
        // the GTK main loop.
        const str = (v) => (typeof v === 'string' ? v : '');
        const render = () => {
            try {
                const meta = proxy.get_cached_property('Metadata')?.deepUnpack() || {};
                const t = meta['xesam:title'] ? str(meta['xesam:title'].deepUnpack()) : '';
                const artists = meta['xesam:artist'] ? meta['xesam:artist'].deepUnpack() : [];
                title.set_label(t || busName.slice(MPRIS_PREFIX.length));
                subtitle.set_label(
                    Array.isArray(artists) ? artists.map(str).filter(Boolean).join(', ') : str(artists)
                );
                const status = proxy.get_cached_property('PlaybackStatus')?.get_string()?.[0];
                playpause.set_icon_name(status === 'Playing' ? 'media-playback-pause-symbolic' : 'media-playback-start-symbolic');
                prev.set_sensitive(proxy.get_cached_property('CanGoPrevious')?.get_boolean() ?? true);
                next.set_sensitive(proxy.get_cached_property('CanGoNext')?.get_boolean() ?? true);
            } catch (e) {
                ctx.logError(e, '[system-control] MPRIS render failed');
            }
        };
        wire(proxy, 'g-properties-changed', () => render());
        render();
        return {
            widget: card,
            disconnectAll: () => {
                for (const { obj, id } of hids) {
                    try {
                        obj.disconnect(id);
                    } catch (e) {}
                }
                hids.length = 0;
            },
        };
    };

    const addPlayer = (busName) => {
        if (cards.has(busName)) return;
        Gio.DBusProxy.new_for_bus(Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null, busName, MPRIS_PATH, PLAYER_IFACE, life.cancel, (o, res) => {
            if (!life.alive() || cards.has(busName)) return;
            let proxy;
            try {
                proxy = Gio.DBusProxy.new_for_bus_finish(res);
            } catch (e) {
                return;
            }
            const card = buildCard(busName, proxy);
            cards.set(busName, card);
            stack.append(card.widget);
            relayout();
        });
    };

    const removePlayer = (busName) => {
        const card = cards.get(busName);
        if (!card) return;
        card.disconnectAll();
        stack.remove(card.widget);
        cards.delete(busName);
        relayout();
    };

    // Discover current players, then track players coming/going via NameOwnerChanged.
    Gio.DBus.session.call(
        'org.freedesktop.DBus',
        '/org/freedesktop/DBus',
        'org.freedesktop.DBus',
        'ListNames',
        null,
        new GLib.VariantType('(as)'),
        Gio.DBusCallFlags.NONE,
        -1,
        life.cancel,
        (c, res) => {
            if (!life.alive()) return;
            try {
                const [names] = c.call_finish(res).deepUnpack();
                for (const n of names) if (n.startsWith(MPRIS_PREFIX)) addPlayer(n);
            } catch (e) {
                ctx.logError(e, 'MPRIS ListNames');
            }
        }
    );
    const watchId = Gio.DBus.session.signal_subscribe(
        'org.freedesktop.DBus',
        'org.freedesktop.DBus',
        'NameOwnerChanged',
        '/org/freedesktop/DBus',
        MPRIS_NS, // namespace prefix — NO trailing dot, or MATCH_ARG0_NAMESPACE never fires
        Gio.DBusSignalFlags.MATCH_ARG0_NAMESPACE,
        (conn, sender, path, iface, signal, params) => {
            const [name, oldOwner, newOwner] = params.deepUnpack();
            if (!name.startsWith(MPRIS_PREFIX)) return; // exclude the bare 'org.mpris.MediaPlayer2'
            if (newOwner) addPlayer(name);
            else if (oldOwner) removePlayer(name);
        }
    );
    life.onCleanup(() => {
        for (const c of cards.values()) c.disconnectAll();
        cards.clear();
        Gio.DBus.session.signal_unsubscribe(watchId);
    });

    return box;
}

// --- assembly -------------------------------------------------------------------


// --- the GNOME toggle grid ------------------------------------------------------
// Two columns of pill toggles, GNOME-46 style: accent-filled while ON. Only
// REAL, working switches — nothing decorative: Dark Style (the standard
// color-scheme key), Do Not Disturb (the notification daemon), Bluetooth power
// (bluetoothctl, when present), and Power Mode cycling (powerprofilesctl, when
// present). Wired/Wi-Fi state lives in the network section below it.
function buildToggleGrid(ctx, life) {
    const { Gtk, Gio, GLib } = ctx;
    // GNOME-style toggle area: rows of two SPLIT PILLS. A pill's main half is
    // the toggle; a chevron half expands an inline detail panel (Revealer)
    // right under its row. Only one panel opens at a time.
    const col = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
    let row = null;
    let cells = 0;
    let filler = null; // reserves the empty half of an odd row (uniform pill widths)
    const revealers = [];
    const place = (w, revealer = null) => {
        if (cells % 2 === 0) {
            row = new Gtk.Box({ spacing: 8, homogeneous: true });
            col.append(row);
            row.append(w);
            // Reserve the second half NOW: a row left with one pill (e.g. the
            // async Bluetooth probe landing last) must not stretch full width.
            filler = new Gtk.Box();
            row.append(filler);
        } else {
            if (filler) {
                row.remove(filler);
                filler = null;
            }
            row.append(w);
        }
        cells += 1;
        if (revealer) {
            // The panel spans the full width and lives directly under the row
            // its pill sits in — append after the CURRENT row completes.
            revealer._afterRow = row;
            revealers.push(revealer);
            // Async pills (Bluetooth/Power probes) land AFTER finalize() ran;
            // their revealers must be inserted on the spot or their chevrons
            // toggle unparented panels (Sol review).
            if (finalized) insertRevealer(revealer);
        }
    };
    const insertRevealer = (r) => {
        const after = r._afterRow;
        delete r._afterRow;
        if (!after) return;
        if (col.insert_child_after) col.insert_child_after(r, after);
        else col.append(r);
    };
    let finalized = false;
    // Re-home the revealers under their rows once building is done.
    const finalize = () => {
        finalized = true;
        for (const r of revealers) insertRevealer(r);
    };
    const closeOthers = (except) => {
        for (const r of revealers) {
            if (r !== except) r.set_reveal_child(false);
        }
    };
    const mkRevealer = (child) => {
        const rev = new Gtk.Revealer({
            transition_type: Gtk.RevealerTransitionType.SLIDE_DOWN,
            transition_duration: 160,
        });
        const pad = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        pad.add_css_class('qs-sub');
        pad.append(child);
        rev.set_child(pad);
        return rev;
    };
    // A GNOME split pill: [ toggle (icon + label [+subtitle]) | chevron ].
    // With no `detail`, the whole thing is one plain pill toggle.
    const pill = (iconName, text, detail = null) => {
        const b = new Gtk.ToggleButton();
        b.add_css_class('qs-pill');
        const h = new Gtk.Box({ spacing: 8 });
        h.append(new Gtk.Image({ icon_name: iconName, pixel_size: 16 }));
        const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, valign: Gtk.Align.CENTER });
        const l = new Gtk.Label({ label: text, xalign: 0, hexpand: true, ellipsize: 3 });
        v.append(l);
        const sub = new Gtk.Label({ xalign: 0, ellipsize: 3, visible: false });
        sub.add_css_class('qs-subtitle');
        v.append(sub);
        h.append(v);
        b.set_child(h);
        if (!detail) return { w: b, b, l, sub, rev: null };
        b.add_css_class('qs-split-main');
        const chev = new Gtk.ToggleButton({ icon_name: 'go-next-symbolic' });
        chev.add_css_class('qs-chev');
        const rev = mkRevealer(detail);
        ctx.connect(chev, 'toggled', () => {
            if (chev.get_active()) closeOthers(rev);
            rev.set_reveal_child(chev.get_active());
            chev.set_icon_name(chev.get_active() ? 'pan-down-symbolic' : 'go-next-symbolic');
        });
        // Closing from closeOthers must un-latch the chevron too.
        ctx.connect(rev, 'notify::reveal-child', () => {
            if (!rev.get_reveal_child() && chev.get_active()) chev.set_active(false);
        });
        const wrap = new Gtk.Box();
        wrap.add_css_class('qs-split');
        b.set_hexpand(true);
        wrap.append(b);
        wrap.append(chev);
        // The chevron mirrors the toggle's checked state for the accent fill.
        const syncChecked = () => {
            if (b.get_active()) chev.add_css_class('on');
            else chev.remove_css_class('on');
        };
        ctx.connect(b, 'toggled', syncChecked);
        syncChecked();
        return { w: wrap, b, l, sub, rev, syncChecked };
    };

    // Tiling on THIS workspace — Workspaces1.SetLayout(active, mode), state
    // from the Layouts readback; the tooltip narrates on/off + what a click does.
    try {
        const WsProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.theshell.Workspaces1">
  <property name="ActiveWorkspace" type="u" access="read"/>
  <property name="Layouts" type="s" access="read"/>
  <method name="SetLayout"><arg type="u" direction="in" name="workspace"/><arg type="s" direction="in" name="mode"/></method>
  <signal name="ActiveChanged"><arg type="u" name="id"/></signal>
  <signal name="LayoutsChanged"><arg type="s" name="layouts"/></signal>
</interface></node>`);
        // Chevron flyout listing the layout MODES for this workspace — same
        // anatomy as the Network/Bluetooth pills (user request). Rows are built
        // once; sync() re-marks the current mode.
        const tilingDetail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        const modeRows = new Map(); // mode -> { btn, check }
        // Mode strings as the core spells them (LayoutKind::from_mode); it rejects
        // anything else, so 'tiling' here made the Tiling row do nothing.
        for (const [label, m] of [['Tiling', 'tiled'], ['Mixed', 'mixed'], ['Floating', 'floating']]) {
            const rowBtn = new Gtk.Button();
            rowBtn.add_css_class('flat');
            rowBtn.add_css_class('qs-sub-row');
            const hb = new Gtk.Box({ spacing: 8 });
            hb.append(new Gtk.Label({ label, xalign: 0, hexpand: true }));
            const check = new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 14, visible: false });
            hb.append(check);
            rowBtn.set_child(hb);
            tilingDetail.append(rowBtn);
            modeRows.set(m, { btn: rowBtn, check });
        }
        const msBtn = new Gtk.Button({ label: 'Multitasking settings…' });
        msBtn.add_css_class('flat');
        msBtn.add_css_class('qs-sub-row');
        ctx.connect(msBtn, 'clicked', () => openSettingsPage(ctx, 'multitasking'));
        tilingDetail.append(msBtn);

        const { w, b, rev } = pill('view-grid-symbolic', 'Tiling', tilingDetail);
        b.set_sensitive(false);
        let applying = false;
        const tilingMode = () => {
            try {
                const path = GLib.getenv('THESHELL_CONFIG')
                    || GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);
                const [ok, bytes] = GLib.file_get_contents(path);
                return tilingModeFrom(ok ? JSON.parse(new TextDecoder().decode(bytes))?.layout?.tilingMode : null);
            } catch (e) { return 'mixed'; }
        };
        WsProxy(Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Workspaces', (p, err) => {
            if (!life.alive() || err) return;
            const sync = () => {
                Gio.DBus.session.call('org.theshell.Core', '/org/theshell/Workspaces',
                    'org.freedesktop.DBus.Properties', 'GetAll',
                    new GLib.Variant('(s)', ['org.theshell.Workspaces1']),
                    new GLib.VariantType('(a{sv})'), Gio.DBusCallFlags.NONE, -1, null,
                    (conn, res) => {
                        if (!life.alive()) return;
                        try {
                            const [props] = conn.call_finish(res).deepUnpack();
                            const active = props.ActiveWorkspace?.deepUnpack?.() ?? 0;
                            let layouts = [];
                            try { layouts = JSON.parse(props.Layouts?.deepUnpack?.() ?? '[]'); } catch (e2) { /* empty */ }
                            const on = layouts[active] && layouts[active] !== 'floating';
                            applying = true;
                            b.set_active(!!on);
                            applying = false;
                            b.set_sensitive(true);
                            b.set_tooltip_text(on
                                ? 'Tiling on this workspace is turned on. Click to turn off.'
                                : 'Tiling on this workspace is turned off. Click to turn on.');
                            b._activeWs = active;
                            const cur = layouts[active] || 'floating';
                            for (const [m, r] of modeRows) r.check.set_visible(m === cur);
                        } catch (e2) { /* Core restarting */ }
                    });
            };
            for (const [m, r] of modeRows) {
                ctx.connect(r.btn, 'clicked', () => {
                    // Before the first sync there is no trustworthy workspace id —
                    // a click would target ws 0 regardless of reality (bot review).
                    if (b._activeWs === undefined) return;
                    const ws = b._activeWs;
                    p.call('SetLayout', new GLib.Variant('(us)', [ws, m]),
                        Gio.DBusCallFlags.NONE, -1, null, (pp, res) => {
                            try { pp.call_finish(res); } catch (e2) {
                                ctx.logError(e2, `qs: SetLayout(${m}) failed`);
                            }
                        });
                });
            }
            ctx.subscribeSignal(p, 'ActiveChanged', sync);
            ctx.subscribeSignal(p, 'LayoutsChanged', sync);
            sync();
            life.onOpen(sync);
            ctx.connect(b, 'toggled', () => {
                if (applying) return;
                const ws = b._activeWs ?? 0;
                p.call('SetLayout',
                    new GLib.Variant('(us)', [ws, b.get_active() ? tilingMode() : 'floating']),
                    Gio.DBusCallFlags.NONE, -1, null, (pp, res) => {
                        try { pp.call_finish(res); } catch (e2) {
                            ctx.logError(e2, 'qs: SetLayout failed');
                        }
                    });
            });
        });
        place(w, rev);
    } catch (e) { ctx.logError(e, 'qs: tiling toggle'); }

    // Network — GNOME's split pill: the toggle flips the active connection,
    // the chevron opens the connection list + a Settings link inline.
    {
        const detail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        const { w, b, l, rev, syncChecked } = pill('network-wired-symbolic', 'Network', detail);
        b.set_sensitive(false);
        let active = null; // { name, type, device }
        let syncing = false;
        const relabel = () => spawn(ctx, life, ['env', 'LC_ALL=C', 'nmcli', '-t', '-f', 'NAME,TYPE,DEVICE', 'connection', 'show', '--active'], (ok, out) => {
            if (!ok || !life.alive()) return;
            const rows = out.trim().split('\n').filter(Boolean).map((line) => {
                const parts = nmFields(line);
                return { name: parts[0], type: parts[1] || '', device: parts[2] || '' };
            }).filter((c) => c.type && !c.type.includes('loopback'));
            // Keep the LAST known connection when nothing is active, so the
            // toggle can turn networking back ON (Sol review: nulling it made
            // the pill one-way).
            const nowActive = rows[0] || null;
            if (nowActive) active = nowActive;
            syncing = true;
            b.set_active(!!nowActive);
            syncing = false;
            b.set_sensitive(true);
            const wifi = nowActive && nowActive.type.includes('wireless');
            l.set_label(nowActive ? (wifi ? 'Wi-Fi' : 'Wired') : 'Network');
            syncChecked?.();
            // Detail: every known connection, tap to switch; then Settings.
            spawn(ctx, life, ['env', 'LC_ALL=C', 'nmcli', '-t', '-f', 'NAME,TYPE', 'connection', 'show'], (ok2, out2) => {
                if (!ok2 || !life.alive()) return;
                for (let c = detail.get_first_child(); c; c = detail.get_first_child()) detail.remove(c);
                const seen = new Set();
                for (const line of out2.trim().split('\n').filter(Boolean)) {
                    const [name, type] = nmFields(line);
                    if (!type || type.includes('loopback') || seen.has(name)) continue;
                    seen.add(name);
                    const rowBtn = new Gtk.Button();
                    rowBtn.add_css_class('flat');
                    rowBtn.add_css_class('qs-sub-row');
                    const hb = new Gtk.Box({ spacing: 8 });
                    hb.append(new Gtk.Image({
                        icon_name: type.includes('wireless') ? 'network-wireless-symbolic' : 'network-wired-symbolic',
                        pixel_size: 14,
                    }));
                    hb.append(new Gtk.Label({ label: name, xalign: 0, hexpand: true, ellipsize: 3 }));
                    if (nowActive && name === nowActive.name) {
                        hb.append(new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 14 }));
                    }
                    rowBtn.set_child(hb);
                    ctx.connect(rowBtn, 'clicked', () => {
                        spawn(ctx, life, ['nmcli', 'connection', 'up', name], relabel);
                    });
                    detail.append(rowBtn);
                }
                const settings = new Gtk.Button({ label: 'Network Settings…' });
                settings.add_css_class('flat');
                settings.add_css_class('qs-sub-row');
                ctx.connect(settings, 'clicked', () => openSettingsPage(ctx, 'network'));
                detail.append(settings);
            });
        });
        ctx.connect(b, 'toggled', () => {
            if (syncing || !active) return;
            spawn(ctx, life, ['nmcli', 'connection', b.get_active() ? 'up' : 'down', active.name], relabel);
        });
        relabel();
        life.onOpen(relabel);
        place(w, rev);
    }

    // Dark Style — org.gnome.desktop.interface color-scheme (same key the
    // Appearance page writes; wallpaper theme:auto and GTK apps follow it).
    try {
        const src = Gio.SettingsSchemaSource.get_default();
        if (src && src.lookup('org.gnome.desktop.interface', true)) {
            const st = Gio.Settings.new('org.gnome.desktop.interface');
            const { w, b } = pill('weather-clear-night-symbolic', 'Dark Style');
            const sync = () => b.set_active(st.get_string('color-scheme') === 'prefer-dark');
            sync();
            ctx.connect(b, 'toggled', () => {
                const want = b.get_active() ? 'prefer-dark' : 'default';
                if (st.get_string('color-scheme') !== want) st.set_string('color-scheme', want);
            });
            ctx.connect(st, 'changed::color-scheme', sync);
            place(w);
        }
    } catch (e) { ctx.logError(e, 'qs: dark style toggle'); }

    // Night Light — gsettings, schema-guarded (absent on non-GNOME stacks).
    try {
        const src = Gio.SettingsSchemaSource.get_default();
        if (src && src.lookup('org.gnome.settings-daemon.plugins.color', true)) {
            const st = Gio.Settings.new('org.gnome.settings-daemon.plugins.color');
            const { w, b } = pill('night-light-symbolic', 'Night Light');
            const sync = () => b.set_active(st.get_boolean('night-light-enabled'));
            sync();
            ctx.connect(b, 'toggled', () => {
                if (st.get_boolean('night-light-enabled') !== b.get_active()) {
                    st.set_boolean('night-light-enabled', b.get_active());
                }
            });
            ctx.connect(st, 'changed::night-light-enabled', sync);
            place(w);
        }
    } catch (e) { ctx.logError(e, 'qs: night light toggle'); }

    // Do Not Disturb — the notification daemon's shell interface.
    try {
        const DndProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.theshell.Notifications1">
  <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
  <method name="SetDnd"><arg type="b" direction="in" name="enabled"/></method>
  <signal name="Changed"/>
</interface></node>`);
        const { w, b } = pill('notifications-disabled-symbolic', 'Do Not Disturb');
        b.set_sensitive(false); // until the daemon answers — a click before the
        // handler exists would flip the visual with nothing behind it
        let applying = false;
        DndProxy(Gio.DBus.session, 'org.theshell.Notifications', '/org/theshell/Notifications',
            (p, err) => {
                if (!life.alive() || err) return;
                b.set_sensitive(true);
                const sync = () => p.GetDndRemote((r, e2) => {
                    if (!life.alive() || e2) return;
                    applying = true;
                    b.set_active(r?.[0] === true);
                    applying = false;
                });
                ctx.subscribeSignal(p, 'Changed', sync);
                sync();
                ctx.connect(b, 'toggled', () => {
                    if (applying) return;
                    p.SetDndRemote(b.get_active(), (_r, e3) => {
                        if (e3) sync(); // backend refused — snap the pill back
                    });
                });
            });
        place(w);
    } catch (e) { ctx.logError(e, 'qs: dnd toggle'); }

    // Bluetooth — split pill: toggle = power, chevron = paired devices inline.
    hasExe(ctx, life, 'bluetoothctl', (ok) => {
        if (!ok || !life.alive()) return;
        spawn(ctx, life, ['bluetoothctl', 'show'], (ok2, out) => {
            if (!ok2 || !life.alive() || !out.includes('Controller')) return;
            const detail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
            const { w, b, rev, syncChecked } = pill('bluetooth-active-symbolic', 'Bluetooth', detail);
            let syncing = false;
            const seed = (text) => {
                syncing = true;
                b.set_active(/Powered:\s*yes/.test(text));
                syncing = false;
                syncChecked?.();
            };
            seed(out);
            const refreshDevices = () => spawn(ctx, life, ['bluetoothctl', 'devices', 'Paired'], (okD, outD) => {
                if (!life.alive()) return;
                for (let c = detail.get_first_child(); c; c = detail.get_first_child()) detail.remove(c);
                const rows = okD ? outD.trim().split('\n').filter((ln) => ln.startsWith('Device ')) : [];
                for (const ln of rows) {
                    const m = ln.match(/^Device (\S+) (.+)$/);
                    if (!m) continue;
                    const [, mac, name] = m;
                    const rowBtn = new Gtk.Button();
                    rowBtn.add_css_class('flat');
                    rowBtn.add_css_class('qs-sub-row');
                    const hb = new Gtk.Box({ spacing: 8 });
                    hb.append(new Gtk.Image({ icon_name: 'bluetooth-symbolic', pixel_size: 14 }));
                    hb.append(new Gtk.Label({ label: name, xalign: 0, hexpand: true, ellipsize: 3 }));
                    rowBtn.set_child(hb);
                    ctx.connect(rowBtn, 'clicked', () => {
                        spawn(ctx, life, ['bluetoothctl', 'connect', mac], () => {});
                    });
                    detail.append(rowBtn);
                }
                if (!rows.length) {
                    const none = new Gtk.Label({ label: 'No paired devices', xalign: 0 });
                    none.add_css_class('qs-sub-dim');
                    detail.append(none);
                }
                const settings = new Gtk.Button({ label: 'Bluetooth Settings…' });
                settings.add_css_class('flat');
                settings.add_css_class('qs-sub-row');
                ctx.connect(settings, 'clicked', () => openSettingsPage(ctx, 'bluetooth'));
                detail.append(settings);
            });
            refreshDevices();
            ctx.connect(b, 'toggled', () => {
                if (syncing) return;
                spawn(ctx, life, ['bluetoothctl', 'power', b.get_active() ? 'on' : 'off'], (okP) => {
                    if (!okP && life.alive()) {
                        // Command failed — reconcile the pill to real state.
                        spawn(ctx, life, ['bluetoothctl', 'show'], (ok3, out3) => {
                            if (ok3 && life.alive()) seed(out3);
                        });
                    }
                });
            });
            // External power flips (settings app, another device) go stale
            // otherwise — re-probe every time the panel opens.
            life.onOpen(() => {
                spawn(ctx, life, ['bluetoothctl', 'show'], (ok3, out3) => {
                    if (ok3 && life.alive()) seed(out3);
                });
                refreshDevices();
            });
            place(w, rev);
        });
    });

    // Power Mode — split pill: label + CURRENT PROFILE subtitle; the toggle
    // cycles, the chevron lists the machine's profiles for a direct pick.
    hasExe(ctx, life, 'powerprofilesctl', (ok) => {
        if (!ok || !life.alive()) return;
        const detail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
        const { w, b, sub, rev, syncChecked } = pill('power-profile-balanced-symbolic', 'Power Mode', detail);
        b.set_sensitive(false);
        let order = ['balanced'];
        const rebuildDetail = (current) => {
            for (let c = detail.get_first_child(); c; c = detail.get_first_child()) detail.remove(c);
            for (const prof of order) {
                const rowBtn = new Gtk.Button();
                rowBtn.add_css_class('flat');
                rowBtn.add_css_class('qs-sub-row');
                const hb = new Gtk.Box({ spacing: 8 });
                hb.append(new Gtk.Label({ label: prof, xalign: 0, hexpand: true }));
                if (prof === current) hb.append(new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 14 }));
                rowBtn.set_child(hb);
                ctx.connect(rowBtn, 'clicked', () => spawn(ctx, life, ['powerprofilesctl', 'set', prof], relabel));
                detail.append(rowBtn);
            }
        };
        const relabel = () => spawn(ctx, life, ['powerprofilesctl', 'get'], (ok2, out) => {
            if (!ok2 || !life.alive()) return;
            const cur = out.trim();
            sub.set_label(cur.replace('power-saver', 'saver'));
            sub.set_visible(true);
            b.set_active(cur !== 'balanced');
            syncChecked?.();
            rebuildDetail(cur);
        });
        spawn(ctx, life, ['powerprofilesctl', 'list'], (okL, outL) => {
            if (!okL || !life.alive()) return;
            const found = [...outL.matchAll(/^[* ]*\s*([a-z-]+):/gm)].map((m) => m[1]);
            if (found.length) order = found;
            b.set_sensitive(true);
            relabel();
        });
        ctx.connect(b, 'clicked', () => {
            spawn(ctx, life, ['powerprofilesctl', 'get'], (ok2, out) => {
                if (!ok2 || !life.alive() || !order.length) return;
                const next = order[(order.indexOf(out.trim()) + 1) % order.length];
                spawn(ctx, life, ['powerprofilesctl', 'set', next], relabel);
            });
        });
        relabel();
        life.onOpen(relabel);
        place(w, rev);
    });

    finalize();
    return col;
}

// Open the settings app (optionally on a page) — the exact spawn the header's
// gear button uses: Core display handed via CORE_WAYLAND_DISPLAY, detached
// via setsid so the popover closing doesn't reap it.
function openSettingsPage(ctx, page) {
    const { Gio, GLib } = ctx;
    try {
        const root = GLib.getenv('THESHELL_ROOT');
        const selfDir = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
        const script = root
            ? GLib.build_filenamev([root, 'the-settings', 'run-settings.sh'])
            : GLib.build_filenamev([selfDir, '..', '..', '..', 'the-settings', 'run-settings.sh']);
        const launcher = Gio.SubprocessLauncher.new(Gio.SubprocessFlags.NONE);
        const env = GLib.get_environ().filter((v) => !v.startsWith('CORE_WAYLAND_DISPLAY='));
        env.push(`CORE_WAYLAND_DISPLAY=${GLib.getenv('WAYLAND_DISPLAY') || 'wayland-1'}`);
        launcher.set_environ(env);
        launcher.spawnv(page ? ['setsid', script, page] : ['setsid', script]);
    } catch (e) {
        ctx.logError(e, 'qs: open settings page');
    }
}

// The fields of one `nmcli -t` line. Terse mode escapes a literal ':' in a
// value as '\:' and a '\' as '\\', so a split on ':' truncated "VPN: Work" to
// "VPN\" and its type to " Work". Walk the characters instead of a regex: a
// value ending in an escaped backslash right before a separator is still one
// value and one separator.
function nmFields(line) {
    const out = [];
    let cur = '';
    for (let i = 0; i < line.length; i++) {
        const c = line[i];
        if (c === '\\' && i + 1 < line.length) cur += line[++i];
        else if (c === ':') { out.push(cur); cur = ''; }
        else cur += c;
    }
    out.push(cur);
    return out;
}

// --- bar indicators: D-Bus watchers ---------------------------------------------
// The indicators follow NetworkManager and BlueZ through their D-Bus signals, so
// nothing is forked while the panel is closed. Each bar subscribes on its own. The
// extension API has no state shared between bars, and whether two bars get the same
// copy of this module depends on the host's import cache key, so module-level state
// cannot carry it. The subscriptions share the process's one system-bus connection,
// so a second bar costs a match callback, not a process.

const PROPS_IFACE = 'org.freedesktop.DBus.Properties';
const NM_NAME = 'org.freedesktop.NetworkManager';
const NM_PATH = '/org/freedesktop/NetworkManager';
const NM_ACTIVE = 'org.freedesktop.NetworkManager.Connection.Active';
const NM_WIRELESS = 'org.freedesktop.NetworkManager.Device.Wireless';
const NM_AP = 'org.freedesktop.NetworkManager.AccessPoint';
const BLUEZ_NAME = 'org.bluez';
const BT_DEVICE = 'org.bluez.Device1';
const BT_MAX_CONNECTED = 256; // far more than an adapter can hold; bounds the set

// Subscribe to a signal for this instance's lifetime. A throw in `cb` is logged
// here instead of reaching the main loop.
function busSignal(ctx, life, conn, sender, iface, member, path, arg0, cb) {
    let id = 0;
    try {
        id = conn.signal_subscribe(sender, iface, member, path, arg0, ctx.Gio.DBusSignalFlags.NONE,
            (_c, _sender, objPath, _iface, _member, params) => {
                if (!life.alive()) return;
                try {
                    cb(objPath, params);
                } catch (e) {
                    ctx.logError(e, `[system-control] ${member} handler threw`);
                }
            });
    } catch (e) {
        ctx.logError(e, `[system-control] could not subscribe to ${member}`);
        return;
    }
    life.onCleanup(() => {
        try { conn.signal_unsubscribe(id); } catch (e) { /* connection gone */ }
    });
}

// NetworkManager -> show(kind, signal). kind is 'hidden' (NM not running),
// 'offline', 'wired' or 'wifi'; signal is the active access point's strength in
// percent, or null. Returns a function that re-reads everything.
export function watchNetwork(ctx, life, show) {
    const { Gio, GLib } = ctx;
    const sys = Gio.DBus.system;
    let gen = 0;
    let shown = 'hidden';
    let activeAp = null; // the access point whose Strength updates the icon, or null
    const set = (kind, signal, ap = null) => {
        shown = kind;
        activeAp = ap;
        show(kind, signal);
    };
    const reply = (done, unpack) => (c, res) => {
        if (!life.alive()) return;
        let v = null;
        try {
            v = unpack(c.call_finish(res));
        } catch (e) {
            v = null;
        }
        done(v);
    };
    // NO_AUTO_START, because a read that lands after NetworkManager stopped (a
    // queued refresh, a retry) must not start it again through D-Bus activation.
    const getProp = (path, iface, prop, done) => sys.call(NM_NAME, path, PROPS_IFACE, 'Get',
        new GLib.Variant('(ss)', [iface, prop]), new GLib.VariantType('(v)'),
        Gio.DBusCallFlags.NO_AUTO_START, 5000, life.cancel,
        reply(done, (r) => r.get_child_value(0).get_variant()));
    const getAll = (path, iface, done) => sys.call(NM_NAME, path, PROPS_IFACE, 'GetAll',
        new GLib.Variant('(s)', [iface]), new GLib.VariantType('(a{sv})'),
        Gio.DBusCallFlags.NO_AUTO_START, 5000, life.cancel,
        reply(done, (r) => r.get_child_value(0)));
    const str = (v) => (v && v.is_of_type(new GLib.VariantType('s')) ? v.get_string()[0] : '');
    const u32 = (v) => (v && v.is_of_type(new GLib.VariantType('u')) ? v.get_uint32() : -1);
    const paths = (v) => (v && v.is_of_type(new GLib.VariantType('ao')) ? v.get_objv() : []);

    const refresh = (attempt = 0) => {
        const g = ++gen;
        // A read that failed or timed out says nothing about the network. Keep
        // the icon as it is and read again. Only NM leaving the bus hides it.
        const failed = () => retryLater(ctx, life, attempt, () => {
            if (g === gen) refresh(attempt + 1);
        });
        const finish = (conns) => {
            const kind = netKind(conns);
            if (kind !== 'wifi') {
                set(kind, null);
                return;
            }
            const dev = conns.find((c) => c.type === '802-11-wireless' && c.state === 2).devices[0];
            if (!dev) {
                set('wifi', null);
                return;
            }
            getProp(dev, NM_WIRELESS, 'ActiveAccessPoint', (ap) => {
                if (g !== gen) return;
                if (!ap) {
                    // The read failed. Wi-Fi is up, so show that without a
                    // strength and read again.
                    set('wifi', null);
                    failed();
                    return;
                }
                const apPath = ap && ap.is_of_type(new GLib.VariantType('o')) ? ap.get_string()[0] : '/';
                if (apPath === '/') {
                    // Between access points. There is no strength to show, and a late update
                    // from the old one must not be shown either.
                    set('wifi', null);
                    return;
                }
                activeAp = apPath; // its strength updates count from here on
                getProp(apPath, NM_AP, 'Strength', (s) => {
                    if (g !== gen) return;
                    const ok = s && s.is_of_type(new GLib.VariantType('y'));
                    set('wifi', ok ? s.get_byte() : null, apPath);
                });
            });
        };
        getProp(NM_PATH, NM_NAME, 'ActiveConnections', (v) => {
            if (g !== gen) return;
            if (!v) {
                failed();
                return;
            }
            const acs = paths(v).slice(0, 64);
            if (!acs.length) {
                finish([]);
                return;
            }
            const conns = [];
            let left = acs.length;
            let complete = true;
            for (const p of acs) {
                getAll(p, NM_ACTIVE, (props) => {
                    if (g !== gen) return;
                    // One unread connection could be the one that is up, so
                    // the whole read counts as failed. A connection that went
                    // away in between is gone from the list on the next read.
                    if (props) {
                        conns.push({
                            type: str(props.lookup_value('Type', null)),
                            state: u32(props.lookup_value('State', null)),
                            devices: paths(props.lookup_value('Devices', null)),
                        });
                    } else {
                        complete = false;
                    }
                    if (--left > 0) return;
                    if (complete) finish(conns);
                    else failed();
                });
            }
        });
    };

    const bounce = debouncer(ctx, life, 250);
    const kick = () => bounce(refresh);
    for (const [iface, keys] of [
        [NM_NAME, ['ActiveConnections', 'State', 'PrimaryConnection']],
        [NM_ACTIVE, ['State', 'Devices']],
        [NM_WIRELESS, ['ActiveAccessPoint']],
    ]) {
        busSignal(ctx, life, sys, NM_NAME, PROPS_IFACE, 'PropertiesChanged', null, iface, (_p, params) => {
            const changed = params.get_child_value(1);
            if (keys.some((k) => changed.lookup_value(k, null) !== null)) kick();
        });
    }
    // Every scan updates every access point's strength; only the active one matters,
    // and its new value is in the signal, so no call is needed.
    busSignal(ctx, life, sys, NM_NAME, PROPS_IFACE, 'PropertiesChanged', null, NM_AP, (path, params) => {
        if (shown !== 'wifi' || path !== activeAp) return;
        const s = params.get_child_value(1).lookup_value('Strength', new GLib.VariantType('y'));
        if (s) show('wifi', s.get_byte());
    });
    busSignal(ctx, life, sys, 'org.freedesktop.DBus', 'org.freedesktop.DBus', 'NameOwnerChanged',
        '/org/freedesktop/DBus', NM_NAME, (_p, params) => {
            if (params.get_child_value(2).get_string()[0]) {
                kick(); // NetworkManager (re)started
                return;
            }
            // NetworkManager stopped. A stale "connected" would lie, and an
            // answer or a retry still on its way is out of date.
            gen++;
            set('hidden', null);
        });
    refresh();
    return () => refresh();
}

// BlueZ -> show(n), the number of connected devices. Only connected devices are
// tracked. BlueZ also lists every device it has ever seen, and those do not change
// the icon. Returns a resync function.
export function watchBluetooth(ctx, life, show) {
    const { Gio, GLib } = ctx;
    const sys = Gio.DBus.system;
    let connected = new Set(); // object paths of connected devices
    const emit = () => show(connected.size);
    const connectedOf = (props) => {
        const v = props ? props.lookup_value('Connected', new GLib.VariantType('b')) : null;
        return v ? v.get_boolean() : null;
    };
    const apply = (set, path, isConnected) => {
        if (!isConnected) set.delete(path);
        else if (set.size < BT_MAX_CONNECTED) set.add(path);
    };
    // The changes signals made while a GetManagedObjects call was out. The answer
    // may predate them, so they are applied again on top of it.
    let journal = null;
    const note = (path, isConnected) => {
        apply(connected, path, isConnected);
        journal?.push([path, isConnected]);
        emit();
    };
    let gen = 0;
    const resync = (attempt = 0) => {
        const g = ++gen;
        journal = [];
        sys.call(BLUEZ_NAME, '/', 'org.freedesktop.DBus.ObjectManager', 'GetManagedObjects', null,
            new GLib.VariantType('(a{oa{sa{sv}}})'), Gio.DBusCallFlags.NONE, 5000, life.cancel, (c, res) => {
                let next = null;
                try {
                    const objs = c.call_finish(res).get_child_value(0);
                    const found = new Set();
                    const n = objs.n_children();
                    for (let i = 0; i < n; i++) {
                        const entry = objs.get_child_value(i);
                        const dev = entry.get_child_value(1).lookup_value(BT_DEVICE, null);
                        if (dev && connectedOf(dev) === true) apply(found, entry.get_child_value(0).get_string()[0], true);
                    }
                    next = found;
                } catch (e) {
                    next = null; // a timeout or bus error: keep what the signals built
                }
                if (!life.alive() || g !== gen) return;
                const missed = journal;
                journal = null;
                if (next === null) {
                    retryLater(ctx, life, attempt, () => {
                        if (g === gen) resync(attempt + 1);
                    });
                    return;
                }
                for (const [path, isConnected] of missed) apply(next, path, isConnected);
                connected = next;
                emit();
            });
    };
    busSignal(ctx, life, sys, BLUEZ_NAME, 'org.freedesktop.DBus.ObjectManager', 'InterfacesAdded', null, null,
        (_p, params) => {
            const dev = params.get_child_value(1).lookup_value(BT_DEVICE, null);
            if (dev) note(params.get_child_value(0).get_string()[0], connectedOf(dev) === true);
        });
    busSignal(ctx, life, sys, BLUEZ_NAME, 'org.freedesktop.DBus.ObjectManager', 'InterfacesRemoved', null, null,
        (_p, params) => {
            if (params.get_child_value(1).get_strv().includes(BT_DEVICE)) note(params.get_child_value(0).get_string()[0], false);
        });
    busSignal(ctx, life, sys, BLUEZ_NAME, PROPS_IFACE, 'PropertiesChanged', null, BT_DEVICE, (path, params) => {
        const now = connectedOf(params.get_child_value(1));
        if (now !== null) note(path, now);
    });
    busSignal(ctx, life, sys, 'org.freedesktop.DBus', 'org.freedesktop.DBus', 'NameOwnerChanged',
        '/org/freedesktop/DBus', BLUEZ_NAME, (_p, params) => {
            if (params.get_child_value(2).get_string()[0]) {
                resync(); // bluetoothd (re)started
                return;
            }
            // bluetoothd stopped. Nothing is connected, and an answer or a retry
            // still on its way is out of date.
            gen++;
            journal = null;
            connected = new Set();
            emit();
        });
    resync();
    return () => resync();
}

export function enable(ctx) {
    const { Gtk } = ctx;

    // Per-instance lifecycle: `disposed` + a shared Cancellable, armed synchronously so every
    // async probe/callback can bail after a reload (no orphaned children, no post-dispose work).
    let disposed = false;
    const cancel = new ctx.Gio.Cancellable();
    const openHooks = [];
    ctx.onCleanup(() => {
        disposed = true;
        cancel.cancel();
        openHooks.length = 0;
    });
    const life = {
        cancel,
        alive: () => !disposed,
        onCleanup: (fn) => ctx.onCleanup(fn),
        onOpen: (fn) => openHooks.push(fn),
        // Close the quick-settings popover — used by actions that open another
        // surface (Settings, the screenshot UI): leaving the popover up put it in
        // the way, and its grab ate the first Esc meant for the new surface
        // (user report). Assigned once the popover exists below.
        close: () => {},
        // Close, then run fn once the popover has actually unmapped (freeze-safe).
        closeThen: (fn) => fn(),
        // Lines from this bar's one `pactl subscribe` child, plus AUDIO_RESTART when
        // it starts again after exiting. The indicator and the volume sliders share it.
        onAudioEvent: (fn) => audioHooks.push(fn),
        // Whether the quick settings panel is showing. Assigned once the button exists.
        isOpen: () => false,
    };
    const audioHooks = [];
    ctx.onCleanup(() => {
        audioHooks.length = 0;
    });

    const btn = new Gtk.MenuButton({ icon_name: 'emblem-system-symbolic', tooltip_text: 'System controls' });
    btn.update_property([Gtk.AccessibleProperty.LABEL], ['System controls']);
    life.isOpen = () => btn.get_active();

    // --- the GNOME-style indicator aggregate -------------------------------------
    // The button shows LIVE STATUS icons, GNOME-ordered: camera/screen-capture
    // and microphone in-use (privacy), network with Wi-Fi strength, Bluetooth
    // when connected, Do Not Disturb, speaker volume, and an ALWAYS-VISIBLE
    // power icon — GNOME's cue that this button is where session/power actions
    // live (it also guarantees the button never goes blank, so no gear
    // fallback is needed).
    // Nothing here polls. Network and Bluetooth follow NetworkManager and BlueZ
    // over D-Bus (watchNetwork / watchBluetooth), volume follows `pactl
    // subscribe`, and the privacy icons follow `pw-mon`, so a closed panel forks
    // nothing until something changes. The probes that remain run under LC_ALL=C
    // (wpctl obeys LC_NUMERIC: "0,50" on a German locale), and each indicator
    // carries a generation counter so a slow stale callback can't overwrite
    // newer state.
    {
        const strip = new Gtk.Box({ spacing: 11 }); // GNOME-cluster air between status icons
        const camIcon = new Gtk.Image({ icon_name: 'camera-web-symbolic', pixel_size: 14, visible: false });
        const micIcon = new Gtk.Image({ icon_name: 'audio-input-microphone-symbolic', pixel_size: 14, visible: false });
        const netIcon = new Gtk.Image({ icon_name: 'network-offline-symbolic', pixel_size: 14, visible: false });
        const btIcon = new Gtk.Image({ icon_name: 'bluetooth-active-symbolic', pixel_size: 14, visible: false });
        const dndIcon = new Gtk.Image({ icon_name: 'notifications-disabled-symbolic', pixel_size: 14, visible: false });
        const volIcon = new Gtk.Image({ icon_name: 'audio-volume-high-symbolic', pixel_size: 14, visible: false });
        const powerIcon = new Gtk.Image({ icon_name: 'system-shutdown-symbolic', pixel_size: 14 });
        for (const i of [camIcon, micIcon, netIcon, btIcon, dndIcon, volIcon, powerIcon]) strip.append(i);
        btn.set_child(strip);
        camIcon.set_tooltip_text('Camera or screen capture in use');
        micIcon.set_tooltip_text('Microphone in use');
        dndIcon.set_tooltip_text('Do Not Disturb');

        const wifiStrengthIcon = (signal) => {
            if (signal > 80) return 'network-wireless-signal-excellent-symbolic';
            if (signal > 55) return 'network-wireless-signal-good-symbolic';
            if (signal > 30) return 'network-wireless-signal-ok-symbolic';
            if (signal > 5) return 'network-wireless-signal-weak-symbolic';
            return 'network-wireless-signal-none-symbolic';
        };

        const showNet = (kind, signal) => {
            if (kind === 'hidden') {
                netIcon.set_visible(false);
                netIcon.set_tooltip_text(null);
                return;
            }
            netIcon.set_visible(true);
            if (kind === 'wifi') {
                if (!Number.isFinite(signal)) {
                    // Mid-transition: an honest generic beats a fabricated "excellent".
                    netIcon.set_from_icon_name('network-wireless-symbolic');
                    netIcon.set_tooltip_text('Wi-Fi');
                } else {
                    const pct = Math.max(0, Math.min(100, signal));
                    netIcon.set_from_icon_name(wifiStrengthIcon(pct));
                    netIcon.set_tooltip_text(`Wi-Fi ${pct}%`);
                }
            } else if (kind === 'wired') {
                netIcon.set_from_icon_name('network-wired-symbolic');
                netIcon.set_tooltip_text('Wired');
            } else {
                netIcon.set_from_icon_name('network-offline-symbolic');
                netIcon.set_tooltip_text('Offline');
            }
        };
        // GNOME-style conditional: the Bluetooth icon shows only while something is connected.
        const showBt = (n) => {
            btIcon.set_visible(n > 0);
            btIcon.set_tooltip_text(n > 0 ? `Bluetooth: ${n} device${n === 1 ? '' : 's'}` : null);
        };
        let refreshNet = () => {};
        let refreshBt = () => {};
        try {
            refreshNet = watchNetwork(ctx, life, showNet);
        } catch (e) {
            ctx.logError(e, 'qs: network indicator'); // no system bus: no network icon
        }
        try {
            refreshBt = watchBluetooth(ctx, life, showBt);
        } catch (e) {
            ctx.logError(e, 'qs: bluetooth indicator');
        }

        let volGen = 0;
        const refreshVol = (attempt = 0) => {
            const g = ++volGen;
            probeSpawn(ctx, life, ['env', 'LC_ALL=C', 'wpctl', 'get-volume', '@DEFAULT_AUDIO_SINK@'], (ok, out) => {
                if (g !== volGen) return;
                // Read again before giving up. A failure that lasts (no default
                // sink, no wpctl) then hides the icon.
                if (!ok && retryLater(ctx, life, attempt, () => {
                    if (g === volGen) refreshVol(attempt + 1);
                })) return;
                // Comma accepted as defense-in-depth should LC_ALL not stick.
                const m = ok && out.match(/Volume:\s*([0-9]+[.,]?[0-9]*)(\s*\[MUTED\])?/);
                if (!m) {
                    volIcon.set_visible(false);
                    volIcon.set_tooltip_text(null);
                    return;
                }
                volIcon.set_visible(true);
                const pct = Math.round(parseFloat(m[1].replace(',', '.')) * 100);
                volIcon.set_from_icon_name(m[2] ? 'audio-volume-muted-symbolic'
                    : pct < 34 ? 'audio-volume-low-symbolic'
                    : pct < 67 ? 'audio-volume-medium-symbolic'
                    : 'audio-volume-high-symbolic');
                volIcon.set_tooltip_text(m[2] ? 'Muted' : `Volume ${pct}%`);
            });
        };

        // Privacy indicators, GNOME-style: pipewire capture STREAMS are the
        // truth — Stream/Input/Audio = something is recording audio (mic),
        // Stream/Input/Video = something is consuming video (camera or a
        // screen capture). One pw-cli listing covers both.
        let privGen = 0;
        const refreshPrivacy = (attempt = 0) => {
            const g = ++privGen;
            probeSpawn(ctx, life, ['env', 'LC_ALL=C', 'pw-cli', 'ls', 'Node'], (ok, out) => {
                if (g !== privGen) return;
                if (!ok) {
                    // No answer is not "nothing is recording". The icons keep their
                    // last state while the read is tried again.
                    retryLater(ctx, life, attempt, () => {
                        if (g === privGen) refreshPrivacy(attempt + 1);
                    });
                    return;
                }
                const mic = out.includes('Stream/Input/Audio');
                const cam = out.includes('Stream/Input/Video');
                micIcon.set_visible(mic);
                camIcon.set_visible(cam);
            });
        };

        // When to re-read volume and privacy. The default sink's volume and mute
        // follow `pactl subscribe` (started at the end of enable(), shared with the
        // volume sliders). The privacy icons follow `pw-mon`, because a capture stream
        // starting or stopping adds or removes a PipeWire node, and each burst of
        // node events is answered with one pw-cli listing (pw-mon prints the
        // whole graph when it starts, which gives the first listing). pw-mon only
        // triggers the listing and is never parsed for stream state, because it
        // prints some client-set property strings unescaped. A client can forge
        // trigger lines that way, so the probe runs at most once every 2 s.
        const bounceVol = debouncer(ctx, life, 150);
        const bouncePriv = throttler(ctx, life, 400, 2000);
        let privacyLive = false;
        life.onAudioEvent((line) => {
            if (line === AUDIO_RESTART || / on (sink|server) /.test(line)) bounceVol(refreshVol);
            // Without pw-mon, recording streams (source-output) still move the mic icon.
            if (!privacyLive && (line === AUDIO_RESTART || / on source-output /.test(line))) {
                bouncePriv(refreshPrivacy);
            }
        });
        let pwFeed = pwMonNodeEvents();
        privacyLive = lineChild(ctx, life, ['pw-mon', '-o', '-a'], {
            onStart: (restarted) => {
                pwFeed = pwMonNodeEvents(); // a new pw-mon lists every node again
                // A restarted PipeWire may have no nodes to list yet, which would
                // leave a capture icon from before the restart on screen.
                if (restarted) bouncePriv(refreshPrivacy);
            },
            onLine: (line) => {
                if (pwFeed(line)) bouncePriv(refreshPrivacy);
            },
        });
        refreshVol();
        if (!privacyLive) refreshPrivacy();
        // Opening the panel re-reads everything, event source or not. A read that
        // failed, or a change no event reports (a capture stream paused without
        // removing its node), is put right at the latest when the user looks.
        life.onOpen(() => {
            refreshNet();
            refreshBt();
            refreshVol();
            refreshPrivacy();
        });

        // Do Not Disturb — event-driven from the notification daemon's shell
        // interface (Changed fires on every DND flip); one initial fetch.
        try {
            // NOTE: enable() destructures only Gtk from ctx — Gio must come
            // from ctx here or the whole block dies as a silent ReferenceError.
            const DndProxy = ctx.Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.theshell.Notifications1">
  <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
  <signal name="Changed"/>
</interface></node>`);
            DndProxy(ctx.Gio.DBus.session, 'org.theshell.Notifications', '/org/theshell/Notifications',
                (p, err) => {
                    if (!life.alive() || err) return;
                    const syncDnd = () => p.GetDndRemote((result, e2) => {
                        if (!life.alive()) return;
                        dndIcon.set_visible(!e2 && result?.[0] === true);
                    });
                    ctx.subscribeSignal(p, 'Changed', syncDnd);
                    syncDnd();
                });
        } catch (e) { /* nested without the daemon: no DND icon */ }
    }

    const pop = new Gtk.Popover();
    pop.add_css_class('theshell-menu');
    pop.add_css_class('quick-settings');
    const panel = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 12,
        margin_bottom: 12,
        margin_start: 12,
        margin_end: 12,
    });
    panel.set_size_request(PANEL_WIDTH, -1); // Popover shrinks to content otherwise → sliders collapse

    const EDGE = {
        top: Gtk.PositionType.BOTTOM,
        bottom: Gtk.PositionType.TOP,
        left: Gtk.PositionType.RIGHT,
        right: Gtk.PositionType.LEFT,
    };
    const place = () => pop.set_position(EDGE[ctx.barEdge] ?? Gtk.PositionType.BOTTOM);
    place();
    ctx.connect(btn, 'notify::active', () => {
        if (!btn.get_active()) return;
        place(); // re-read the edge so a live edge flip tracks (matches settings-gear)
        for (const h of openHooks) {
            try {
                h();
            } catch (e) {
                ctx.logError(e, 'open-refresh threw');
            }
        }
    });

    // Each builder is optional + isolated: a throw is caught and that section is dropped, so
    // one broken subsystem can never blank the panel.
    // buildNetwork intentionally absent: the Network split-pill's flyout carries
    // the connection list + Settings link, so a bottom section would duplicate it.
    for (const build of [buildHeader, buildVolume, buildBrightness, buildToggleGrid, buildMedia]) {
        let w = null;
        try {
            w = build(ctx, life);
        } catch (e) {
            ctx.logError(e, 'section builder threw');
        }
        if (w) panel.append(w);
    }

    // One `pactl subscribe` for this bar, fanned out to the indicator and the
    // volume sliders through life.onAudioEvent. Without pactl (wpctl alone) no
    // event reports a volume change, so the readers poll at the old 10 s rate.
    const audioLive = lineChild(ctx, life, ['pactl', 'subscribe'], {
        onStart: (restarted) => {
            if (restarted) fanAudio(AUDIO_RESTART);
        },
        onLine: (line) => fanAudio(line),
    });
    if (!audioLive) {
        ctx.timeoutAddSeconds(AUDIO_POLL_S, () => {
            if (!life.alive()) return ctx.GLib.SOURCE_REMOVE;
            fanAudio(AUDIO_RESTART);
            return ctx.GLib.SOURCE_CONTINUE;
        });
    }
    function fanAudio(line) {
        for (const h of audioHooks) {
            try {
                h(line);
            } catch (e) {
                ctx.logError(e, 'audio event handler threw');
            }
        }
    }

    pop.set_child(panel);
    life.close = () => {
        try {
            pop.popdown();
        } catch (e) { /* already down */ }
    };
    // Close, then act only once the popover is genuinely gone: the screenshot
    // tool freezes the frame the moment it opens, and firing while the popover
    // was still fading captured the popover itself (user report). 'closed' +
    // ~90ms covers the unmap commit reaching the compositor; a 400ms fallback
    // guarantees the action fires even if 'closed' got swallowed.
    life.closeThen = (fn) => {
        const { GLib } = ctx;
        let fired = false;
        let closedId = 0;
        const done = () => {
            if (fired) return;
            fired = true;
            if (closedId) {
                pop.disconnect(closedId); // the fallback path must not leak a handler
                closedId = 0;
            }
            GLib.timeout_add(GLib.PRIORITY_DEFAULT, 90, () => {
                if (life.alive()) fn(); // never fire into a disposed extension (bot)
                return GLib.SOURCE_REMOVE;
            });
        };
        if (!pop.get_visible()) {
            done();
            return;
        }
        closedId = pop.connect('closed', () => done());
        try {
            pop.popdown();
        } catch (e) {
            done();
        }
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 400, () => {
            if (life.alive()) done();
            return GLib.SOURCE_REMOVE;
        });
    };
    btn.set_popover(pop);
    return btn;
}

export function disable() {
    // The Popover is owned by the MenuButton; ctx frees timers/handlers/subprocesses/subs, and
    // life's onCleanup cancels in-flight async ops + kills the pactl-subscribe child.
}
