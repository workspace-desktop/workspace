import { barPopover, positionAway } from '../../popover.js';

// System Control — a GNOME-quick-settings-style panel in one bar button.
//
// enable() returns a single Gtk.MenuButton whose popover holds a set of SECTIONS:
// header (settings placeholder + shutdown), brightness (internal via logind/sysfs +
// external monitors via ddcutil), volume (PipeWire/pactl, with a per-app mixer),
// network (NetworkManager), and media (MPRIS players). Every section is OPTIONAL
// and self-probing: it starts hidden and reveals itself only once its subsystem
// answers, so a machine without e.g. a backlight, ddcutil, PipeWire,
// NetworkManager, or any media player simply shows fewer rows — never a dead
// control and never a blank panel.
//
// Reliability: nothing blocks the GTK main loop — every external call is async
// (Gio.Subprocess.communicate_utf8_async / Gio.DBus async / *_async file I/O). A
// per-instance `life` (a disposed flag + a shared Gio.Cancellable, both armed at
// enable() time) gates every deferred callback, so an async probe that resolves AFTER
// a hot-reload does nothing and acquires nothing — no orphaned pactl-subscribe child,
// no post-dispose widget mutation. Churny per-player MPRIS handlers are connected
// directly and disconnected when the player leaves. A throwing section builder is
// caught and dropped so one broken subsystem can't blank the panel.

import { AUDIO_RESTART, buildAppMixer, sanitizeLabel, watchAudio } from '../../audio-mixer.js';
import { debouncer, isClosedError, lineChild, spawnBounded, throttler } from '../../subprocess.js';
import {
    DAEMON_MISSING, availablePowerProfiles, readPowerProfileProperty, setPowerProfile, watchPowerProfiles,
} from '../../../workspace-settings/lib/power-profiles.js';
import { currentAccentName, desktopAppIconWith, onAccentChange } from '../../../workspace-theme/accent.js';
import { captureIndicators } from '../../../workspace-theme/privacy.js';
import { lockText, watchLock } from '../../../workspace-theme/agent-lock.js';
import { switchStyle } from '../../../workspace-theme/style-switch.js';
import {
    WARMTH as NIGHT_WARMTH, PREVIEW_STEP_MS as NIGHT_PREVIEW_STEP_MS,
    mergeNightLight, statusText as nightLightStatus, scheduleText as nightScheduleText,
} from '../../../workspace-theme/night-light.js';
import { TILING_MODES, tilingModeFor } from '../../../workspace-search/actions.js';
import { Lru as LruCache } from '../../dash-model.js';

export {
    TILING_MODES, tilingModeFor, LruCache,
    NIGHT_WARMTH, NIGHT_PREVIEW_STEP_MS, mergeNightLight, nightLightStatus, nightScheduleText,
};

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

export const tilingModeFrom = (configured) => tilingModeFor({ tilingMode: configured });

// One flyout row per mode the core reports (LayoutKind::mode_str), in the order
// the flyout lists them. The first three and Floating are always shown.
export const TILING_ROWS = [
    ['tiled', 'Tiling'], ['mixed', 'Mixed'], ['chill', 'Chill'], ['mixed-rows', 'Mixed rows'],
    ['rows', 'Rows'], ['monocle', 'Monocle'], ['spiral', 'Spiral'], ['dwindle', 'Dwindle'],
    ['smeary', 'Smeary'], ['smeary-vertical', 'Smeary vertical'], ['rio', 'Rio'],
    ['floating', 'Floating'],
];
const TILING_ROWS_ALWAYS = ['tiled', 'mixed', 'chill', 'floating'];

// What the Tiling pill shows for workspace `active`, from the core's Layouts
// list: `on` for any mode but floating, and `current`, the mode whose flyout row
// carries the check. A missing or unknown entry reads as floating, so the pill
// never shows "on" without a checked row.
export function tilingState(layouts, active) {
    const raw = Array.isArray(layouts) ? layouts[active] : undefined;
    const m = typeof raw === 'string' ? raw.toLowerCase() : '';
    const current = TILING_ROWS.some(([mode]) => mode === m) ? m : 'floating';
    return { on: current !== 'floating', current };
}

// The flyout rows to show: the fixed ones plus the workspace's current mode and
// the mode the toggle turns on, so both can be picked from the list.
export function tilingRowsShown(current, configured) {
    const want = new Set([...TILING_ROWS_ALWAYS, current, configured]);
    return TILING_ROWS.map(([mode]) => mode).filter((mode) => want.has(mode));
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
// the id. Returns a line feeder that answers true when a node or a link was added,
// or a known one was removed. Links count because a stream's links come a moment
// after its node, and both privacy icons depend on where streams read from.
// Clients do not count, because every pw-cli, pw-dump or wpctl run adds and
// removes a Client object, so reacting to those would make the privacy probe
// trigger itself. Past PW_MAX_NODES an added object still triggers but is not
// stored, so its removal does not. A removal of an unknown id cannot trigger
// instead, because a "removed:" block carries no type, and every pw-cli run ends
// with one for its own client, so the probe would trigger itself forever. Opening
// the panel re-reads privacy anyway.
const PW_MAX_NODES = 8192;
export function pwMonGraphEvents() {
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
            const counts = /^\ttype: PipeWire:Interface:(Node|Link)([ (]|$)/.test(line);
            const added = kind === 'added';
            kind = null;
            if (!counts || !added) return false;
            if (nodes.size < PW_MAX_NODES) nodes.add(id);
            return true;
        }
        return false;
    };
}

// Where the stock screencast portal is installed. The Core lets only these
// executables capture the screen (desktop/workspace-core/src/authz.rs).
export const SCREENCAST_PORTAL_EXES = [
    '/usr/lib/xdg-desktop-portal-wlr',
    '/usr/libexec/xdg-desktop-portal-wlr',
];

// Is this process the screencast portal? The same decision the Core makes before
// it lets a client capture the screen (portal_identity_matches in
// desktop/workspace-core/src/authz.rs), free of /proc so the tests can drive it. `peer` holds
// the process's `mountNs` and `exeLink` (its /proc ns/mnt and exe link strings),
// `ownNs` is the bar's own ns/mnt link.
//
// - The process must run in the bar's mount namespace. In another one (Flatpak,
//   bwrap, a container) its exe link names a path in that namespace's tree, where
//   a sandbox can put any binary at /usr/lib/xdg-desktop-portal-wlr, or run the
//   real one with files the bar cannot see.
// - Its exe link must name a stock portal path. A replaced binary reads
//   "... (deleted)" and fails here.
// - `stockIds(path)` describes the file at that path in the bar's tree. It must be
//   a regular file owned by root that neither its group nor others can write, so
//   no user process put it there or rewrote it.
// - `exeIds()` describes the file the process runs. Its device and inode must be
//   the stock file's, which catches a binary swapped at that path since the
//   process started.
//
// The two id readers run only once the namespace and the path matched. Any value
// that is missing or of the wrong type is a no.
export function portalIdentityMatches(peer, ownNs, stockIds, exeIds) {
    if (typeof ownNs !== 'string' || ownNs === '' || peer?.mountNs !== ownNs) return false;
    if (!SCREENCAST_PORTAL_EXES.includes(peer.exeLink)) return false;
    const stock = stockIds(peer.exeLink);
    if (!stock || stock.regular !== true || stock.uid !== 0) return false;
    if (!Number.isInteger(stock.mode) || (stock.mode & 0o022) !== 0) return false;
    const exe = exeIds();
    if (!exe || !Number.isInteger(stock.dev) || !Number.isInteger(stock.ino)) return false;
    return exe.dev === stock.dev && exe.ino === stock.ino;
}

// The facts portalIdentityMatches needs, read from the running system. `gi` holds
// GLib and Gio. `readLink(path)` throws when the link cannot be read; `ids(path)`
// stats the file a path leads to (following /proc's exe link to the running file)
// and gives null when it cannot.
export function procFacts(gi) {
    const { GLib, Gio } = gi;
    const attrs = 'standard::type,unix::device,unix::inode,unix::uid,unix::mode';
    return {
        readLink: (path) => GLib.file_read_link(path),
        ids: (path) => {
            try {
                const info = Gio.File.new_for_path(path).query_info(attrs, Gio.FileQueryInfoFlags.NONE, null);
                return {
                    dev: info.get_attribute_uint32('unix::device'),
                    ino: info.get_attribute_uint64('unix::inode'),
                    uid: info.get_attribute_uint32('unix::uid'),
                    mode: info.get_attribute_uint32('unix::mode'),
                    regular: info.get_file_type() === Gio.FileType.REGULAR,
                };
            } catch (e) {
                return null;
            }
        },
    };
}

// Is `pid` the screencast portal? `facts` comes from procFacts. Every link that
// cannot be read is a no, which leaves the camera icon on: a process that is gone,
// another user's process or a non-dumpable one (the kernel refuses its ns and exe
// links), or a /proc mounted with hidepid that hides it.
export function isScreencastPortalPid(facts, pid) {
    if (!Number.isInteger(pid) || pid <= 0) return false;
    let ownNs, peer;
    try {
        ownNs = facts.readLink('/proc/self/ns/mnt');
        peer = {
            mountNs: facts.readLink(`/proc/${pid}/ns/mnt`),
            exeLink: facts.readLink(`/proc/${pid}/exe`),
        };
    } catch (e) {
        return false;
    }
    return portalIdentityMatches(peer, ownNs, (path) => facts.ids(path), () => facts.ids(`/proc/${pid}/exe`));
}

function parsePwGraph(dump) {
    let objects;
    try {
        // pw-dump prints nothing at all when the graph is empty.
        objects = String(dump).trim() === '' ? [] : JSON.parse(dump);
    } catch (e) {
        return null;
    }
    if (!Array.isArray(objects)) return null;
    const propsOf = (o) => {
        const props = o.info?.props;
        return props && typeof props === 'object' ? props : {};
    };
    const nodes = new Map();
    const clients = new Map();
    const ports = new Map();
    const links = [];
    for (const o of objects) {
        if (!o || typeof o !== 'object' || !Number.isInteger(o.id)) continue;
        if (o.type === 'PipeWire:Interface:Node') nodes.set(o.id, propsOf(o));
        else if (o.type === 'PipeWire:Interface:Client') clients.set(o.id, propsOf(o));
        else if (o.type === 'PipeWire:Interface:Port') ports.set(o.id, propsOf(o));
        else if (o.type === 'PipeWire:Interface:Link' && o.info && typeof o.info === 'object') links.push(o.info);
    }
    return { nodes, clients, ports, links };
}

// The sharing dot already covers the screencast portal. A video stream counts
// as a screen share when every link comes from a portal-owned Video/Source.
// PipeWire takes pipewire.sec.pid from the socket credentials. A missing link
// or an unverified source leaves the camera icon on.
function cameraInGraph({ nodes, clients, links }, isPortalPid) {
    const portalSource = (nodeId) => {
        const node = nodes.get(nodeId);
        if (!node || node['media.class'] !== 'Video/Source') return false;
        const pid = clients.get(node['client.id'])?.['pipewire.sec.pid'];
        return Number.isInteger(pid) && pid > 0 && isPortalPid(pid) === true;
    };
    for (const [id, props] of nodes) {
        if (props['media.class'] !== 'Stream/Input/Video') continue;
        const inputs = links.filter((l) => l['input-node-id'] === id);
        if (inputs.length === 0) return true;
        if (!inputs.every((l) => portalSource(l['output-node-id']))) return true;
    }
    return false;
}

export function cameraInUse(dump, isPortalPid) {
    const graph = parsePwGraph(dump);
    return !graph || cameraInGraph(graph, isPortalPid);
}

const PRIVACY_MAX_DUMP_BYTES = 4 * 1024 * 1024;
const MIC_MAX_APPS = 12;
const MIC_SOURCE_CLASSES = new Set(['Audio/Source', 'Audio/Source/Virtual', 'Audio/Duplex']);

// Follow the links into each recording stream. Sink monitors, including virtual
// sinks, are output ports of a sink node. Stream names and target hints have no
// bearing on the route PipeWire actually connected.
function microphoneApps({ nodes, clients, ports, links }) {
    const apps = new Set();
    for (const link of links) {
        const stream = nodes.get(link['input-node-id']);
        if (stream?.['media.class'] !== 'Stream/Input/Audio') continue;
        // Audio/Source/Virtual covers noise filters such as EasyEffects that sit
        // between the mic and the app. Audio/Duplex is a pro-audio card's
        // combined node. Erring towards showing the icon is the safe side.
        const sourceClass = nodes.get(link['output-node-id'])?.['media.class'];
        if (!MIC_SOURCE_CLASSES.has(sourceClass)) continue;
        const monitor = ports.get(link['output-port-id'])?.['port.monitor'];
        if (monitor === true || monitor === 'true') continue;
        const client = clients.get(stream['client.id']);
        apps.add(sanitizeLabel(stream['application.name'])
            || sanitizeLabel(client?.['application.name'])
            || sanitizeLabel(stream['application.process.binary'])
            || sanitizeLabel(client?.['application.process.binary'])
            || 'Unknown app');
        if (apps.size > MIC_MAX_APPS) return [...apps].slice(0, MIC_MAX_APPS).concat('…');
    }
    return [...apps];
}

export function capturePrivacy(dump, isPortalPid) {
    const graph = parsePwGraph(dump);
    if (!graph) return null;
    return { camera: cameraInGraph(graph, isPortalPid), micApps: microphoneApps(graph) };
}

// What life.onAudioEvent listeners get when `pactl subscribe` starts again after
// it exited, and every AUDIO_POLL_S when there is no pactl to subscribe to.
// Anything could have changed in between, so re-read everything.
const AUDIO_POLL_S = 10;

// `ddcutil detect` walks every I2C bus and takes seconds. Each bar ran it at enable,
// so three screens meant three probes of the same buses at login. Now the first bar
// that needs the answer takes a lock file in $XDG_RUNTIME_DIR/workspace, probes, and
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
        dir = GLib.build_filenamev([GLib.get_user_runtime_dir(), 'workspace']);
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

// A row in a drop-down under a pill or slider: a device, a connection, a mode.
// It is a Gtk.Button whose CSS node is `qsrow` instead of `button`. Themes often
// style `.workspace-menu button` at USER priority, which outranks the bar's own
// styles, and that rule drew every row as a separate pill. The row keeps the
// .qs-sub-row class, so a theme can still restyle rows on purpose.
// Returns { btn, setCurrent, setValue }: setCurrent(on) shows the check and bolds
// the name, setValue(text) shows a quiet value at the right, before the check.
const LONG_ROW_CHARS = 40;
function subRow(ctx, label, { icon = null, current = false } = {}) {
    const { Gtk } = ctx;
    const btn = new Gtk.Button({ css_name: 'qsrow' });
    btn.add_css_class('qs-sub-row');
    const hb = new Gtk.Box({ spacing: 8 });
    if (icon) hb.append(new Gtk.Image({ icon_name: icon, pixel_size: 14, valign: Gtk.Align.CENTER }));
    // Long device names wrap to a second line, and only then get an ellipsis.
    // width_chars and max_width_chars of 1 let the row's width decide where the
    // line breaks instead of the text's own length.
    const name = new Gtk.Label({
        label,
        use_markup: false,
        xalign: 0,
        hexpand: true,
        wrap: true,
        wrap_mode: 2, // Pango.WrapMode.WORD_CHAR
        lines: 2,
        ellipsize: 3, // Pango.EllipsizeMode.END
        width_chars: 1,
        max_width_chars: 1,
    });
    if (label.length > LONG_ROW_CHARS) btn.set_tooltip_text(label);
    hb.append(name);
    const check = new Gtk.Image({ icon_name: 'object-select-symbolic', pixel_size: 14, valign: Gtk.Align.CENTER });
    check.add_css_class('qs-check');
    hb.append(check);
    btn.set_child(hb);
    const setCurrent = (on) => {
        check.set_visible(on);
        if (on) btn.add_css_class('qs-current');
        else btn.remove_css_class('qs-current');
    };
    setCurrent(current);
    let value = null;
    const setValue = (text) => {
        if (!value && text) {
            value = new Gtk.Label({ xalign: 1 });
            value.add_css_class('qs-sub-value');
            hb.insert_child_after(value, name);
        }
        value?.set_label(text || '');
        value?.set_visible(Boolean(text));
    };
    return { btn, setCurrent, setValue };
}

// "power-saver" as "Power saver".
function powerModeName(id) {
    const name = id.replaceAll('-', ' ');
    return name.charAt(0).toUpperCase() + name.slice(1);
}

// The hover text of a tile that is a plain switch.
function switchTip(btn, name, on) {
    btn.set_tooltip_text(on ? `${name} is on. Click to turn off.` : `${name} is off. Click to turn on.`);
}

// The "… settings" row at the end of a drop-down, under a thin line.
// Pass `life` for a drop-down that is rebuilt on every refresh: its handler
// then goes with the row instead of piling up in ctx until the bar unloads.
function appendSubLink(ctx, box, label, onClicked, life = null) {
    const sep = new ctx.Gtk.Separator();
    sep.add_css_class('qs-sub-sep');
    box.append(sep);
    const { btn } = subRow(ctx, label);
    btn.add_css_class('qs-sub-link');
    if (life) {
        btn.connect('clicked', () => {
            if (!life.alive()) return;
            onClicked();
        });
    } else {
        ctx.connect(btn, 'clicked', onClicked);
    }
    box.append(btn);
}

// --- header: title + settings placeholder + shutdown ----------------------------

function buildHeader(ctx, life) {
    const { Gtk } = ctx;
    const row = new Gtk.Box({ spacing: 6 });
    const title = new Gtk.Label({ label: 'System', xalign: 0, hexpand: true });
    title.add_css_class('heading');
    row.append(title);

    // Settings — opens workspace-settings (unique GApplication: a plain spawn shows or
    // raises the resident instance). The wrapper script resolves via WORKSPACE_ROOT
    // (the supervisor exports it) with an in-tree fallback.
    const settingsBtn = new Gtk.Button({ icon_name: 'emblem-system-symbolic', has_frame: false });
    settingsBtn.add_css_class('qs-round');
    settingsBtn.set_tooltip_text('Settings');
    settingsBtn.update_property([Gtk.AccessibleProperty.LABEL], ['Settings']);
    settingsBtn.connect('clicked', () => {
        life.close(); // out of the way of the window it opens
        openSettingsPage(ctx);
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
        // Ask the Core to open workspace-shot — the Core must spawn it so it inherits the
        // private control fd captures flow over. Spawning run-shot.sh ourselves would
        // give workspace-shot no control channel (and no way to capture).
        ctx.Gio.DBus.session.call(
            'org.workspacedesktop.Core',
            '/org/workspacedesktop/Core',
            'org.workspacedesktop.Core1',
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
    // secure system modal (Core1.Confirm → workspace-prompt, un-spoofable + input-isolated),
    // never an inline popover. Suspend needs no confirm (it's fully recoverable).
    const power = new Gtk.Button({ icon_name: 'system-shutdown-symbolic', has_frame: false });
    power.add_css_class('qs-round');
    power.set_tooltip_text('Power');
    power.update_property([Gtk.AccessibleProperty.LABEL], ['Power']);
    const menu = barPopover(Gtk);
    menu.add_css_class('workspace-menu');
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
        const title = new Gtk.Label({ label: 'Power', xalign: 0 });
        title.add_css_class('qs-power-title');
        head.append(title);
        mbox.append(head);
    }

    const run = (action) => {
        if (action === 'lock') {
            ctx.core.LockRemote((_result, err) => {
                if (err) ctx.logError(err, 'Could not lock the screen');
            });
        } else if (action === 'exit') {
            try {
                // ctx.core is the org.workspacedesktop.Core1 proxy; Quit stops the compositor, which the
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
    addAction('Lock', 'lock', false, '');
    addAction('Suspend', 'Suspend', false, '');
    addAction('Restart…', 'Reboot', true, 'Restart the computer.');
    addAction('Power off…', 'PowerOff', true, 'Shut down the computer.');
    mbox.append(new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL }));
    addAction('Log out…', 'exit', true, 'End your session and return to the login screen.');

    menu.set_child(mbox);
    ctx.connect(power, 'clicked', () => menu.popup());
    life.onCleanup(() => menu.unparent());
    row.append(power);

    return row; // always visible
}

// --- volume: PipeWire via pactl -------------------------------------------------

function buildVolume(ctx, life) {
    const { Gtk, GLib } = ctx;
    const SINK = '@DEFAULT_SINK@';
    const SOURCE = '@DEFAULT_SOURCE@';
    const box = section(ctx);
    box.add_css_class('qs-volume');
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
    // The row sits on the panel with no card of its own: a sheet around a
    // slider looks like a tile that is switched off. Its flyout is the same
    // panel the tiles open, so the row does not move or change when it opens.
    const audioRow = (iconName, mutedIcon, dir) => {
        const { row, scale, icon } = sliderRow(ctx, iconName);
        // A bare arrow with no background in any state: it turns to point down
        // while the flyout is open (CSS in bar.js). The `qschev` node name keeps
        // a theme's `button` rules from drawing a pill behind it, the same
        // reason rows are `qsrow` (see subRow).
        const chev = new Gtk.ToggleButton({ css_name: 'qschev', icon_name: 'go-next-symbolic' });
        chev.add_css_class('qs-audio-chev');
        row.append(chev);
        const card = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        card.add_css_class('qs-audio-card');
        const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        const rev = new Gtk.Revealer({
            transition_type: Gtk.RevealerTransitionType.SLIDE_DOWN,
            transition_duration: 160,
        });
        const pad = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
        pad.add_css_class('qs-sub');
        rev.set_child(pad);
        card.append(row);
        card.append(rev);

        // The output drop-down has two pages behind an "Outputs | Apps" switch: the
        // device list, and the per-app mixer. The microphone keeps the plain list.
        let mixer = null;
        let showApps = () => false;
        if (dir === 'sink') {
            // One full-width track, the chosen tab raised. The tabs use the `qstab`
            // node name for the same reason rows use `qsrow` (see subRow).
            const seg = new Gtk.Box({ homogeneous: true });
            seg.add_css_class('qs-seg');
            const outputsBtn = new Gtk.ToggleButton({ css_name: 'qstab', label: 'Outputs', active: true });
            const appsBtn = new Gtk.ToggleButton({ css_name: 'qstab', label: 'Apps', group: outputsBtn });
            seg.append(outputsBtn);
            seg.append(appsBtn);
            const stack = new Gtk.Stack({
                transition_type: Gtk.StackTransitionType.CROSSFADE,
                transition_duration: 120,
                hhomogeneous: true,
                vhomogeneous: false,
                interpolate_size: true,
            });
            showApps = () => life.isOpen() && chev.get_active() && appsBtn.get_active();
            mixer = buildAppMixer(ctx, { compact: true });
            life.onAudioEvent(mixer.audioEvent);
            life.onClose(() => mixer.setActive(false));
            life.onCleanup(() => mixer.setActive(false));
            stack.add_named(list, 'outputs');
            stack.add_named(mixer.widget, 'apps');
            pad.append(seg);
            pad.append(stack);
            ctx.connect(appsBtn, 'toggled', () => {
                const apps = appsBtn.get_active();
                stack.set_visible_child_name(apps ? 'apps' : 'outputs');
                mixer.setActive(showApps());
                if (!apps && life.isOpen() && chev.get_active()) refreshDevices();
            });
        } else {
            pad.append(list);
        }
        const refreshPage = () => {
            mixer?.setActive(showApps());
            if (!showApps()) refreshDevices();
        };
        ctx.connect(chev, 'toggled', () => {
            rev.set_reveal_child(chev.get_active());
            if (chev.get_active()) refreshPage();
            else mixer?.setActive(false);
        });

        const wpSection = dir === 'sink' ? 'Sinks' : 'Sources';
        const refreshDevices = () => spawn(ctx, life, ['wpctl', 'status'], (ok, out) => {
            if (!ok || !life.alive()) return;
            const devices = parseDevices(out, wpSection);
            for (let c = list.get_first_child(); c; c = list.get_first_child()) list.remove(c);
            for (const d of devices) {
                const { btn: b } = subRow(ctx, d.name, { current: d.isDefault });
                b.connect('clicked', () => {
                    if (!life.alive()) return;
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
                    card.set_visible(true);
                } else if (dir === 'source') {
                    card.set_visible(false); // no microphone at all: no dead slider, and no open flyout left behind
                    chev.set_active(false);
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
        return { card, refresh, refreshDevices, refreshPage };
    };

    const out = audioRow('audio-volume-high-symbolic', 'audio-volume-muted-symbolic', 'sink');
    const mic = audioRow('audio-input-microphone-symbolic', 'microphone-sensitivity-muted-symbolic', 'source');
    box.append(out.card);
    box.append(mic.card);

    const refresh = () => {
        out.refresh();
        mic.refresh();
    };
    life.onOpen(refresh);
    life.onOpen(() => {
        out.refreshPage(); // the device list, or the Apps page when that is showing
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
//
// One card per player: artwork, title, artist, app name, a seek bar and the
// transport buttons. Every value comes from an arbitrary session app, so each
// one is type checked before use and a wrong type falls back to a default.

const MPRIS_PREFIX = 'org.mpris.MediaPlayer2.';
const MPRIS_NS = 'org.mpris.MediaPlayer2'; // arg0 namespace match (NO trailing dot)
const MPRIS_PATH = '/org/mpris/MediaPlayer2';
const ROOT_IFACE = 'org.mpris.MediaPlayer2';
const PLAYER_IFACE = 'org.mpris.MediaPlayer2.Player';
const NO_TRACK = '/org/mpris/MediaPlayer2/TrackList/NoTrack';
const MPRIS_CALL_MS = 5000;

// Any app can own any number of org.mpris names. Past MAX_PLAYERS the rest wait
// for a free slot, so a flood of names cannot grow the panel or the proxy count.
export const MAX_PLAYERS = 8;
const MAX_WAITING = 64;
const NAME_COALESCE_MS = 50;
// Labels ellipsize, but a megabyte title would still cost a full Pango layout.
const MAX_TEXT_CHARS = 300;
// A track longer than this (about 115 days) is a broken length, not a track.
const MAX_LENGTH_US = 1e13;

// Artwork. ART_SIZE is the thumbnail side in logical pixels; the decode is
// ART_SIZE times the scale factor, cropped square.
const ART_SIZE = 56;
export const ART_MAX_BYTES = 5 * 1024 * 1024;
// A 5 MB PNG can describe a gigapixel image. Headers past this are refused.
// gdk-pixbuf with glycin decodes the whole image before it scales, so this also
// bounds the decode buffer: 36 MB at 4 bytes per pixel. Bought album art is
// often 3000 x 3000.
export const ART_MAX_PIXELS = 3000 * 3000;
// Once the decodes since the last collection pass this many pixels, the JS GC
// runs (see decodeQueued).
const ART_GC_BUDGET_PIXELS = 8 * 1000 * 1000;
const ART_DEADLINE_MS = 15000;
const ART_MAX_REDIRECTS = 5;
const ART_REDIRECTS = [301, 302, 303, 307, 308];
// File reads that may run at once. A FIFO pins its slot (see readFileGated).
const ART_FILE_SLOTS = 2;
// Decodes that may still run past their deadline before no new one starts.
const ART_OVERDUE_DECODES = 1;
const ART_CACHE_ENTRIES = 6;
const MAX_URL_CHARS = 4096;
const ART_USER_AGENT = 'Workspace-shell';
// How far into a JPEG the strict marker walk looks for the first frame header.
const JPEG_SCAN_BYTES = 64 * 1024;
// At most this many artist names are read from xesam:artist.
const MAX_ARTISTS = 16;
// A /proc/<pid>/cgroup bigger than this is not read.
const CGROUP_MAX_BYTES = 16384;
const DESKTOP_ID_RE = /^[A-Za-z0-9][A-Za-z0-9._-]{0,200}$/;
export const DESKTOP_INFO_CACHE_ENTRIES = 64;
const desktopInfoCaches = new WeakMap();

// "1:05", "12:00" or "1:02:03" for a time in microseconds. Anything that is
// not a finite number above zero gives "0:00".
export function fmtMediaTime(us) {
    const n = Number(us);
    const s = Number.isFinite(n) && n > 0 ? Math.floor(n / 1e6) : 0;
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const ss = String(s % 60).padStart(2, '0');
    return h > 0 ? `${h}:${String(m).padStart(2, '0')}:${ss}` : `${m}:${ss}`;
}

// 'file', 'http' (for http and https) or null. Every other scheme is refused,
// and so are URLs with user info (no credentials leave the bar) or controls.
// A file URL must name a local absolute path.
export function artUrlScheme(url) {
    if (typeof url !== 'string' || url.length === 0 || url.length > MAX_URL_CHARS) return null;
    if (/[\x00-\x20\x7f]/.test(url)) return null;
    const m = /^([A-Za-z][A-Za-z0-9+.-]*):\/\/([^/?#]*)(.*)$/.exec(url);
    if (!m || m[2].includes('@')) return null;
    const scheme = m[1].toLowerCase();
    if (scheme === 'file')
        return (m[2] === '' || m[2].toLowerCase() === 'localhost') && m[3].startsWith('/') ? 'file' : null;
    if (scheme === 'http' || scheme === 'https') return m[2] !== '' ? 'http' : null;
    return null;
}

// The URL a redirect from `url` leads to, or null: it passes the same check as the
// first URL, and https never goes back to http.
export function artRedirect(GLib, url, location) {
    if (!location) return null;
    try {
        const next = GLib.Uri.resolve_relative(url, location, GLib.UriFlags.ENCODED);
        if (artUrlScheme(next) !== 'http') return null;
        return /^https:/i.test(url) && !/^https:/i.test(next) ? null : next;
    } catch (e) {
        return null;
    }
}

// 'blocked', 'local' or 'public' for an IP address string. Blocked: unspecified,
// link-local, multicast, and other addresses no art server has (0.0.0.0/8,
// 240.0.0.0/4, the rest of ::/96). Local: loopback, RFC 1918, 100.64.0.0/10,
// fc00::/7 and fec0::/10. IPv4 inside IPv6 (::ffff:0:0/96, 64:ff9b::/96) is
// judged as IPv4. Anything that does not parse is blocked.
export function artAddressClass(addr) {
    if (typeof addr !== 'string' || addr.length > 64) return 'blocked';
    const v4 = parseIPv4(addr);
    if (v4) return ipv4Class(v4);
    const b = parseIPv6(addr);
    if (!b) return 'blocked';
    const zero = (from, to) => b.slice(from, to).every((x) => x === 0);
    if (zero(0, 10) && b[10] === 0xff && b[11] === 0xff) return ipv4Class(b.slice(12));
    if (b[0] === 0 && b[1] === 0x64 && b[2] === 0xff && b[3] === 0x9b && zero(4, 12)) return ipv4Class(b.slice(12));
    if (zero(0, 12)) return zero(12, 15) && b[15] === 1 ? 'local' : 'blocked';
    if (b[0] === 0xff) return 'blocked';
    if (b[0] === 0xfe && (b[1] & 0xc0) === 0x80) return 'blocked';
    if (b[0] === 0xfe && (b[1] & 0xc0) === 0xc0) return 'local';
    if ((b[0] & 0xfe) === 0xfc) return 'local';
    return 'public';
}

function ipv4Class([a, b]) {
    if (a === 0 || a >= 224 || (a === 169 && b === 254)) return 'blocked';
    if (a === 127 || a === 10 || (a === 172 && b >= 16 && b < 32) || (a === 192 && b === 168) ||
        (a === 100 && b >= 64 && b < 128))
        return 'local';
    return 'public';
}

// Four bytes for a dotted quad, or null.
// A part with a leading zero is refused: glibc reads "010" as octal.
const IPV4_RE = /^(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,2})\.(0|[1-9]\d{0,2})$/;
function parseIPv4(s) {
    const m = IPV4_RE.exec(s);
    if (!m) return null;
    const b = m.slice(1).map(Number);
    return b.every((n) => n <= 255) ? b : null;
}

// Sixteen bytes for an IPv6 address (a zone id after % is dropped), or null.
function parseIPv6(s) {
    let str = s.toLowerCase().replace(/%.*$/, '');
    const last = str.lastIndexOf(':');
    if (last < 0) return null;
    if (str.includes('.', last)) {
        const v4 = parseIPv4(str.slice(last + 1));
        if (!v4) return null;
        str = `${str.slice(0, last + 1)}${((v4[0] << 8) | v4[1]).toString(16)}:${((v4[2] << 8) | v4[3]).toString(16)}`;
    }
    const halves = str.split('::');
    if (halves.length > 2) return null;
    const groups = (h) => (h === '' ? [] : h.split(':'));
    const head = groups(halves[0]);
    const tail = halves.length === 2 ? groups(halves[1]) : [];
    const fill = 8 - head.length - tail.length;
    if (halves.length === 1 ? fill !== 0 : fill < 1) return null;
    const all = [...head, ...new Array(halves.length === 2 ? fill : 0).fill('0'), ...tail];
    if (!all.every((g) => /^[0-9a-f]{1,4}$/.test(g))) return null;
    const out = [];
    for (const g of all) {
        const n = parseInt(g, 16);
        out.push(n >> 8, n & 0xff);
    }
    return out;
}

// True when the host of an http(s) URL names this machine or the local network:
// a loopback or private address (see artAddressClass), localhost, a name of one
// label, or a name under .localhost, .local, .lan, .home.arpa or .internal. Art
// from such a URL may come from a LAN server. Art from any other URL may not
// reach a loopback or private address, by redirect or by DNS.
export function artUrlHostIsLocal(url) {
    const m = /^[A-Za-z][A-Za-z0-9+.-]*:\/\/([^/?#]*)/.exec(typeof url === 'string' ? url : '');
    if (!m) return false;
    const v6 = /^\[([^\]]*)\]/.exec(m[1]);
    const host = (v6 ? v6[1] : m[1].replace(/:\d*$/, '')).toLowerCase().replace(/\.$/, '');
    if (v6 || /^[\d.]+$/.test(host)) return artAddressClass(host) === 'local';
    if (!/^[a-z0-9_-]+(\.[a-z0-9_-]+)*$/.test(host)) return false;
    return !host.includes('.') || /(^|\.)(localhost|local|lan|home\.arpa|internal)$/.test(host);
}

// True when a /proc/<pid>/cgroup text puts the process in a snap unit
// (snap.<name>.<app>...). The text after the second colon of a line is a path,
// so every unit name in it follows a slash.
export function cgroupIsSnap(text) {
    return /\/snap\.[^/\n]/.test(text);
}

// True when the cgroup text puts the process in a Flatpak app unit
// (app-flatpak-<id>-<n>.scope), the rule workspace-core's authz uses too. This also
// catches an xdg-dbus-proxy that a Flatpak runs for its bus connection: that is
// the PID the bus reports, and it can run outside the app's own sandbox.
export function cgroupIsFlatpak(text) {
    return /\/app-flatpak-[^/\n]/.test(text);
}

// Whether the bar may fetch http(s) art for a player, from what the sandbox
// check read (null for a read that failed): the player's PID before and after
// the file reads, the id of its root directory and of the bar's own, the
// targets of its /proc/<pid>/ns/mnt and ns/net links and of the bar's own
// (a player with no network of its own must not borrow the bar's), whether
// /.flatpak-info exists in its root ('present', 'absent' or null), and its
// cgroup text. Only a complete set of reads that shows no sandbox says yes.
// A sandboxed app with no network permission could otherwise make the bar
// send a GET to any URL it likes.
export function webArtAllowed({ pid, pidAfter, root, ownRoot, mntNs, ownMntNs, netNs, ownNetNs, flatpakInfo, cgroup }) {
    if (!Number.isInteger(pid) || pid <= 0 || pidAfter !== pid) return false;
    if (typeof root !== 'string' || root === '' || root !== ownRoot) return false;
    if (typeof mntNs !== 'string' || mntNs === '' || mntNs !== ownMntNs) return false;
    if (typeof netNs !== 'string' || netNs === '' || netNs !== ownNetNs) return false;
    if (flatpakInfo !== 'absent') return false;
    return typeof cgroup === 'string' && !cgroupIsSnap(cgroup) && !cgroupIsFlatpak(cgroup);
}

// playerctld relays the metadata of other players from a host process, so a
// sandboxed player's URL would pass its check.
const MPRIS_RELAY = 'org.mpris.MediaPlayer2.playerctld';

// The art URL a card may load for player p: file art always, http(s) art only
// once the sandbox check said yes for this player, and never through a relay.
export function mediaArtUrl(p) {
    const scheme = artUrlScheme(p.artUrl);
    if (scheme === 'file') return p.artUrl;
    const relay = p.busName === MPRIS_RELAY || (typeof p.busName === 'string' && p.busName.startsWith(`${MPRIS_RELAY}.`));
    return scheme === 'http' && p.webArt === true && !relay ? p.artUrl : '';
}

// Playing players first, then paused ones, then the rest, each group in the
// order the players appeared. Takes and returns { status, seq } objects.
export function orderPlayers(players) {
    const rank = (s) => (s === 'Playing' ? 0 : s === 'Paused' ? 1 : 2);
    return [...players].sort((a, b) => rank(a.status) - rank(b.status) || a.seq - b.seq);
}

// Hide a stopped player with no metadata or play action.
export function playerHasContent({ canPlay, status, hasMetadata }) {
    return canPlay !== false || status !== 'Stopped' || !!hasMetadata;
}

// The position at `now` (microseconds, monotonic) for a position `pos` read at
// `at`, moving at `rate` while playing (a negative rate plays backwards),
// clamped to zero and to the track length when known.
export function extrapolatePosition({ pos, at, rate, playing, length }, now) {
    let p = Number.isFinite(pos) && pos > 0 ? pos : 0;
    if (playing && Number.isFinite(rate) && rate !== 0 && now > at) p = Math.max(0, p + (now - at) * rate);
    return length > 0 ? Math.min(p, length) : p;
}

// { format, width, height } from a PNG, JPEG, GIF or WebP header, or null for
// anything else. SVG and other formats are refused before any decoder sees them.
export function sniffImageSize(b) {
    if (!(b instanceof Uint8Array) || b.length < 10) return null;
    const be16 = (i) => (b[i] << 8) | b[i + 1];
    const le16 = (i) => b[i] | (b[i + 1] << 8);
    const le24 = (i) => b[i] | (b[i + 1] << 8) | (b[i + 2] << 16);
    const be32 = (i) => b[i] * 0x1000000 + ((b[i + 1] << 16) | (b[i + 2] << 8) | b[i + 3]);
    const tag = (i) => String.fromCharCode(b[i], b[i + 1], b[i + 2], b[i + 3]);
    const out = (format, width, height) => (width > 0 && height > 0 ? { format, width, height } : null);

    if (b.length >= 24 && b[0] === 0x89 && tag(1) === 'PNG\r' && b[5] === 0x0a && b[6] === 0x1a && b[7] === 0x0a)
        return tag(12) === 'IHDR' ? out('png', be32(16), be32(20)) : null;
    if (tag(0) === 'GIF8' && (b[4] === 0x37 || b[4] === 0x39) && b[5] === 0x61)
        return out('gif', le16(6), le16(8));
    if (b[0] === 0xff && b[1] === 0xd8) {
        // Start of frame: every 0xC0..0xCF except DHT (C4), JPG (C8) and DAC (CC).
        const isSof = (m) => m >= 0xc0 && m <= 0xcf && m !== 0xc4 && m !== 0xc8 && m !== 0xcc;
        // [width, height] of a frame header at i that a decoder would accept
        // (a length that matches the component count, inside the buffer), or null.
        const frame = (i) => {
            if (i + 10 > b.length) return null;
            const len = be16(i + 2);
            const nf = b[i + 9];
            if (nf < 1 || len !== 8 + 3 * nf || i + 2 + len > b.length || b[i + 4] < 1 || b[i + 4] > 16) return null;
            const w = be16(i + 7);
            const h = be16(i + 5);
            return w > 0 && h > 0 ? [w, h] : null;
        };
        // A strict walk to the first frame header. libjpeg skips junk between
        // markers (FF 00 among it), so a file could hide its real frame header
        // behind a fake one; anything but well formed segments is refused. The
        // first frame header sits well inside the first 64 KiB of a real file,
        // and a fill-byte flood stops there.
        const end = Math.min(b.length, JPEG_SCAN_BYTES);
        let i = 2;
        let first = null;
        while (i + 3 < end) {
            if (b[i] !== 0xff) return null;
            const m = b[i + 1];
            if (m === 0xff) {
                i += 1; // fill byte
                continue;
            }
            // Junk, TEM, RSTn, a second SOI, image end or scan data before a frame header.
            if (m === 0x00 || m === 0x01 || (m >= 0xd0 && m <= 0xda)) return null;
            const len = be16(i + 2);
            if (len < 2 || i + 2 + len > b.length) return null;
            if (isSof(m)) {
                first = frame(i);
                break;
            }
            i += 2 + len;
        }
        if (!first) return null;
        // Decoders differ in which frame header they use, so every one in the
        // file counts and the largest is the size. The scan is bounded by
        // ART_MAX_BYTES, the most any load reads. A plain loop: indexOf(0xff)
        // costs a call per FF and took 90 to 130 ms on 5 MB of FF 00 pairs,
        // this loop at most about 15 ms on every pattern measured in gjs.
        let [w, h] = first;
        const stop = Math.min(b.length, ART_MAX_BYTES) - 9;
        for (let j = i + 2; j < stop; j++) {
            if (b[j] !== 0xff) continue;
            const m = b[j + 1];
            if (m < 0xc0 || m > 0xcf || m === 0xc4 || m === 0xc8 || m === 0xcc) continue;
            // frame(j), inline: a call per candidate doubled the worst case in gjs.
            const nf = b[j + 9];
            if (nf < 1 || b[j + 2] !== (8 + 3 * nf) >> 8 || b[j + 3] !== ((8 + 3 * nf) & 0xff)) continue;
            if (b[j + 4] < 1 || b[j + 4] > 16 || j + 10 + 3 * nf > b.length) continue;
            const fw = (b[j + 7] << 8) | b[j + 8];
            const fh = (b[j + 5] << 8) | b[j + 6];
            if (fw * fh > w * h) {
                w = fw;
                h = fh;
            }
        }
        return out('jpeg', w, h);
    }
    if (b.length >= 30 && tag(0) === 'RIFF' && tag(8) === 'WEBP') {
        const kind = tag(12);
        if (kind === 'VP8 ') return out('webp', le16(26) & 0x3fff, le16(28) & 0x3fff);
        if (kind === 'VP8L') {
            if (b[20] !== 0x2f) return null;
            const bits = (b[21] | (b[22] << 8) | (b[23] << 16) | (b[24] << 24)) >>> 0;
            return out('webp', (bits & 0x3fff) + 1, ((bits >>> 14) & 0x3fff) + 1);
        }
        if (kind === 'VP8X') return out('webp', le24(24) + 1, le24(27) + 1);
    }
    return null;
}

// The decode size for a w x h image shown in a `target` pixel square: the short
// side becomes `target` and the square crops the rest. Never scales up.
export function artDecodeSize(w, h, target) {
    const s = Math.min(1, target / Math.min(w, h));
    return [Math.max(1, Math.round(w * s)), Math.max(1, Math.round(h * s))];
}

// One line of label text: a string, trimmed, without line breaks, and capped.
// The string is cut before it is cleaned, so a huge one costs no more than a
// short one; the slack leaves room for whitespace the cleaning drops.
function clampText(s) {
    if (typeof s !== 'string') return '';
    let t = s.slice(0, MAX_TEXT_CHARS * 2).replace(/[\r\n\t]+/g, ' ').trim();
    if (t.length > MAX_TEXT_CHARS) t = t.slice(0, MAX_TEXT_CHARS);
    if (/[\uD800-\uDBFF]$/.test(t)) t = t.slice(0, -1); // half a surrogate pair
    return t;
}

const NUMERIC_TYPES = new Set(['x', 't', 'i', 'u', 'n', 'q', 'd']);
function variantNumber(v) {
    if (!v || !NUMERIC_TYPES.has(v.get_type_string())) return null;
    let n = v.unpack();
    if (typeof n === 'bigint') n = Number(n);
    return typeof n === 'number' && Number.isFinite(n) ? n : null;
}

// The Player interface properties from a proxy's cache. A missing or mistyped
// value takes a default: controls on (the old panel always showed them),
// seeking off.
function readPlayerProps(GLib, proxy) {
    const get = (name, type) => {
        const v = proxy.get_cached_property(name);
        return v && v.get_type_string() === type ? v : null;
    };
    const bool = (name, dflt) => {
        const v = get(name, 'b');
        return v ? v.get_boolean() : dflt;
    };
    const st = get('PlaybackStatus', 's')?.get_string()[0];
    const rate = variantNumber(proxy.get_cached_property('Rate'));
    const meta = get('Metadata', 'a{sv}');
    const field = (key) => meta?.lookup_value(key, null) ?? null;
    const text = (key) => {
        const v = field(key);
        return v && v.get_type_string() === 's' ? clampText(v.get_string()[0]) : '';
    };
    let artists = '';
    const a = field('xesam:artist');
    if (a?.get_type_string() === 'as') {
        // Only the first MAX_ARTISTS names are unpacked, however long the list.
        const names = [];
        for (let i = 0; i < Math.min(a.n_children(), MAX_ARTISTS); i++) names.push(clampText(a.get_child_value(i).get_string()[0]));
        artists = clampText(names.filter(Boolean).join(', '));
    }
    else if (a?.get_type_string() === 's') artists = clampText(a.get_string()[0]);
    let trackId = null;
    const tv = field('mpris:trackid');
    const tid = tv && (tv.get_type_string() === 'o' || tv.get_type_string() === 's') ? tv.get_string()[0] : null;
    if (tid && tid !== NO_TRACK && GLib.Variant.is_object_path(tid)) trackId = tid;
    const len = variantNumber(field('mpris:length'));
    const art = field('mpris:artUrl');
    const artUrl = art?.get_type_string() === 's' ? art.get_string()[0] : '';
    const canControl = bool('CanControl', true);
    return {
        status: st === 'Playing' || st === 'Paused' ? st : 'Stopped',
        hasMetadata: (meta?.n_children() ?? 0) > (tid === NO_TRACK ? 1 : 0),
        // MPRIS allows a negative Rate for players that play backwards.
        rate: rate !== null && rate >= -64 && rate <= 64 ? rate : 1,
        title: text('xesam:title'),
        artists,
        trackId,
        length: len !== null && len > 0 && len < MAX_LENGTH_US ? Math.round(len) : 0,
        artUrl: artUrlScheme(artUrl) ? artUrl : '',
        canControl,
        canPlay: canControl && bool('CanPlay', !!(st || meta)),
        canPause: canControl && bool('CanPause', true),
        canGoNext: canControl && bool('CanGoNext', true),
        canGoPrevious: canControl && bool('CanGoPrevious', true),
        canSeek: canControl && bool('CanSeek', false),
    };
}

// A Promise for one Gio async call: start(cb) begins it, and cb(finish) makes
// the callback that resolves with finish(source, result) or rejects with its error.
const gioAsync = (start) => new Promise((resolve, reject) => {
    try {
        start((finish) => (src, res) => {
            try {
                resolve(finish(src, res));
            } catch (e) {
                reject(e);
            }
        });
    } catch (e) {
        reject(e);
    }
});

function busConnectionPid({ Gio, GLib }, life, unique) {
    return gioAsync((cb) => Gio.DBus.session.call('org.freedesktop.DBus', '/org/freedesktop/DBus',
        'org.freedesktop.DBus', 'GetConnectionUnixProcessID', new GLib.Variant('(s)', [unique]),
        new GLib.VariantType('(u)'), Gio.DBusCallFlags.NONE, MPRIS_CALL_MS, life.cancel,
        cb((c, r) => c.call_finish(r).get_child_value(0).get_uint32())));
}

// Returns check(uniqueName), a Promise of true when the process behind that bus
// connection is not in a Flatpak or Snap sandbox (see webArtAllowed), false
// when it is or when any read fails. Everything is async and runs once per
// player. The PID is asked for again after the /proc reads: an answer that
// still matches means the connection was alive after the reads, so the PID had
// not been given to another process. One race is left: a process that hands its
// bus socket to a child and exits, after which a host process gets its PID.
// That is accepted. `procDir` exists for the tests.
function sandboxCheck(ctx, life, procDir) {
    const { Gio, GLib } = ctx;
    const quiet = (pr) => pr.catch(() => null);
    const pidOf = (unique) => busConnectionPid(ctx, life, unique);
    const query = (path, attr, flags = Gio.FileQueryInfoFlags.NONE) => gioAsync((cb) => Gio.File.new_for_path(path)
        .query_info_async(attr, flags, GLib.PRIORITY_LOW, life.cancel, cb((f, r) => f.query_info_finish(r))));
    const rootId = (path) => quiet(query(path, 'id::file').then((i) => i.get_attribute_string('id::file')));
    const nsLink = (path) => quiet(query(path, 'standard::symlink-target', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS)
        .then((i) => i.get_symlink_target()));
    const flatpakInfo = (path) => query(path, 'standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS)
        .then(() => 'present', (e) => (e?.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND) ? 'absent' : null));
    const readSmall = async (path) => {
        const stream = await gioAsync((cb) => Gio.File.new_for_path(path).read_async(GLib.PRIORITY_LOW, life.cancel,
            cb((f, r) => f.read_finish(r))));
        try {
            const parts = [];
            let total = 0;
            for (;;) {
                const b = await gioAsync((cb) => stream.read_bytes_async(4096, GLib.PRIORITY_LOW, life.cancel,
                    cb((s, r) => s.read_bytes_finish(r))));
                if (b.get_size() === 0) break;
                total += b.get_size();
                if (total > CGROUP_MAX_BYTES) return null;
                parts.push(b.toArray());
            }
            const out = new Uint8Array(total);
            let o = 0;
            for (const part of parts) {
                out.set(part, o);
                o += part.length;
            }
            return new TextDecoder().decode(out);
        } finally {
            try {
                stream.close_async(GLib.PRIORITY_LOW, null, (s, r) => {
                    try {
                        s.close_finish(r);
                    } catch (e) { /* already closed */ }
                });
            } catch (e) { /* already closed */ }
        }
    };
    let ownRoot = null; // the bar's own root id, kept once read
    let ownMnt = null; // the bar's own mount namespace, kept once read
    let ownNet = null; // the bar's own network namespace, kept once read
    return async (unique) => {
        if (!unique) return false;
        const pid = await quiet(pidOf(unique));
        if (!life.alive() || !Number.isInteger(pid) || pid <= 0) return false;
        const dir = `${procDir}/${pid}`;
        const [own, ownNs, ownNetNs, root, ns, netNs, fp, cgroup] = await Promise.all([
            ownRoot ?? rootId(`${procDir}/self/root`),
            ownMnt ?? nsLink(`${procDir}/self/ns/mnt`),
            ownNet ?? nsLink(`${procDir}/self/ns/net`),
            rootId(`${dir}/root`),
            nsLink(`${dir}/ns/mnt`),
            nsLink(`${dir}/ns/net`),
            flatpakInfo(`${dir}/root/.flatpak-info`),
            quiet(readSmall(`${dir}/cgroup`)),
        ]);
        if (own) ownRoot = own;
        if (ownNs) ownMnt = ownNs;
        if (ownNetNs) ownNet = ownNetNs;
        if (!life.alive()) return false;
        const pidAfter = await quiet(pidOf(unique));
        return webArtAllowed({ pid, pidAfter, root, ownRoot: own, mntNs: ns, ownMntNs: ownNs, netNs, ownNetNs,
            flatpakInfo: fp, cgroup });
    };
}

// Tracks the session's MPRIS players and calls on.added(p), on.changed(p) and
// on.removed(p) with one handle per player. A handle carries the type checked
// state (see readPlayerProps, plus identity, desktopEntry and canRaise from the
// root interface) and the actions call, activate, raise, seekTo and refreshPosition.
//
// Each player costs one Gio.DBusProxy on the Player interface. The root
// interface is read with GetAll, so it adds no match rule. Handlers are
// connected directly and disconnected when the player leaves: ctx.connect
// would keep the proxy and its match rules until the next reload.
//
// MPRIS does not signal Position. p.position() extrapolates from the last read
// and the rate; refreshPosition() reads it again. The view calls that when the
// panel opens; a Seeked signal sets it directly.
//
// p.webArt says whether http(s) art may be fetched for the player: null while
// sandboxCheck runs, then true or false for as long as the player stays.
export function watchMpris(ctx, life, on, { procDir = '/proc', retryDelays = PROBE_RETRY_MS } = {}) {
    const { Gio, GLib } = ctx;
    const conn = Gio.DBus.session;
    const notSandboxed = sandboxCheck(ctx, life, procDir);
    const players = new Map(); // busName -> handle
    const pending = new Map(); // busName -> token while its proxy is being made
    const waiting = new Set(); // names past MAX_PLAYERS, oldest first
    const queued = new Set(); // NameOwnerChanged additions waiting out a burst
    let queueId = 0;
    let seq = 0;
    const now = () => GLib.get_monotonic_time();
    const safe = (fn, what) => {
        try {
            fn();
        } catch (e) {
            ctx.logError(e, `[system-control] MPRIS ${what}`);
        }
    };
    const timingChanged = (a, b) => a.status !== b.status || a.rate !== b.rate;
    // A new trackid or title is a new track. A length alone can arrive late for the same one.
    const trackChanged = (a, b) => a.trackId !== b.trackId || a.title !== b.title;

    const makeHandle = (busName, proxy) => {
        const hids = [];
        const owner = proxy.get_name_owner();
        let retryId = 0;
        let rootReady = false;
        let propsReady = !!proxy.get_cached_property_names()?.length;
        const stopRetry = () => {
            if (!retryId) return;
            GLib.source_remove(retryId);
            retryId = 0;
        };
        const p = {
            busName,
            seq: ++seq,
            gone: false,
            identity: '',
            desktopEntry: '',
            canRaise: false,
            webArt: null,
            ...readPlayerProps(GLib, proxy),
            pos: 0,
            at: now(),
            posKnown: false, // false until a Position read or a Seeked
            posGen: 0,
            posBusy: false,
            posAgain: false,
        };
        const setPos = (us, known = p.posKnown) => {
            p.pos = us;
            p.at = now();
            p.posKnown = known;
            p.posGen++;
        };
        p.position = (t = now()) =>
            extrapolatePosition({ pos: p.pos, at: p.at, rate: p.rate, playing: p.status === 'Playing', length: p.length }, t);
        p.refreshPosition = () => {
            if (p.gone) return;
            if (p.posBusy) {
                p.posAgain = true;
                return;
            }
            p.posBusy = true;
            const gen = p.posGen;
            conn.call(busName, MPRIS_PATH, PROPS_IFACE, 'Get', new GLib.Variant('(ss)', [PLAYER_IFACE, 'Position']),
                new GLib.VariantType('(v)'), Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, life.cancel, (c, res) => {
                    if (!life.alive() || p.gone) return;
                    p.posBusy = false;
                    let v = null;
                    try {
                        v = variantNumber(c.call_finish(res).get_child_value(0).get_variant());
                    } catch (e) {
                        v = null; // no Position (allowed) or the player left
                    }
                    // A Seeked or a status change since the request is newer than this answer.
                    if (v !== null && p.posGen === gen) {
                        setPos(Math.max(0, v), true);
                        safe(() => on.changed(p), 'position');
                    }
                    if (p.posAgain) {
                        p.posAgain = false;
                        p.refreshPosition();
                    }
                });
        };
        // `onError` runs when the call fails.
        p.call = (method, params = null, onError = null) => {
            if (p.gone) return;
            const failed = (e) => {
                ctx.logError(e, `MPRIS ${method}`);
                if (onError) safe(onError, method);
            };
            try {
                proxy.call(method, params, Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, life.cancel, (px, res) => {
                    if (!life.alive()) return;
                    try {
                        px.call_finish(res);
                    } catch (e) {
                        failed(e);
                    }
                });
            } catch (e) {
                failed(e);
            }
        };
        p.raise = () => {
            if (p.gone || !p.canRaise || !owner) return;
            conn.call(owner, MPRIS_PATH, ROOT_IFACE, 'Raise', null, null, Gio.DBusCallFlags.NO_AUTO_START,
                MPRIS_CALL_MS, life.cancel, (c, res) => {
                    if (!life.alive()) return;
                    try {
                        c.call_finish(res);
                    } catch (e) {
                        ctx.logError(e, 'MPRIS Raise');
                    }
                });
        };
        p.activate = async () => {
            if (p.gone || !owner) return;
            try {
                if (await focusPlayerWindow(ctx, life, p, owner)) return;
            } catch (e) { /* The compositor may not be available. */ }
            if (life.alive() && !p.gone) p.raise();
        };
        // SetPosition names the track, so a seek cannot land in the next one.
        // Without a usable trackid there is no seeking: a relative Seek could
        // move the next track. A failed seek reads Position again, unless a
        // newer seek, a Seeked or a track change came first.
        p.seekTo = (us) => {
            if (p.gone || !p.canSeek || !(p.length > 0) || !p.trackId || !Number.isFinite(us)) return;
            const target = Math.round(Math.min(Math.max(0, us), p.length));
            setPos(target, true);
            const gen = p.posGen;
            p.call('SetPosition', new GLib.Variant('(ox)', [p.trackId, target]), () => {
                if (!p.gone && p.posGen === gen) p.refreshPosition();
            });
        };

        const update = () => {
            if (p.gone) return;
            const wasWaiting = !propsReady && !!proxy.get_cached_property_names()?.length;
            if (wasWaiting) {
                propsReady = true;
                stopRetry();
                if (!rootReady && owner) readRoot();
            }
            const before = { status: p.status, rate: p.rate, trackId: p.trackId, title: p.title, length: p.length };
            const next = readPlayerProps(GLib, proxy);
            // Re-base at the moment of the change, so a pause stops the bar where it was.
            if (timingChanged(before, next)) setPos(p.position());
            Object.assign(p, next);
            if (trackChanged(before, next)) setPos(0, false);
            const reread = timingChanged(before, next) || trackChanged(before, next) || before.length !== next.length;
            if ((reread && life.isOpen()) || (wasWaiting && !p.posBusy)) p.refreshPosition();
            on.changed(p);
        };
        hids.push(proxy.connect('g-properties-changed', () => safe(update, 'update')));
        hids.push(proxy.connect('g-signal', (_px, _sender, name, params) => safe(() => {
            if (p.gone || name !== 'Seeked' || params?.get_type_string() !== '(x)') return;
            const v = variantNumber(params.get_child_value(0));
            if (v === null) return;
            setPos(Math.max(0, v), true);
            on.changed(p);
        }, 'Seeked')));
        p.dispose = () => {
            p.gone = true;
            stopRetry();
            for (const id of hids) {
                try {
                    proxy.disconnect(id);
                } catch (e) { /* already gone */ }
            }
            hids.length = 0;
        };

        // The root interface: the app name, its desktop file id and whether it can raise.
        const readRoot = () => conn.call(owner, MPRIS_PATH, PROPS_IFACE, 'GetAll', new GLib.Variant('(s)', [ROOT_IFACE]),
            new GLib.VariantType('(a{sv})'), Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, life.cancel, (c, res) => {
                if (!life.alive() || p.gone) return;
                let all = null;
                try {
                    all = c.call_finish(res).get_child_value(0);
                } catch (e) {
                    return; // no root interface: keep the defaults
                }
                safe(() => {
                    rootReady = all.n_children() > 0;
                    const str = (k) => clampText(all.lookup_value(k, new GLib.VariantType('s'))?.get_string()[0]);
                    p.identity = str('Identity');
                    p.desktopEntry = str('DesktopEntry');
                    p.canRaise = all.lookup_value('CanRaise', new GLib.VariantType('b'))?.get_boolean() ?? false;
                    on.changed(p);
                }, 'root properties');
            });
        // A name can appear before GetAll has any properties. Try again for a
        // few seconds so a player can become visible without a later signal.
        const retryProperties = (attempt) => {
            if (attempt >= retryDelays.length || propsReady) return;
            retryId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, retryDelays[attempt], () => {
                retryId = 0;
                if (!life.alive() || p.gone || propsReady) return GLib.SOURCE_REMOVE;
                conn.call(owner, MPRIS_PATH, PROPS_IFACE, 'GetAll', new GLib.Variant('(s)', [PLAYER_IFACE]),
                    new GLib.VariantType('(a{sv})'), Gio.DBusCallFlags.NO_AUTO_START, MPRIS_CALL_MS, life.cancel, (c, res) => {
                        if (!life.alive() || p.gone || propsReady) return;
                        let props;
                        try {
                            [props] = c.call_finish(res).deepUnpack();
                        } catch (e) { /* the object may still be missing */ }
                        for (const [k, v] of Object.entries(props ?? {})) {
                            if (!proxy.get_cached_property(k)) proxy.set_cached_property(k, v);
                        }
                        if (!proxy.get_cached_property_names()?.length) {
                            retryProperties(attempt + 1);
                            return;
                        }
                        safe(update, 'initial properties');
                    });
                return GLib.SOURCE_REMOVE;
            });
        };
        if (owner) {
            readRoot();
            if (propsReady) p.refreshPosition();
            else retryProperties(0);
        }
        notSandboxed(owner).catch(() => false).then((yes) => {
            if (!life.alive() || p.gone) return;
            p.webArt = yes === true;
            safe(() => on.changed(p), 'sandbox check');
        });
        return p;
    };

    const promote = () => {
        for (const n of waiting) {
            if (players.size + pending.size >= MAX_PLAYERS) break;
            waiting.delete(n);
            add(n);
        }
    };
    const add = (busName) => {
        queued.delete(busName);
        if (players.has(busName) || pending.has(busName)) return;
        if (players.size + pending.size >= MAX_PLAYERS) {
            if (waiting.size < MAX_WAITING) waiting.add(busName);
            return;
        }
        // Its own Cancellable, so a name that leaves mid-creation stops the proxy too.
        const token = new Gio.Cancellable();
        const onReload = life.cancel.connect(() => token.cancel());
        pending.set(busName, token);
        Gio.DBusProxy.new(conn, Gio.DBusProxyFlags.DO_NOT_AUTO_START | Gio.DBusProxyFlags.GET_INVALIDATED_PROPERTIES,
            null, busName, MPRIS_PATH, PLAYER_IFACE, token, (o, res) => {
                life.cancel.disconnect(onReload);
                // Finish first, as GIO expects even for a cancelled call; a stale
                // answer (the name left, or a newer creation replaced this one)
                // then just drops the proxy.
                let proxy = null;
                try {
                    proxy = Gio.DBusProxy.new_finish(res);
                } catch (e) {
                    proxy = null;
                }
                if (!life.alive() || pending.get(busName) !== token) return;
                pending.delete(busName);
                let owner = null;
                try {
                    owner = proxy?.get_name_owner() ?? null;
                } catch (e) {
                    owner = null;
                }
                if (!owner) {
                    promote();
                    return;
                }
                let p = null;
                try {
                    p = makeHandle(busName, proxy);
                } catch (e) {
                    p = null;
                }
                if (!p) {
                    promote();
                    return;
                }
                players.set(busName, p);
                safe(() => on.added(p), 'add');
            });
    };
    const flushQueued = () => {
        queueId = 0;
        if (!life.alive()) return GLib.SOURCE_REMOVE;
        const names = [...queued];
        queued.clear();
        for (const n of names) add(n);
        return GLib.SOURCE_REMOVE;
    };
    const queueAdd = (busName) => {
        if (players.has(busName) || pending.has(busName) || queued.has(busName)) return;
        if (queued.size >= MAX_PLAYERS + MAX_WAITING) return;
        queued.add(busName);
        if (!queueId) queueId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, NAME_COALESCE_MS, flushQueued);
    };
    const remove = (busName) => {
        queued.delete(busName);
        waiting.delete(busName);
        const making = pending.get(busName);
        if (making) {
            pending.delete(busName);
            making.cancel();
            promote();
            return;
        }
        const p = players.get(busName);
        if (!p) return;
        players.delete(busName);
        p.dispose();
        safe(() => on.removed(p), 'remove');
        promote();
    };

    // Subscribe first, then list, so a player that appears in between is not missed.
    const watchId = conn.signal_subscribe(
        'org.freedesktop.DBus',
        'org.freedesktop.DBus',
        'NameOwnerChanged',
        '/org/freedesktop/DBus',
        MPRIS_NS, // namespace prefix, NO trailing dot, or MATCH_ARG0_NAMESPACE never fires
        Gio.DBusSignalFlags.MATCH_ARG0_NAMESPACE,
        (_c, _sender, _path, _iface, _signal, params) => safe(() => {
            if (!life.alive() || params?.get_type_string() !== '(sss)') return;
            const [name, oldOwner, newOwner] = params.deepUnpack();
            if (!name.startsWith(MPRIS_PREFIX)) return; // the bare 'org.mpris.MediaPlayer2'
            if (oldOwner) remove(name); // gone, or a new process took the name: start fresh
            if (newOwner) queueAdd(name);
        }, 'NameOwnerChanged')
    );
    conn.call('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ListNames', null,
        new GLib.VariantType('(as)'), Gio.DBusCallFlags.NONE, -1, life.cancel, (c, res) => {
            if (!life.alive()) return;
            try {
                const [names] = c.call_finish(res).deepUnpack();
                for (const n of names) if (n.startsWith(MPRIS_PREFIX)) add(n);
            } catch (e) {
                ctx.logError(e, 'MPRIS ListNames');
            }
        });
    life.onCleanup(() => {
        try {
            conn.signal_unsubscribe(watchId);
        } catch (e) { /* connection gone */ }
        if (queueId) GLib.source_remove(queueId);
        queueId = 0;
        queued.clear();
        for (const p of players.values()) p.dispose();
        players.clear();
        for (const c of pending.values()) c.cancel();
        pending.clear();
        waiting.clear();
    });
    return {
        players,
        refreshPositions: () => {
            for (const p of players.values()) if (p.length > 0) p.refreshPosition();
        },
    };
}

// Album art as small textures, loaded off the main loop: file and http(s) URLs
// only, at most ART_MAX_BYTES read, ART_DEADLINE_MS per load, and the header
// checked against ART_MAX_PIXELS before a decoder runs. The decoder may build
// the whole image before it scales to the thumbnail, so one image decodes at a
// time. The last ART_CACHE_ENTRIES results (a failure caches as null) are kept
// per URL and scale. Soup is loaded with the first http(s) URL; without
// libsoup 3, http(s) art falls back to the app icon. Exported for the tests;
// `remoteConnectable` sends every connection to one address and
// `proxyResolver` replaces the system one, for the tests only.
export function artLoader(ctx, life, { remoteConnectable = null, proxyResolver = null } = {}) {
    const { Gio, GLib, Gdk } = ctx;
    const cache = new LruCache(ART_CACHE_ENTRIES);
    const loads = new Set(); // Cancellables of the loads in flight
    const dropped = new WeakSet(); // cancelled loads whose card went away or hid
    let Soup = null;
    let session = null;
    let soupTried = null; // the Promise of the one Soup import
    let GdkPixbuf = null;
    let pixbufTried = null;
    let System = null;
    let decodeTail = Promise.resolve(); // the last decode queued
    let gcPixels = 0; // pixels decoded since the last collection
    let gcIdle = 0; // the idle source of a pending collection
    let gcDone = null; // resolves the pending collection's Promise
    let overdue = 0; // decodes still running past their load's deadline
    const overdueWaiting = []; // resolvers of decodes waiting for overdue to drop
    let fileSlots = ART_FILE_SLOTS; // free file read slots
    const fileWaiting = []; // { resolve } of file loads waiting for a slot
    life.onCleanup(() => {
        for (const c of loads) c.cancel();
        loads.clear();
        for (const w of fileWaiting.splice(0)) w.resolve(false);
        for (const r of overdueWaiting.splice(0)) r();
        if (gcIdle) GLib.source_remove(gcIdle);
        gcIdle = 0;
        gcDone?.();
        gcDone = null;
        cache.clear();
        try {
            session?.abort();
        } catch (e) { /* nothing in flight */ }
        session = null;
    });

    const gio = gioAsync;
    const closeQuietly = (stream) => {
        try {
            stream.close_async(GLib.PRIORITY_LOW, null, (s, r) => {
                try {
                    s.close_finish(r);
                } catch (e) { /* closing a cancelled stream */ }
            });
        } catch (e) { /* already closed */ }
    };
    const readCapped = async (stream, cancel) => {
        const parts = [];
        let total = 0;
        for (;;) {
            const bytes = await gio((cb) => stream.read_bytes_async(65536, GLib.PRIORITY_LOW, cancel,
                cb((s, r) => s.read_bytes_finish(r))));
            const n = bytes.get_size();
            if (n === 0) break;
            total += n;
            if (total > ART_MAX_BYTES) return null;
            parts.push(bytes.toArray());
        }
        const out = new Uint8Array(total);
        let o = 0;
        for (const part of parts) {
            out.set(part, o);
            o += part.length;
        }
        return out;
    };
    const readFile = async (url, cancel) => {
        const file = Gio.File.new_for_uri(url);
        const attrs = 'standard::type,standard::size';
        const regular = (info) => info.get_file_type() === Gio.FileType.REGULAR && info.get_size() <= ART_MAX_BYTES;
        // Checked before opening (a FIFO would block the open) and again on the open file.
        const info = await gio((cb) => file.query_info_async(attrs, Gio.FileQueryInfoFlags.NONE, GLib.PRIORITY_LOW,
            cancel, cb((f, r) => f.query_info_finish(r))));
        if (!regular(info)) return null;
        const stream = await gio((cb) => file.read_async(GLib.PRIORITY_LOW, cancel, cb((f, r) => f.read_finish(r))));
        try {
            const opened = await gio((cb) => stream.query_info_async(attrs, GLib.PRIORITY_LOW, cancel,
                cb((s, r) => s.query_info_finish(r))));
            return regular(opened) ? await readCapped(stream, cancel) : null;
        } finally {
            closeQuietly(stream);
        }
    };
    // Two file reads at a time; later ones wait for a slot, in order. A path
    // swapped for a FIFO after the type check blocks a GIO worker thread in
    // open() until a writer comes, and cancelling does not free the thread, so
    // such a read keeps its slot. At worst two threads are stuck and file art
    // waits. A load whose deadline passes or whose caller cancels (`left`
    // resolves) leaves the queue at once.
    const takeFileSlot = (left) => new Promise((resolve) => {
        if (fileSlots > 0) {
            fileSlots--;
            resolve(true);
            return;
        }
        const w = { resolve };
        fileWaiting.push(w);
        left.then(() => {
            const i = fileWaiting.indexOf(w);
            if (i >= 0) {
                fileWaiting.splice(i, 1);
                resolve(false);
            }
        });
    });
    const releaseFileSlot = () => {
        const next = fileWaiting.shift();
        if (next) next.resolve(true);
        else fileSlots++;
    };
    const readFileGated = async (url, cancel, left) => {
        if (!(await takeFileSlot(left))) return null;
        try {
            return cancel.is_cancelled() ? null : await readFile(url, cancel);
        } finally {
            releaseFileSlot();
        }
    };
    const getSession = async () => {
        soupTried ??= import('gi://Soup?version=3.0').then((m) => {
            Soup = m.default;
        }, () => {
            Soup = null;
        });
        await soupTried;
        if (!Soup || !life.alive()) return null;
        if (!session) {
            // No cookie jar is added, and the auth manager goes: a 401 fails
            // instead of answering with stored credentials. No proxy either
            // (see readHttp), so every connection goes to the origin.
            const props = { timeout: 10, idle_timeout: 30, max_conns: 4, max_conns_per_host: 2, user_agent: ART_USER_AGENT,
                proxy_resolver: null };
            if (remoteConnectable) props.remote_connectable = remoteConnectable;
            session = new Soup.Session(props);
            try {
                session.remove_feature_by_type(Soup.AuthManager.$gtype);
            } catch (e) { /* not present */ }
        }
        return session;
    };
    const readHttp = async (url, cancel, fail) => {
        const s = await getSession();
        if (!s) return null;
        // Every connection is checked where it landed: never a link-local,
        // unspecified or multicast address, and a loopback or private one only
        // when the first URL named the local network itself (a LAN server). A
        // public URL cannot reach the LAN by a redirect or by DNS rebinding.
        // The session uses no proxy, so this is the origin's address. A new
        // connection per hop, since a reused one sends no network-event.
        const lanOk = artUrlHostIsLocal(url);
        for (let hop = 0; hop <= ART_MAX_REDIRECTS; hop++) {
            // Behind a proxy the connection check would see the proxy's address,
            // not the origin's, and going around the proxy would leak the user's
            // address to the art host. So a URL the system would send through a
            // proxy is not fetched at all, and neither is such a redirect.
            const resolver = proxyResolver ?? Gio.ProxyResolver.get_default();
            const target = url;
            const via = await gio((cb) => resolver.lookup_async(target, cancel, cb((r, res) => r.lookup_finish(res))));
            if (!Array.isArray(via) || via.length === 0 || !via.every((v) => v === 'direct://') || !life.alive()) return null;
            const msg = Soup.Message.new('GET', url);
            if (!msg) return null;
            msg.get_request_headers().append('Accept', 'image/*');
            msg.set_flags(msg.get_flags() | Soup.MessageFlags.NEW_CONNECTION | Soup.MessageFlags.NO_REDIRECT);
            msg.connect('network-event', (_m, event, conn) => {
                if (event !== Gio.SocketClientEvent.CONNECTED) return;
                try {
                    const kind = artAddressClass(conn.get_remote_address().get_address().to_string());
                    if (kind === 'blocked' || (kind === 'local' && !lanOk)) fail();
                } catch (e) {
                    fail();
                }
            });
            const stream = await gio((cb) => s.send_async(msg, GLib.PRIORITY_LOW, cancel, cb((ss, r) => ss.send_finish(r))));
            try {
                const headers = msg.get_response_headers();
                if (ART_REDIRECTS.includes(msg.get_status())) {
                    url = artRedirect(GLib, url, headers.get_one('Location'));
                    if (!url) return null;
                    continue;
                }
                if (msg.get_status() !== Soup.Status.OK) return null;
                if (headers.get_content_length() > ART_MAX_BYTES) return null;
                return await readCapped(stream, cancel);
            } finally {
                closeQuietly(stream);
            }
        }
        return null;
    };
    // `dims` is sniffImageSize(bytes), read once by the caller.
    const decode = async (bytes, dims, px, cancel) => {
        if (!dims || dims.width * dims.height > ART_MAX_PIXELS) return null;
        pixbufTried ??= Promise.all([
            import('gi://GdkPixbuf?version=2.0').then((m) => {
                GdkPixbuf = m.default;
            }, () => {
                GdkPixbuf = null;
            }),
            import('system').then((m) => {
                System = m.default;
            }, () => {
                System = null;
            }),
        ]);
        await pixbufTried;
        if (!GdkPixbuf || !life.alive()) return null;
        const [w, h] = artDecodeSize(dims.width, dims.height, px);
        const stream = Gio.MemoryInputStream.new_from_bytes(new GLib.Bytes(bytes));
        const pb = await gio((cb) => GdkPixbuf.Pixbuf.new_from_stream_at_scale_async(stream, w, h, true, cancel,
            cb((_o, r) => GdkPixbuf.Pixbuf.new_from_stream_finish(r))));
        if (!pb || pb.get_bits_per_sample() !== 8) return null;
        const pw = pb.get_width();
        const ph = pb.get_height();
        const side = Math.min(pw, ph);
        // A centered square, copied so the texture does not hold the wider decode.
        const sq = pw === ph ? pb : pb.new_subpixbuf(Math.floor((pw - side) / 2), Math.floor((ph - side) / 2), side, side).copy();
        const fmt = sq.get_has_alpha() ? Gdk.MemoryFormat.R8G8B8A8 : Gdk.MemoryFormat.R8G8B8;
        return Gdk.MemoryTexture.new(side, side, fmt, sq.read_pixel_bytes(), sq.get_rowstride());
    };
    // A full collection from a low priority idle, so frames and input go first.
    const collect = () => new Promise((resolve) => {
        gcDone = resolve;
        gcIdle = GLib.idle_add(GLib.PRIORITY_LOW, () => {
            gcIdle = 0;
            gcDone = null;
            try {
                if (life.alive()) System?.gc();
            } catch (e) { /* nothing to collect with */ }
            resolve();
            return GLib.SOURCE_REMOVE;
        });
    });
    // One decode at a time. A load cancelled while it waits is skipped, and a
    // load whose deadline passes (`stopped` resolves) answers null at once and
    // lets the queue move on, even when its decode never calls back. The async
    // decode keeps its full-size buffer until the JS GC frees the GTask behind
    // it (measured: 12 MB per 2048 x 2048 PNG, freed only by a collection). A
    // full collection costs about 10 ms at 50 MB of live JS, so it runs only
    // once the decodes since the last one pass ART_GC_BUDGET_PIXELS (or before a
    // decode that would pass it), and the next decode waits for it.
    const decodeQueued = (bytes, px, cancel, stopped) => {
        const dims = sniffImageSize(bytes);
        const pixels = dims && dims.width * dims.height <= ART_MAX_PIXELS ? dims.width * dims.height : 0;
        let ran = false;
        const run = decodeTail.then(async () => {
            if (!life.alive() || cancel.is_cancelled()) return null;
            // Collect BEFORE a decode that would cross the budget, so the buffers
            // still held from earlier decodes and this one never add up: the peak
            // stays at about one decode.
            if (gcPixels > 0 && gcPixels + pixels > ART_GC_BUDGET_PIXELS) {
                gcPixels = 0;
                await collect();
                if (!life.alive() || cancel.is_cancelled()) return null;
            }
            // A decode that outlives its deadline still holds its buffers, so
            // no new decode starts while ART_OVERDUE_DECODES of them run. A
            // waiting load gives up at its own deadline.
            while (overdue >= ART_OVERDUE_DECODES) {
                const gaveUp = await Promise.race([new Promise((r) => overdueWaiting.push(r)), stopped.then(() => true)]);
                if (gaveUp || !life.alive() || cancel.is_cancelled()) return null;
            }
            ran = true;
            let settled = false;
            let late = false;
            const work = decode(bytes, dims, px, cancel);
            work.catch(() => null).then(() => {
                settled = true;
                if (!late) return;
                overdue--;
                for (const r of overdueWaiting.splice(0)) r();
            });
            stopped.then(() => {
                if (settled) return;
                late = true;
                overdue++;
            });
            return Promise.race([work, stopped]);
        });
        decodeTail = run.catch(() => null).then(() => {
            if (!ran || !life.alive()) return null;
            gcPixels += pixels;
            if (gcPixels < ART_GC_BUDGET_PIXELS) return null;
            gcPixels = 0;
            return collect();
        });
        return Promise.race([run, stopped]);
    };

    // Loads `url` for a `px` square under cache key `key` and calls done(texture
    // or null), unless the caller cancels the returned Cancellable first.
    const load = (url, px, key, done) => {
        const cancel = new Gio.Cancellable();
        loads.add(cancel);
        // Cancelling stops the load either way; these say whether this loader
        // did it (a refused redirect, the deadline), so the card still gets an answer.
        let failed = false;
        let timedOut = false;
        // `stopped`: this loader gave up (deadline, refused redirect); the
        // decode queue moves on. `left`: that, or the caller cancelled (the
        // panel closed); a load waiting for a file slot leaves at once.
        // Cancelling a running decode does not move the queue, so two decodes
        // never overlap.
        let stop;
        const stopped = new Promise((resolve) => {
            stop = () => resolve(null);
        });
        let leave;
        const left = new Promise((resolve) => {
            leave = () => resolve(null);
        });
        stopped.then(leave);
        let callerGone = false; // the caller cancelled before this loader failed
        const cancelId = cancel.connect(() => {
            if (!failed) callerGone = true;
            leave();
        });
        const fail = () => {
            failed = true;
            cancel.cancel();
            stop();
        };
        const deadline = ctx.timeoutAdd(ART_DEADLINE_MS, () => {
            timedOut = true;
            fail();
            return GLib.SOURCE_REMOVE;
        });
        const scheme = artUrlScheme(url);
        const read = scheme === 'file' ? readFileGated : scheme === 'http' ? readHttp : async () => null;
        // The deadline answers the card even while a read is stuck; a stuck
        // file read keeps its slot until it returns (see readFileGated).
        Promise.race([read(url, cancel, scheme === 'file' ? left : fail), stopped])
            .then((bytes) => (bytes && life.alive() && !cancel.is_cancelled() ? decodeQueued(bytes, px, cancel, stopped) : null))
            .catch(() => null)
            .then((tex) => {
                loads.delete(cancel);
                ctx.timeoutRemove(deadline);
                if (cancelId) cancel.disconnect(cancelId);
                if (!life.alive()) return;
                // A finished decode is kept on panel close so a quick reopen
                // finds it, but dropped when the card hid or went away.
                if (tex && !dropped.has(cancel)) cache.set(key, tex);
                // The card moved on. A deadline that fires after the cancel
                // must not answer it either: a newer load may own the key.
                if (callerGone) return;
                // A timeout may be a slow network, so it is not remembered. A
                // failure never replaces a texture another load put there.
                if (!tex && !timedOut && !cache.get(key)) cache.set(key, null);
                try {
                    done(tex || null);
                } catch (e) {
                    ctx.logError(e, '[system-control] media art');
                }
            });
        return cancel;
    };
    const drop = (cancel) => {
        if (!cancel) return;
        dropped.add(cancel);
        cancel.cancel();
    };
    return { cache, load, drop };
}

function playerBusId(p) {
    return p.busName.slice(MPRIS_PREFIX.length).replace(/\.instance[-_]?\d+$/, '');
}

export function playerAppInfo({ Gio }, p, cache = null) {
    let store = cache;
    if (!store) {
        store = desktopInfoCaches.get(Gio);
        if (!store) {
            store = new LruCache(DESKTOP_INFO_CACHE_ENTRIES);
            desktopInfoCaches.set(Gio, store);
        }
    }
    // Keep the full reverse-DNS id for Flatpaks with no DesktopEntry.
    const busId = playerBusId(p);
    const ids = [p.desktopEntry.replace(/\.desktop$/, ''), busId, busId.split('.')[0]];
    const tried = new Set();
    for (const id of ids) {
        if (!DESKTOP_ID_RE.test(id)) continue;
        for (const cand of [id, id.toLowerCase()]) {
            if (tried.has(cand)) continue;
            tried.add(cand);
            let info = store.get(cand);
            if (info === undefined) {
                try {
                    info = Gio.DesktopAppInfo.new(`${cand}.desktop`) || null;
                } catch (e) {
                    info = null;
                }
                store.set(cand, info);
            }
            if (info) return info;
        }
    }
    return null;
}

// Read the compositor's window list on click. Only focus windows from the
// player's bus PID. DesktopEntry alone lets any player name another app.
async function focusPlayerWindow(ctx, life, p, owner) {
    const { Gio, GLib } = ctx;
    const path = '/org/workspacedesktop/Windows';
    const iface = 'org.workspacedesktop.Windows1';
    const call = (interfaceName, method, params, type) => gioAsync((cb) => Gio.DBus.session.call(
        'org.workspacedesktop.Core', path, interfaceName, method, params, type, Gio.DBusCallFlags.NO_AUTO_START,
        MPRIS_CALL_MS, life.cancel, cb((c, r) => c.call_finish(r))));
    const [pid, reply] = await Promise.all([
        busConnectionPid(ctx, life, owner),
        call(PROPS_IFACE, 'Get', new GLib.Variant('(ss)', [iface, 'Windows']), new GLib.VariantType('(v)')),
    ]);
    if (!life.alive() || p.gone || !pid) return false;
    const windows = reply.get_child_value(0).get_variant();
    if (windows.get_type_string() !== 'aa{sv}') return false;
    const u = new GLib.VariantType('u');
    const b = new GLib.VariantType('b');
    let id = 0;
    for (let i = 0; i < windows.n_children(); i++) {
        const w = windows.get_child_value(i);
        if (w.lookup_value('pid', u)?.get_uint32() !== pid) continue;
        const windowId = w.lookup_value('id', u)?.get_uint32();
        if (!windowId) continue;
        if (w.lookup_value('focused', b)?.get_boolean()) {
            id = windowId;
            break;
        }
        id ||= windowId;
    }
    if (!id) return false;
    await call(iface, 'Activate', new GLib.Variant('(uu)', [id, 0]), new GLib.VariantType('()'));
    return true;
}

export function buildMedia(ctx, life) {
    const { Gtk, GLib } = ctx;
    const box = section(ctx);
    box.append(sectionHeading(ctx, 'Media'));
    const stack = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
    // Up to MAX_PLAYERS cards: past about two and a half they scroll, so the
    // controls of the lower ones stay reachable on a short screen.
    const scroll = new Gtk.ScrolledWindow({ hscrollbar_policy: Gtk.PolicyType.NEVER, propagate_natural_height: true,
        max_content_height: 380, child: stack });
    box.append(scroll);
    const art = artLoader(ctx, life);
    const appInfoCache = new LruCache(DESKTOP_INFO_CACHE_ENTRIES);
    const cards = new Map(); // busName -> card
    let order = '';
    let tickId = 0;
    const dirty = new Set(); // busNames with a change not rendered yet
    let flushId = 0;

    const stopFlush = () => {
        if (flushId) ctx.timeoutRemove(flushId);
        flushId = 0;
        dirty.clear();
    };
    const dropUnusedArt = (...keys) => {
        for (const key of keys) {
            if (!key) continue;
            let shared = false;
            for (const o of cards.values()) {
                if (o.usesArt(key)) {
                    shared = true;
                    break;
                }
            }
            if (!shared) art.cache.delete(key);
        }
    };
    const anyTicking = () => {
        for (const c of cards.values()) if (c.ticking()) return true;
        return false;
    };
    // The 1 s position tick runs only while the panel is open and a shown player
    // with a known length is playing and can still advance.
    const syncTick = () => {
        const want = life.alive() && life.isOpen() && anyTicking();
        if (want && !tickId) {
            tickId = ctx.timeoutAdd(1000, () => {
                try {
                    if (life.alive() && life.isOpen() && anyTicking()) {
                        for (const c of cards.values()) if (c.ticking()) c.tick();
                        if (anyTicking()) return GLib.SOURCE_CONTINUE;
                    }
                } catch (e) {
                    ctx.logError(e, '[system-control] media tick');
                }
                tickId = 0;
                return GLib.SOURCE_REMOVE;
            });
        } else if (!want && tickId) {
            ctx.timeoutRemove(tickId);
            tickId = 0;
        }
    };
    const relayout = () => {
        const sorted = orderPlayers([...cards.values()].map((c) => c.p));
        const key = sorted.map((p) => p.busName).join('\n');
        if (key !== order) {
            let prev = null;
            for (const p of sorted) {
                const w = cards.get(p.busName).widget;
                stack.reorder_child_after(w, prev);
                prev = w;
            }
            order = key;
        }
        box.set_visible(sorted.some((p) => playerHasContent(p)));
        syncTick();
    };

    const setText = (label, s) => {
        if (label instanceof Gtk.Inscription) {
            if (label.get_text() !== s) label.set_text(s);
        } else if (label.get_label() !== s) label.set_label(s);
    };
    const textLabel = (cls) => {
        const l = new Gtk.Label({ xalign: 0, ellipsize: 3 /* Pango.EllipsizeMode.END */, single_line_mode: true, max_width_chars: 1, hexpand: true });
        if (cls) l.add_css_class(cls);
        return l;
    };

    const buildCard = (p) => {
        // Direct connections, disconnected when the card goes (see watchMpris).
        const hids = [];
        const wire = (obj, sig, cb) => hids.push({
            obj,
            id: obj.connect(sig, (...a) => {
                try {
                    return cb(...a);
                } catch (e) {
                    ctx.logError(e, '[system-control] media card');
                    return false;
                }
            }),
        });
        const card = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, visible: false });
        card.add_css_class('qs-media-card');

        // Artwork and text share one flat button that shows the player.
        const head = new Gtk.Button({ has_frame: false });
        head.add_css_class('qs-media-head');
        const headBox = new Gtk.Box({ spacing: 12 });
        const frame = new Gtk.Box({ overflow: Gtk.Overflow.HIDDEN, valign: Gtk.Align.CENTER, halign: Gtk.Align.START, hexpand: false });
        frame.set_size_request(ART_SIZE, ART_SIZE);
        frame.add_css_class('qs-media-art');
        const image = new Gtk.Image({ hexpand: false, halign: Gtk.Align.CENTER, valign: Gtk.Align.CENTER });
        image.set_size_request(ART_SIZE, ART_SIZE);
        frame.append(image);
        const text = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 1, valign: Gtk.Align.CENTER, hexpand: true });
        const title = textLabel('qs-media-title');
        const artist = textLabel(null);
        const app = textLabel('qs-media-app');
        text.append(title);
        text.append(artist);
        text.append(app);
        headBox.append(frame);
        headBox.append(text);
        head.set_child(headBox);
        card.append(head);
        wire(head, 'clicked', () => {
            life.close();
            p.activate();
        });

        // Seek bar with elapsed and total time. Display only unless CanSeek.
        const seekRow = new Gtk.Box({ spacing: 8, visible: false });
        // Gtk.Inscription, not Gtk.Label: a label queues a resize of the whole
        // popover on every text change, and the elapsed time changes every second.
        const timeLabel = (xalign) => {
            const l = new Gtk.Inscription({ text: '0:00', min_chars: 4, nat_chars: 4, xalign });
            l.add_css_class('qs-media-time');
            return l;
        };
        // Each time sits against the bar.
        const elapsed = timeLabel(1);
        const total = timeLabel(0);
        const adj = new Gtk.Adjustment({ lower: 0, upper: 1, step_increment: 5, page_increment: 30 });
        const scale = new Gtk.Scale({ orientation: Gtk.Orientation.HORIZONTAL, adjustment: adj, hexpand: true, draw_value: false });
        scale.add_css_class('qs-media-seek');
        seekRow.append(elapsed);
        seekRow.append(scale);
        seekRow.append(total);
        card.append(seekRow);
        const seekable = () => p.canSeek && p.length > 0 && !!p.trackId;
        // The track the last render showed. A drag belongs to it, even if the
        // player has already moved on and the next render has not run yet.
        let shownTrack = null;
        let shownTitle = null;
        let seekId = 0;
        let seekTo = -1; // seconds the user dragged to, until the debounce sends it
        wire(scale, 'change-value', (_s, _scroll, value) => {
            if (!seekable()) return true; // display only: keep the bar where it is
            seekTo = Math.min(Math.max(0, value), p.length / 1e6);
            setText(elapsed, fmtMediaTime(seekTo * 1e6));
            if (seekId) ctx.timeoutRemove(seekId);
            // The track the user dragged on. If the player moves to another track
            // before the debounce fires, the seek is dropped: the time belongs to
            // the old track, and SetPosition would take the new trackid.
            const track = shownTrack;
            const title = shownTitle;
            seekId = ctx.timeoutAdd(200, () => {
                seekId = 0;
                const to = seekTo;
                seekTo = -1;
                const sameTrack = p.trackId === track && p.title === title;
                if (life.alive() && !p.gone && sameTrack) p.seekTo(to * 1e6);
                return GLib.SOURCE_REMOVE;
            });
            return false;
        });

        // Transport buttons; the play button is the round, filled one.
        const controls = new Gtk.Box({ spacing: 14, halign: Gtk.Align.CENTER });
        const mk = (icon, label, cls) => {
            const b = new Gtk.Button({ icon_name: icon, has_frame: false, tooltip_text: label, valign: Gtk.Align.CENTER });
            b.add_css_class(cls);
            b.update_property([Gtk.AccessibleProperty.LABEL], [label]);
            return b;
        };
        const prev = mk('media-skip-backward-symbolic', 'Previous track', 'qs-media-ctl');
        const play = mk('media-playback-start-symbolic', 'Play', 'qs-media-play');
        const next = mk('media-skip-forward-symbolic', 'Next track', 'qs-media-ctl');
        controls.append(prev);
        controls.append(play);
        controls.append(next);
        card.append(controls);
        wire(prev, 'clicked', () => p.call('Previous'));
        wire(next, 'clicked', () => p.call('Next'));
        wire(play, 'clicked', () => p.call(p.status === 'Playing' ? 'Pause' : 'Play'));

        // Artwork. The old image stays up while the next one loads, so a track
        // change does not flash the icon; a load for a previous track is
        // cancelled and its result never reaches this card.
        let artKey = null;
        let shownArtKey = null;
        let artCancel = null;
        let artRetry = false; // the last answer was null and not cached
        let desktopEntry = null;
        let shownAccent = null;
        let desktopName = '';
        let appIcon = null;
        const showIcon = () => {
            shownArtKey = null;
            if (appIcon) image.set_from_gicon(appIcon);
            else image.set_from_icon_name('audio-x-generic-symbolic');
            image.set_pixel_size(appIcon ? 36 : 24);
            frame.add_css_class('fallback');
        };
        const showArt = (tex, key) => {
            shownArtKey = key;
            image.set_from_paintable(tex);
            image.set_pixel_size(ART_SIZE);
            frame.remove_css_class('fallback');
        };
        const loadArt = () => {
            if (!card.get_visible()) return; // a hidden card loads nothing
            const sf = Math.min(4, Math.max(1, card.get_scale_factor() || 1));
            const url = mediaArtUrl(p);
            const key = url ? `${sf}|${url}` : '';
            if (key === artKey) return;
            artCancel?.cancel();
            artCancel = null;
            artKey = key;
            artRetry = false;
            const cached = key ? art.cache.get(key) : null;
            if (cached) {
                showArt(cached, key);
                return;
            }
            if (!key || cached === null) {
                showIcon();
                return;
            }
            if (image.get_storage_type() !== Gtk.ImageType.PAINTABLE) showIcon();
            artCancel = art.load(url, ART_SIZE * sf, key, (tex) => {
                if (artKey !== key || p.gone) return;
                artCancel = null;
                // A timeout is not cached; the next panel open tries again.
                artRetry = !tex && art.cache.get(key) === undefined;
                if (tex) showArt(tex, key);
                else showIcon();
            });
        };
        // Stops a load in flight, and forgets an answer that was not cached.
        // The next loadArt starts the load again.
        const stopArt = () => {
            if (!artCancel && !artRetry) return;
            artCancel?.cancel();
            artCancel = null;
            artRetry = false;
            artKey = null;
        };
        // Releases the paintable and drops unshared art when the card hides or leaves.
        const clearArt = () => {
            const keys = [artKey, shownArtKey];
            art.drop(artCancel);
            artCancel = null;
            artRetry = false;
            artKey = null;
            shownArtKey = null;
            image.clear();
            dropUnusedArt(...keys);
        };
        wire(card, 'notify::scale-factor', () => {
            if (life.isOpen()) loadArt();
        });

        let lastTickPos = -1;
        const tick = () => {
            if (!(p.length > 0) || seekTo >= 0) return;
            const pos = p.position();
            lastTickPos = pos;
            adj.set_value(pos / 1e6);
            setText(elapsed, fmtMediaTime(pos));
        };
        const render = () => {
            shownTrack = p.trackId;
            shownTitle = p.title;
            const accent = currentAccentName();
            if (desktopEntry !== p.desktopEntry || shownAccent !== accent) {
                desktopEntry = p.desktopEntry;
                shownAccent = accent;
                const info = playerAppInfo(ctx, p, appInfoCache);
                desktopName = clampText(info?.get_display_name());
                appIcon = desktopAppIconWith(ctx.Gio, info, accent);
                if (image.get_storage_type() !== Gtk.ImageType.PAINTABLE) showIcon();
            }
            const name = desktopName || p.identity || playerBusId(p);
            setText(title, p.title || name);
            setText(artist, p.artists);
            artist.set_visible(!!p.artists);
            setText(app, name);
            app.set_visible(!!p.title && !!name);
            head.set_tooltip_text(`Show ${name}`);

            controls.set_visible(p.canControl);
            const playing = p.status === 'Playing';
            const label = playing ? 'Pause' : 'Play';
            play.set_icon_name(playing ? 'media-playback-pause-symbolic' : 'media-playback-start-symbolic');
            if (play.get_tooltip_text() !== label) {
                play.set_tooltip_text(label);
                play.update_property([Gtk.AccessibleProperty.LABEL], [label]);
            }
            play.set_sensitive(playing ? p.canPause : p.canPlay);
            prev.set_sensitive(p.canGoPrevious);
            next.set_sensitive(p.canGoNext);

            const showSeek = p.length > 0 && p.posKnown;
            seekRow.set_visible(showSeek);
            if (showSeek) {
                if (adj.get_upper() !== p.length / 1e6) adj.set_upper(p.length / 1e6);
                const len = fmtMediaTime(p.length);
                setText(total, len);
                // Both times as wide as the longest one, so the bar does not jump at 10:00.
                for (const l of [elapsed, total]) {
                    if (l.get_min_chars() !== len.length) l.set_min_chars(len.length);
                    if (l.get_nat_chars() !== len.length) l.set_nat_chars(len.length);
                }
                const ro = !seekable();
                scale.set_can_target(!ro);
                scale.set_focusable(!ro);
                if (ro) scale.add_css_class('ro');
                else scale.remove_css_class('ro');
                tick();
            }
            card.set_visible(playerHasContent(p));
            // Art loads only while someone can see it; opening the panel or
            // showing the card again catches up.
            if (!card.get_visible()) clearArt();
            else if (life.isOpen()) loadArt();
        };
        const ticking = () => {
            if (p.status !== 'Playing' || !(p.length > 0) || !p.posKnown || !card.get_visible() || p.rate === 0) return false;
            return p.rate > 0 ? lastTickPos < p.length : lastTickPos > 0;
        };
        const stopAccent = onAccentChange(() => {
            if (life.alive() && life.isOpen()) render();
        });
        const dispose = () => {
            stopAccent();
            if (seekId) ctx.timeoutRemove(seekId);
            seekId = 0;
            for (const { obj, id } of hids) {
                try {
                    obj.disconnect(id);
                } catch (e) { /* already gone */ }
            }
            hids.length = 0;
            clearArt();
        };
        if (life.isOpen()) render();
        return {
            p, widget: card, render, tick, ticking, loadArt, stopArt, dispose,
            usesArt: (key) => artKey === key || shownArtKey === key,
        };
    };

    const watch = watchMpris(ctx, life, {
        added: (p) => {
            const c = buildCard(p);
            cards.set(p.busName, c);
            stack.append(c.widget);
            if (life.isOpen()) relayout();
            else order = '';
        },
        // Nothing renders while the panel is closed (opening renders every
        // card), and while open the changes of one main loop pass coalesce
        // into one render, so a player that floods PropertiesChanged costs a
        // render per 50 ms at most.
        changed: (p) => {
            if (!cards.has(p.busName) || !life.isOpen()) return;
            dirty.add(p.busName);
            if (flushId) return;
            flushId = ctx.timeoutAdd(50, () => {
                flushId = 0;
                const names = [...dirty];
                dirty.clear();
                if (!life.alive() || !life.isOpen()) return GLib.SOURCE_REMOVE;
                try {
                    for (const n of names) cards.get(n)?.render();
                    relayout();
                } catch (e) {
                    ctx.logError(e, '[system-control] media render');
                }
                return GLib.SOURCE_REMOVE;
            });
        },
        removed: (p) => {
            const c = cards.get(p.busName);
            if (!c) return;
            cards.delete(p.busName);
            c.dispose();
            stack.remove(c.widget);
            if (life.isOpen()) relayout();
            else order = '';
        },
    });
    life.onOpen(() => {
        watch.refreshPositions();
        for (const c of cards.values()) {
            c.render();
            c.loadArt();
        }
        relayout();
    });
    life.onClose(() => {
        stopFlush();
        for (const c of cards.values()) c.stopArt();
        syncTick();
    });
    life.onCleanup(() => {
        stopFlush();
        if (tickId) ctx.timeoutRemove(tickId);
        tickId = 0;
        for (const c of cards.values()) c.dispose();
        cards.clear();
        appInfoCache.clear();
    });

    return box;
}

// --- assembly -------------------------------------------------------------------


// --- the GNOME toggle grid ------------------------------------------------------
// Two columns of pill toggles, GNOME-46 style: accent-filled while ON. Only
// REAL, working switches — nothing decorative: Dark Style (the standard
// color-scheme key), Do Not Disturb (the notification daemon), Bluetooth power
// (bluetoothctl, when present), and Power Mode cycling (power-profiles-daemon, when
// present). Wired/Wi-Fi state lives in the network section below it.
function buildToggleGrid(ctx, life) {
    const { Gtk, Gio, GLib } = ctx;
    // GNOME-style toggle area: rows of two SPLIT PILLS. A pill's main half is
    // the toggle; a chevron half expands an inline detail panel (Revealer)
    // right under its row. Only one panel opens at a time.
    // The rows and panels carry the 8 px gap themselves: a box's spacing also
    // counts the closed panels, which made the gaps between rows uneven.
    const col = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    let row = null;
    let cells = 0;
    let filler = null; // reserves the empty half of an odd row (uniform pill widths)
    const revealers = [];
    const place = (w, revealer = null) => {
        if (cells % 2 === 0) {
            row = new Gtk.Box({ spacing: 8, homogeneous: true, margin_top: row ? 8 : 0 });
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
            // toggle unparented panels.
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
        const { v, l, sub } = pillText(Gtk, text);
        h.append(v);
        b.set_child(h);
        if (!detail) return { w: b, b, l, sub, rev: null };
        b.add_css_class('qs-split-main');
        const chev = new Gtk.ToggleButton({ icon_name: 'go-next-symbolic' });
        chev.add_css_class('qs-chev');
        const options = `${text[0].toLowerCase()}${text.slice(1)} options`;
        const label = () => {
            const tip = `${chev.get_active() ? 'Hide' : 'Show'} ${options}`;
            chev.set_tooltip_text(tip);
            chev.update_property([Gtk.AccessibleProperty.LABEL], [tip]);
        };
        label();
        const rev = mkRevealer(detail);
        ctx.connect(chev, 'toggled', () => {
            if (chev.get_active()) closeOthers(rev);
            rev.set_reveal_child(chev.get_active());
            label();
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
<node><interface name="org.workspacedesktop.Workspaces1">
  <property name="ActiveWorkspace" type="u" access="read"/>
  <property name="Layouts" type="s" access="read"/>
  <method name="SetLayout"><arg type="u" direction="in" name="workspace"/><arg type="s" direction="in" name="mode"/></method>
  <signal name="ActiveChanged"><arg type="u" name="id"/></signal>
  <signal name="LayoutsChanged"><arg type="s" name="layouts"/></signal>
</interface></node>`);
        // Chevron flyout listing the layout MODES for this workspace — same
        // anatomy as the Network/Bluetooth pills (user request). Rows are built
        // once; sync() re-marks the current mode.
        const tilingDetail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        const modeRows = new Map(); // mode -> { btn, setCurrent }
        // One row per mode the core can report, so the check always has a row to
        // land on. sync() hides the rows tilingRowsShown leaves out.
        for (const [m, label] of TILING_ROWS) {
            const { btn: rowBtn, setCurrent } = subRow(ctx, label);
            rowBtn.set_visible(TILING_ROWS_ALWAYS.includes(m));
            tilingDetail.append(rowBtn);
            modeRows.set(m, { btn: rowBtn, setCurrent });
        }
        appendSubLink(ctx, tilingDetail, 'Multitasking settings…', () => openSettingsPage(ctx, 'multitasking'));

        const { w, b, rev } = pill('view-grid-symbolic', 'Tiling', tilingDetail);
        b.set_sensitive(false);
        let applying = false;
        const tilingMode = () => {
            try {
                const path = GLib.getenv('WORKSPACE_CONFIG')
                    || GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'config.json']);
                const [ok, bytes] = GLib.file_get_contents(path);
                return tilingModeFor(ok ? JSON.parse(new TextDecoder().decode(bytes))?.layout : null);
            } catch (e) { return 'chill'; }
        };
        WsProxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces', (p, err) => {
            if (!life.alive() || err) return;
            const sync = () => {
                Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces',
                    'org.freedesktop.DBus.Properties', 'GetAll',
                    new GLib.Variant('(s)', ['org.workspacedesktop.Workspaces1']),
                    new GLib.VariantType('(a{sv})'), Gio.DBusCallFlags.NONE, -1, null,
                    (conn, res) => {
                        if (!life.alive()) return;
                        try {
                            const [props] = conn.call_finish(res).deepUnpack();
                            const active = props.ActiveWorkspace?.deepUnpack?.() ?? 0;
                            let layouts = [];
                            try { layouts = JSON.parse(props.Layouts?.deepUnpack?.() ?? '[]'); } catch (e2) { /* empty */ }
                            // The toggle and the flyout check read the same entry.
                            const { on, current } = tilingState(layouts, active);
                            applying = true;
                            b.set_active(on);
                            applying = false;
                            b.set_sensitive(true);
                            b.set_tooltip_text(on
                                ? 'Tiling is on for this workspace. Click to turn off.'
                                : 'Tiling is off for this workspace. Click to turn on.');
                            b._activeWs = active;
                            const shown = tilingRowsShown(current, tilingMode());
                            for (const [m, r] of modeRows) {
                                r.btn.set_visible(shown.includes(m));
                                r.setCurrent(m === current);
                            }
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
        const detail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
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
            const wifi = nowActive && nowActive.type.includes('wireless');
            l.set_label(nowActive ? (wifi ? 'Wi-Fi' : 'Wired') : 'Network');
            b.set_sensitive(Boolean(active));
            b.set_tooltip_text(nowActive ? `Connected to ${nowActive.name}. Click to disconnect.`
                : active ? `Not connected. Click to connect to ${active.name}.`
                    : 'Not connected. Pick a connection from the arrow.');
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
                    const { btn: rowBtn } = subRow(ctx, name, {
                        icon: type.includes('wireless') ? 'network-wireless-symbolic' : 'network-wired-symbolic',
                        current: !!nowActive && name === nowActive.name,
                    });
                    rowBtn.connect('clicked', () => {
                        if (!life.alive()) return;
                        spawn(ctx, life, ['nmcli', 'connection', 'up', name], relabel);
                    });
                    detail.append(rowBtn);
                }
                appendSubLink(ctx, detail, 'Network settings…', () => openSettingsPage(ctx, 'network'), life);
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
            const { w, b } = pill('weather-clear-night-symbolic', 'Dark style');
            const sync = () => {
                const on = st.get_string('color-scheme') === 'prefer-dark';
                b.set_active(on);
                switchTip(b, 'Dark style', on);
            };
            sync();
            ctx.connect(b, 'toggled', () => {
                const want = b.get_active() ? 'prefer-dark' : 'default';
                switchStyle({ Gio, GLib }, st, want).then(ok => { if (!ok) sync(); }).catch(e => ctx.logError(e, 'qs: dark style'));
            });
            ctx.connect(st, 'changed::color-scheme', sync);
            place(w);
        }
    } catch (e) { ctx.logError(e, 'qs: dark style toggle'); }

    // Night light: the Core warms the screens (nightLight in config.json).
    try {
        buildNightLight(ctx, life, pill, place);
    } catch (e) { ctx.logError(e, 'qs: night light toggle'); }

    // Voice: a conversation that keeps the microphone on (Core1.Voice).
    try {
        buildVoice(ctx, life, pill, place);
    } catch (e) { ctx.logError(e, 'qs: voice toggle'); }

    // AI workspaces: off locks them, so a game has the computer for itself.
    try {
        buildAgentLock(ctx, life, pill, place);
    } catch (e) { ctx.logError(e, 'qs: AI workspaces toggle'); }

    // Do Not Disturb — the notification daemon's shell interface.
    try {
        const DndProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.workspacedesktop.Notifications1">
  <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
  <method name="SetDnd"><arg type="b" direction="in" name="enabled"/></method>
  <signal name="Changed"/>
</interface></node>`);
        const { w, b } = pill('notifications-disabled-symbolic', 'Do not disturb');
        b.set_sensitive(false); // until the daemon answers — a click before the
        // handler exists would flip the visual with nothing behind it
        b.set_tooltip_text('The notification service is not running.');
        let applying = false;
        DndProxy(Gio.DBus.session, 'org.workspacedesktop.Notifications', '/org/workspacedesktop/Notifications',
            (p, err) => {
                if (!life.alive() || err) return;
                b.set_sensitive(true);
                const sync = () => p.GetDndRemote((r, e2) => {
                    if (!life.alive() || e2) return;
                    applying = true;
                    b.set_active(r?.[0] === true);
                    applying = false;
                    b.set_tooltip_text(r?.[0] === true
                        ? 'Notifications are silenced. Click to show them again.'
                        : 'Notifications are shown. Click to silence them.');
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
            const detail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
            const { w, b, rev, syncChecked } = pill('bluetooth-active-symbolic', 'Bluetooth', detail);
            let syncing = false;
            const seed = (text) => {
                syncing = true;
                b.set_active(/Powered:\s*yes/.test(text));
                syncing = false;
                switchTip(b, 'Bluetooth', b.get_active());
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
                    const { btn: rowBtn } = subRow(ctx, name, { icon: 'bluetooth-symbolic' });
                    rowBtn.connect('clicked', () => {
                        if (!life.alive()) return;
                        spawn(ctx, life, ['bluetoothctl', 'connect', mac], () => {});
                    });
                    detail.append(rowBtn);
                }
                if (!rows.length) {
                    const none = new Gtk.Label({ label: 'No paired devices', xalign: 0 });
                    none.add_css_class('qs-sub-dim');
                    detail.append(none);
                }
                appendSubLink(ctx, detail, 'Bluetooth settings…', () => openSettingsPage(ctx, 'bluetooth'), life);
            });
            refreshDevices();
            ctx.connect(b, 'toggled', () => {
                if (syncing) return;
                switchTip(b, 'Bluetooth', b.get_active());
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

    {
        let ui = null;
        let current;
        const control = watchPowerProfilesForPanel(ctx, life, (state) => {
            if (!ui) {
                const rows = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
                const status = new Gtk.Label({
                    xalign: 0, wrap: true, wrap_mode: 2, max_width_chars: 40, visible: false,
                    margin_start: 10, margin_end: 10, margin_top: 8,
                });
                const { w, b, sub, rev } = pill('power-profile-balanced-symbolic', 'Power mode', rows);
                const profileRows = new Map();
                ctx.connect(b, 'clicked', () => {
                    const order = [...profileRows.keys()];
                    if (order.length) control.change(order[(order.indexOf(current) + 1) % order.length]);
                });
                place(w, rev);
                col.insert_child_after(status, rev);
                ui = { rows, status, b, sub, profileRows };
            }
            const { rows, status, b, sub, profileRows } = ui;
            const { order, running, switching, error } = state;
            current = state.current;
            b.set_active(Boolean(current && current !== 'balanced'));
            b.set_sensitive(running && order.length > 1 && !switching);
            sub.set_label(current ? powerModeName(current) : 'Unavailable');
            b.set_tooltip_text(!running ? DAEMON_MISSING
                : order.length < 2 ? 'This computer has one power mode.'
                    : `Power mode is ${powerModeName(current ?? '').toLowerCase() || 'unknown'}. Click for the next one.`);
            sub.set_visible(true);
            if (order.length !== profileRows.size || order.some((id) => !profileRows.has(id))) {
                for (const { btn } of profileRows.values()) rows.remove(btn);
                profileRows.clear();
                for (const id of order) {
                    const row = subRow(ctx, powerModeName(id));
                    row.btn.connect('clicked', () => control.change(id));
                    rows.append(row.btn);
                    profileRows.set(id, row);
                }
            }
            rows.set_sensitive(running && !switching);
            for (const [id, row] of profileRows) row.setCurrent(id === current);
            const message = running ? error : DAEMON_MISSING;
            status.set_label(message ?? '');
            status.set_visible(Boolean(message));
        });
    }

    finalize();
    return col;
}

// --- night light ------------------------------------------------------------------
// The Core keeps the screens' colour and the schedule (workspace-core/src/nightlight.rs)
// and publishes its state as Core1.NightLight. Pure config/status rules come from
// workspace-theme/night-light.js.

const NIGHT_DECODER = new TextDecoder();

/** The times beside the drop-down's schedule rows, and a line for what they cannot say. */
export function nightScheduleMenu(state) {
    const span = (from, to) => (from && to ? `${from} to ${to}` : '');
    const sun = state?.schedule === 'sunset';
    const odd = sun && (state.usingManualTimes || !state.located || state.polar);
    return {
        values: {
            sunset: sun && !odd ? span(state.sunset, state.sunrise) : '',
            manual: span(state?.from, state?.to),
            always: '',
        },
        note: odd ? nightScheduleText(state) : '',
    };
}

// Merge `patch` into `nightLight` of the user's config.json and write it
// atomically. Until the user file exists it starts from the config the shell
// runs on. Refuses on a file that does not parse, and when another writer
// changed it between the read and the write.
function writeNightLight(ctx, patch) {
    const { GLib, Gio } = ctx;
    const target = GLib.getenv('WORKSPACE_CONFIG')
        || GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'config.json']);
    const stamp = (path) => {
        try {
            const info = Gio.File.new_for_path(path).query_info(
                'unix::inode,time::modified,time::modified-usec,standard::size', Gio.FileQueryInfoFlags.NONE, null);
            return [info.get_attribute_uint64('unix::inode'), info.get_attribute_uint64('time::modified'),
                info.get_attribute_uint32('time::modified-usec'), info.get_size()].join(':');
        } catch (e) {
            return null;
        }
    };
    const parse = (path) => {
        try {
            const [ok, bytes] = GLib.file_get_contents(path);
            const doc = ok ? JSON.parse(NIGHT_DECODER.decode(bytes)) : null;
            return doc && typeof doc === 'object' && !Array.isArray(doc) ? doc : null;
        } catch (e) {
            return null;
        }
    };
    const before = stamp(target);
    let doc;
    if (before !== null) {
        doc = parse(target);
    } else {
        const root = GLib.getenv('WORKSPACE_ROOT');
        const seeds = [GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'config.json']),
            '/etc/xdg/workspace/config.json',
            root ? GLib.build_filenamev([root, 'config', 'config.default.json']) : null]
            .filter((p) => p && p !== target && GLib.file_test(p, GLib.FileTest.EXISTS));
        doc = seeds.length ? parse(seeds[0]) : {};
    }
    if (!doc) {
        log('[system-control] config.json does not parse; night light not saved');
        return false;
    }
    doc.nightLight = mergeNightLight(doc.nightLight, patch);
    if (stamp(target) !== before) return false;
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(target), 0o755);
        return GLib.file_set_contents(target, `${JSON.stringify(doc, null, 2)}\n`);
    } catch (e) {
        ctx.logError(e, 'qs: could not save night light');
        return false;
    }
}

// The pill, its subtitle and its drop-down: warmth (a live preview while it
// moves), the schedule, and a link to Displays in Settings. The drop-down
// widgets build lazily on first chevron expand, and the D-Bus signal watch
// stays active only while the quick settings panel is open.
export function buildNightLight(ctx, life, pill, place) {
    const { Gtk, Gio, GLib } = ctx;
    const CORE = ['org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1'];
    let state = null;
    let syncing = false;
    let dragging = false; // the warmth slider is moving: state updates leave it alone
    let fetching = false;
    let subId = 0;

    let detailBuilt = false;
    let scale = null;
    let kelvin = null;
    let scheduleRows = null;
    let scheduleLine = null;

    let saveTimer = 0;
    let pendingSaveK = null;
    let endPreviewTimer = 0;
    let previewTimer = 0;
    let lastPreviewAt = -Infinity;
    let lastPreviewK = null;
    let pendingPreviewK = null;

    const cancelSave = () => {
        if (saveTimer) {
            GLib.source_remove(saveTimer);
            saveTimer = 0;
        }
        pendingSaveK = null;
    };
    const flushSave = () => {
        if (pendingSaveK === null) return;
        const k = pendingSaveK;
        cancelSave();
        writeNightLight(ctx, { temperature: k });
    };
    const scheduleSave = (k) => {
        pendingSaveK = k;
        if (saveTimer) GLib.source_remove(saveTimer);
        saveTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 400, () => {
            saveTimer = 0;
            if (life.alive() && pendingSaveK !== null) {
                const v = pendingSaveK;
                pendingSaveK = null;
                writeNightLight(ctx, { temperature: v });
            }
            return GLib.SOURCE_REMOVE;
        });
    };
    const cancelEndPreview = () => {
        if (endPreviewTimer) {
            GLib.source_remove(endPreviewTimer);
            endPreviewTimer = 0;
        }
    };
    const cancelPreviewThrottle = () => {
        if (previewTimer) {
            GLib.source_remove(previewTimer);
            previewTimer = 0;
        }
        pendingPreviewK = null;
        lastPreviewK = null;
    };

    const call = (method, params, cb = null) => Gio.DBus.session.call(CORE[0], CORE[1],
        method === 'Get' ? 'org.freedesktop.DBus.Properties' : CORE[2], method, params, null,
        Gio.DBusCallFlags.NONE, 2000, life.cancel, (c, res) => {
            let out = null;
            try { out = c.call_finish(res); } catch (e) { /* no Core: the pill stays off */ }
            if (life.alive() && cb) cb(out);
        });

    const sendPreviewNow = (k) => {
        lastPreviewAt = GLib.get_monotonic_time() / 1000;
        lastPreviewK = k;
        pendingPreviewK = null;
        call('PreviewNightLight', new GLib.Variant('(u)', [k]));
    };
    // Leading + trailing throttle at NIGHT_PREVIEW_STEP_MS with deduplication
    // so dragging the slider stays within the Core's gamma commit cadence.
    const pushPreview = (k) => {
        if (pendingPreviewK === null && k === lastPreviewK) return;
        pendingPreviewK = k;
        if (previewTimer) return;
        const now = GLib.get_monotonic_time() / 1000;
        const wait = Math.ceil(lastPreviewAt + NIGHT_PREVIEW_STEP_MS - now);
        if (wait <= 0) {
            sendPreviewNow(k);
            return;
        }
        previewTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, wait, () => {
            previewTimer = 0;
            if (life.alive() && pendingPreviewK !== null && pendingPreviewK !== lastPreviewK) {
                sendPreviewNow(pendingPreviewK);
            } else {
                pendingPreviewK = null;
            }
            return GLib.SOURCE_REMOVE;
        });
    };
    const scheduleEndPreview = () => {
        cancelEndPreview();
        endPreviewTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => {
            endPreviewTimer = 0;
            if (!life.alive()) return GLib.SOURCE_REMOVE;
            dragging = false;
            cancelPreviewThrottle();
            call('PreviewNightLight', new GLib.Variant('(u)', [0]));
            syncDetail(); // back to the saved warmth if the save failed
            return GLib.SOURCE_REMOVE;
        });
    };

    const detail = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    // The slider fills from the left and right is warmer, so its value counts
    // up while the kelvin count down. One formula goes both ways.
    const flip = (v) => NIGHT_WARMTH.min + NIGHT_WARMTH.max - v;
    const sliderKelvin = () => flip(Math.round(scale.get_value() / NIGHT_WARMTH.step) * NIGHT_WARMTH.step);
    const syncKelvin = () => {
        const text = `${sliderKelvin()} K`;
        if (kelvin.get_label() === text) return;
        kelvin.set_label(text);
        scale.update_property([Gtk.AccessibleProperty.VALUE_TEXT], [text]);
    };
    const syncDetail = () => {
        if (!detailBuilt || !state) return;
        syncing = true;
        if (!dragging) scale.set_value(flip(Math.min(NIGHT_WARMTH.max, Math.max(NIGHT_WARMTH.min, state.temperature))));
        syncKelvin();
        const { values, note } = nightScheduleMenu(state);
        for (const [v, row] of scheduleRows) {
            row.setCurrent(v === state.schedule);
            row.setValue(values[v]);
        }
        scheduleLine.set_label(note);
        scheduleLine.set_visible(note !== '');
        syncing = false;
    };
    const ensureDetail = () => {
        if (detailBuilt) return;
        detailBuilt = true;
        const head = new Gtk.Box({ spacing: 8 });
        head.add_css_class('qs-sub-head');
        head.append(new Gtk.Label({ label: 'Warmth', xalign: 0, hexpand: true }));
        kelvin = new Gtk.Label({ xalign: 1 });
        kelvin.add_css_class('qs-sub-value');
        head.append(kelvin);
        detail.append(head);
        scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, NIGHT_WARMTH.min, NIGHT_WARMTH.max, NIGHT_WARMTH.step);
        scale.add_css_class('qs-night-warmth');
        scale.set_draw_value(false);
        scale.update_property([Gtk.AccessibleProperty.LABEL], ['Night light warmth']);
        detail.append(scale);

        const scheduleHead = new Gtk.Label({ label: 'Schedule', xalign: 0 });
        scheduleHead.add_css_class('qs-sub-head');
        detail.append(scheduleHead);
        scheduleRows = new Map();
        for (const [value, label] of [['sunset', 'Sunset to sunrise'], ['manual', 'Manual times'], ['always', 'Always on']]) {
            const row = subRow(ctx, label);
            ctx.connect(row.btn, 'clicked', () => {
                if (!life.alive()) return;
                writeNightLight(ctx, { schedule: value });
            });
            detail.append(row.btn);
            scheduleRows.set(value, row);
        }
        scheduleLine = new Gtk.Label({ xalign: 0, wrap: true, max_width_chars: 1, width_chars: 1 });
        scheduleLine.add_css_class('dim-label');
        scheduleLine.add_css_class('qs-night-times');
        detail.append(scheduleLine);
        appendSubLink(ctx, detail, 'Display settings…', () => openSettingsPage(ctx, 'displays'));

        // While the slider moves, the Core shows the warmth at once
        // (PreviewNightLight, throttled to NIGHT_PREVIEW_STEP_MS); the value
        // is saved once it rests, and the preview ends a moment later.
        ctx.connect(scale, 'value-changed', () => {
            if (syncing) return;
            const k = sliderKelvin();
            dragging = true;
            syncKelvin();
            pushPreview(k);
            scheduleSave(k);
            scheduleEndPreview();
        });
        syncDetail();
    };

    const { w, b, sub, rev, syncChecked } = pill('night-light-symbolic', 'Night light', detail);
    b.set_sensitive(false); // until the Core answers
    b.set_tooltip_text('Night light is not ready yet.');
    ctx.connect(rev, 'notify::reveal-child', () => {
        if (rev.get_reveal_child()) ensureDetail();
    });

    const show = (next) => {
        if (!next) return;
        state = next;
        syncing = true;
        b.set_sensitive(true);
        b.set_active(!!state.enabled);
        const line = nightLightStatus(state);
        sub.set_label(line);
        sub.set_visible(line !== '');
        syncing = false;
        syncChecked?.();
        if (state.supported === false) b.set_tooltip_text('These screens cannot show warmer colours, so night light has no effect.');
        else switchTip(b, 'Night light', !!state.enabled);
        syncDetail();
    };
    const parse = (json) => {
        try {
            const v = JSON.parse(json);
            return v && typeof v === 'object' && 'enabled' in v ? v : null;
        } catch (e) {
            return null;
        }
    };
    const refresh = () => {
        if (fetching) return;
        fetching = true;
        call('Get', new GLib.Variant('(ss)', [CORE[2], 'NightLight']), (out) => {
            fetching = false;
            if (out) show(parse(out.deepUnpack()[0].deepUnpack()));
        });
    };
    const subscribe = () => {
        if (subId) return;
        try {
            subId = Gio.DBus.session.signal_subscribe(CORE[0], 'org.freedesktop.DBus.Properties',
                'PropertiesChanged', CORE[1], CORE[2], Gio.DBusSignalFlags.NONE,
                (_c, _sender, _path, _iface, _member, params) => {
                    if (!life.alive()) return;
                    try {
                        const [, changed] = params.deepUnpack();
                        if (changed.NightLight) show(parse(changed.NightLight.deepUnpack()));
                    } catch (e) {
                        ctx.logError(e, '[system-control] NightLight handler threw');
                    }
                });
        } catch (e) {
            ctx.logError(e, '[system-control] could not subscribe to NightLight');
        }
    };
    const unsubscribe = () => {
        if (!subId) return;
        const id = subId;
        subId = 0;
        try { Gio.DBus.session.signal_unsubscribe(id); } catch (e) { /* connection gone */ }
    };

    ctx.connect(b, 'toggled', () => {
        if (syncing || !state) return;
        if (!writeNightLight(ctx, { enabled: b.get_active() })) refresh();
    });

    life.onOpen(() => {
        subscribe();
        refresh();
    });
    life.onClose(() => {
        unsubscribe();
        cancelEndPreview();
        cancelPreviewThrottle();
        flushSave();
        if (dragging) {
            dragging = false;
            call('PreviewNightLight', new GLib.Variant('(u)', [0]));
        }
    });
    life.onCleanup(() => {
        unsubscribe();
        cancelSave();
        cancelEndPreview();
        cancelPreviewThrottle();
    });

    // On hover pre-warm (panel not open yet), fetch initial state once so the
    // pill is ready when clicked. On direct open, life.onOpen runs right after.
    if (!life.isOpen()) refresh();
    place(w, rev);
}

/** The line under the Voice pill. */
function voiceStatus(state) {
    return { on: 'Listening', muted: 'Muted' }[state] ?? '';
}

// The pill starts or ends a conversation. The Core asks for consent and shows
// the microphone's label itself, so the pill only follows Core1.Voice. It gets
// a place once Voice is turned on in Settings.
export function buildVoice(ctx, life, pill, place) {
    const { Gio, GLib } = ctx;
    const CORE = ['org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1'];
    const { w, b, sub } = pill('audio-input-microphone-symbolic', 'Voice');
    let syncing = false;
    let placed = false;
    let subId = 0;
    const show = (state) => {
        const usable = ['off', 'on', 'muted'].includes(state);
        if (usable && !placed) {
            placed = true;
            place(w);
        }
        syncing = true;
        w.set_visible(usable);
        b.set_active(state === 'on' || state === 'muted');
        sub.set_label(voiceStatus(state));
        sub.set_visible(sub.get_label() !== '');
        syncing = false;
    };
    const refresh = () => Gio.DBus.session.call(CORE[0], CORE[1], 'org.freedesktop.DBus.Properties', 'Get',
        new GLib.Variant('(ss)', [CORE[2], 'Voice']), null, Gio.DBusCallFlags.NONE, 2000, life.cancel, (c, res) => {
            let state = null;
            try { state = c.call_finish(res).deepUnpack()[0].deepUnpack(); } catch (e) { /* no Core */ }
            if (life.alive()) show(state);
        });
    const unsubscribe = () => {
        if (!subId) return;
        Gio.DBus.session.signal_unsubscribe(subId);
        subId = 0;
    };
    ctx.connect(b, 'toggled', () => {
        if (syncing) return;
        Gio.DBus.session.call(CORE[0], CORE[1], CORE[2], 'ToggleVoice', null, null,
            Gio.DBusCallFlags.NONE, 2000, life.cancel, (c, res) => {
                try { c.call_finish(res); } catch (e) { ctx.logError(e, 'qs: ToggleVoice failed'); }
                // Consent can take a while. Until then nothing listens.
                if (life.alive()) refresh();
            });
    });
    life.onOpen(() => {
        if (!subId) {
            subId = Gio.DBus.session.signal_subscribe(CORE[0], 'org.freedesktop.DBus.Properties',
                'PropertiesChanged', CORE[1], CORE[2], Gio.DBusSignalFlags.NONE, (_c, _s, _p, _i, _m, params) => {
                    const changed = params.deepUnpack()[1];
                    if (life.alive() && changed.Voice) show(changed.Voice.deepUnpack());
                });
        }
        refresh();
    });
    life.onClose(unsubscribe);
    life.onCleanup(unsubscribe);
    if (!life.isOpen()) refresh();
}

/**
 * The name of a pill and the quiet line under it. Neither asks for the width of
 * its text: a window title in the line would make the whole panel wider.
 */
export function pillText(Gtk, text) {
    const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, valign: Gtk.Align.CENTER });
    const line = { xalign: 0, hexpand: true, ellipsize: 3, width_chars: 1, max_width_chars: 1 };
    const l = new Gtk.Label({ ...line, label: text });
    const sub = new Gtk.Label({ ...line, visible: false });
    sub.add_css_class('qs-subtitle');
    v.append(l);
    v.append(sub);
    return { v, l, sub };
}

/** On while agents may use their hidden screens. Not there until AI workspaces are turned on. */
function buildAgentLock(ctx, life, pill, place) {
    const { w, b, sub } = pill('video-display-symbolic', 'AI workspaces');
    let syncing = false;
    let placed = false;
    let lock = null;
    const show = (state) => {
        if (!life.alive()) return;
        const usable = !!state?.enabled;
        if (usable && !placed) {
            placed = true;
            place(w);
        }
        w.set_visible(usable);
        if (!usable) return;
        syncing = true;
        b.set_active(!state.locked);
        syncing = false;
        sub.set_label(lockText(state));
        sub.set_visible(sub.get_label() !== '');
        b.set_tooltip_text(state.locked
            ? `${lockText(state)}. Agents' apps are frozen. Click to unlock.`
            : "Click to lock. Agents' apps freeze until you unlock.");
    };
    const stop = () => {
        lock?.stop();
        lock = null;
    };
    const start = () => {
        if (!lock) lock = watchLock(ctx, show, (e) => ctx.logError(e, 'qs: AI workspaces lock'));
    };
    ctx.connect(b, 'toggled', () => { if (!syncing) lock?.set(!b.get_active()); });
    life.onOpen(start);
    life.onClose(stop);
    life.onCleanup(stop);
    if (life.isOpen()) start();
}

function openSettingsPage(ctx, page) {
    const { Gio, GLib } = ctx;
    try {
        const root = GLib.getenv('WORKSPACE_ROOT');
        const selfDir = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
        const script = root
            ? GLib.build_filenamev([root, 'workspace-settings', 'run-settings.sh'])
            : GLib.build_filenamev([selfDir, '..', '..', '..', 'workspace-settings', 'run-settings.sh']);
        ctx.spawnDetached(page ? [script, page] : [script], 'settings',
            [`CORE_WAYLAND_DISPLAY=${GLib.getenv('WAYLAND_DISPLAY') || 'wayland-1'}`]);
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

// Subscribe to power-profiles-daemon only while the quick settings panel is
// open. Closing the panel cancels any pending lookup and unsubscribes both
// D-Bus match rules immediately, so a closed bar holds no proxy or signal
// handler and never wakes on daemon property changes.
export function watchPowerProfilesForPanel(ctx, life, onState) {
    let client = null;
    let openCancel = null;
    let everConnected = false;
    let current;
    let switching = false;
    let error = null;

    const emit = () => {
        if (!life.alive()) return;
        const order = client ? availablePowerProfiles(client).reverse() : [];
        current = client ? readPowerProfileProperty(client, 'ActiveProfile') : undefined;
        const running = Boolean(client?.get_name_owner());
        onState({ order, current, running, switching, error });
    };

    const disconnect = () => {
        if (openCancel) {
            openCancel.cancel();
            openCancel = null;
        }
        if (client) {
            client.close();
            client = null;
        }
    };

    const open = () => {
        if (!life.alive() || client || openCancel) return;
        const myCancel = new ctx.Gio.Cancellable();
        openCancel = myCancel;
        watchPowerProfiles(ctx, myCancel, {
            onChanged: (keys) => {
                if (!life.alive() || !client) return;
                if (keys && !keys.has('ActiveProfile') && !keys.has('Profiles')) return;
                emit();
            },
            onOwnerChanged: () => {
                if (!life.alive() || !client) return;
                error = null;
                emit();
            },
        }, (handle) => {
            if (openCancel === myCancel) openCancel = null;
            if (!life.alive() || myCancel.is_cancelled() || !life.isOpen()) {
                handle?.close();
                return;
            }
            if (!handle) {
                if (everConnected) emit();
                return;
            }
            everConnected = true;
            client = handle;
            if (error === DAEMON_MISSING) error = null;
            emit();
        });
    };

    const change = (id) => {
        if (!life.alive() || !client || switching) return;
        if (id === current) {
            emit();
            return;
        }
        error = null;
        switching = true;
        emit();
        setPowerProfile(ctx, client, id, life.cancel, (message) => {
            switching = false;
            error = message;
            if (life.alive() && client) emit();
        });
    };

    life.onOpen(open);
    life.onClose(disconnect);
    life.onCleanup(disconnect);
    if (life.isOpen()) open();
    return { change };
}

export function enable(ctx) {
    const { Gtk } = ctx;

    // Per-instance lifecycle: `disposed` + a shared Cancellable, armed synchronously so every
    // async probe/callback can bail after a reload (no orphaned children, no post-dispose work).
    let disposed = false;
    const cancel = new ctx.Gio.Cancellable();
    const openHooks = [];
    const closeHooks = [];
    ctx.onCleanup(() => {
        disposed = true;
        cancel.cancel();
        openHooks.length = 0;
        closeHooks.length = 0;
    });
    const life = {
        cancel,
        alive: () => !disposed,
        onCleanup: (fn) => ctx.onCleanup(fn),
        onOpen: (fn) => openHooks.push(fn),
        // Runs when the panel closes, so a section can stop what only matters while it shows.
        onClose: (fn) => closeHooks.push(fn),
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
    // The open panel sits where its own hover text would go.
    ctx.connect(btn, 'notify::active', () => btn.set_has_tooltip(!btn.get_active()));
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
        const strip = new Gtk.Box({ spacing: 11, halign: Gtk.Align.CENTER }); // GNOME-cluster air between status icons
        const camIcon = new Gtk.Image({ icon_name: 'camera-web-symbolic', pixel_size: 14, visible: false });
        const micIcon = new Gtk.Image({ icon_name: 'audio-input-microphone-symbolic', pixel_size: 14, visible: false });
        const netIcon = new Gtk.Image({ icon_name: 'network-offline-symbolic', pixel_size: 14, visible: false });
        const btIcon = new Gtk.Image({ icon_name: 'bluetooth-active-symbolic', pixel_size: 14, visible: false });
        const dndIcon = new Gtk.Image({ icon_name: 'notifications-disabled-symbolic', pixel_size: 14, visible: false });
        const volIcon = new Gtk.Image({ icon_name: 'audio-volume-high-symbolic', pixel_size: 14, visible: false });
        const powerIcon = new Gtk.Image({ icon_name: 'system-shutdown-symbolic', pixel_size: 14 });
        for (const i of [camIcon, micIcon, netIcon, btIcon, dndIcon, volIcon, powerIcon]) strip.append(i);
        btn.set_child(strip);
        camIcon.set_tooltip_text('Camera in use');
        micIcon.set_tooltip_text('Microphone in use');
        dndIcon.set_tooltip_text('Do not disturb');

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

        // The small pw-cli listing is enough when there are no capture streams.
        // When one exists, a single pw-dump gives both indicators the actual links.
        let privGen = 0;
        let indicators = captureIndicators(null);
        let privacyReading = false;
        let privacyPending = false;
        const portalFacts = procFacts(ctx);
        const isPortalPid = (pid) => isScreencastPortalPid(portalFacts, pid);
        const refreshPrivacy = (attempt = 0) => {
            if (!indicators.camera) camIcon.set_visible(false);
            if (!indicators.microphone) micIcon.set_visible(false);
            if (!indicators.camera && !indicators.microphone) return;
            if (privacyReading) {
                privacyPending = true;
                return;
            }
            privacyReading = true;
            const g = ++privGen;
            const finish = (ok) => {
                privacyReading = false;
                if (privacyPending) {
                    privacyPending = false;
                    refreshPrivacy();
                } else if (!ok) {
                    retryLater(ctx, life, attempt, () => {
                        if (g === privGen) refreshPrivacy(attempt + 1);
                    });
                }
            };
            probeSpawn(ctx, life, ['env', 'LC_ALL=C', 'pw-cli', 'ls', 'Node'], (ok, out) => {
                if (!ok) {
                    finish(false);
                    return;
                }
                const hasAudio = indicators.microphone && out.includes('Stream/Input/Audio');
                const hasVideo = indicators.camera && out.includes('Stream/Input/Video');
                if (!hasAudio) micIcon.set_visible(false);
                if (!hasVideo) camIcon.set_visible(false);
                if (!hasAudio && !hasVideo) return finish(true);
                spawnBounded(ctx, life, ['env', 'LC_ALL=C', 'pw-dump'], PRIVACY_MAX_DUMP_BYTES,
                    (dumped, dump) => {
                        const privacy = dumped ? capturePrivacy(dump, isPortalPid) : null;
                        if (!privacy) {
                            // A capture stream is open and nobody can say what it
                            // records: show the icon until a read works again.
                            if (hasVideo && indicators.camera) camIcon.set_visible(true);
                            if (hasAudio && indicators.microphone && !micIcon.get_visible()) {
                                micIcon.set_visible(true);
                                micIcon.set_tooltip_text('Microphone may be in use');
                            }
                            finish(false);
                            return;
                        }
                        const { camera, micApps } = privacy;
                        camIcon.set_visible(indicators.camera && camera);
                        micIcon.set_visible(indicators.microphone && micApps.length > 0);
                        micIcon.set_tooltip_text(['Microphone in use', ...micApps].join('\n'));
                        finish(true);
                    });
            });
        };

        // When to re-read volume and privacy. The default sink's volume and mute
        // follow `pactl subscribe` (started at the end of enable(), shared with the
        // volume sliders). The privacy icons follow `pw-mon`, because a capture stream
        // starting or stopping adds or removes a PipeWire node, and each burst of
        // node and link events is answered with one probe (pw-mon prints the
        // whole graph when it starts, which gives the first one). pw-mon only
        // triggers the probe and is never parsed for stream state, because it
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
        let pwFeed = pwMonGraphEvents();
        privacyLive = lineChild(ctx, life, ['pw-mon', '-o', '-a'], {
            onStart: (restarted) => {
                pwFeed = pwMonGraphEvents(); // a new pw-mon lists every node again
                // A restarted PipeWire may have no nodes to list yet, which would
                // leave a capture icon from before the restart on screen.
                if (restarted) bouncePriv(refreshPrivacy);
            },
            onLine: (line) => {
                if (pwFeed(line)) bouncePriv(refreshPrivacy);
            },
        });
        void import('../../../workspace-theme/config-path.js').then(({ watchConfig, resolveConfigPath }) => {
            if (!life.alive()) return;
            const updateIndicators = () => {
                let next;
                try {
                    const path = resolveConfigPath();
                    const text = path ? new TextDecoder().decode(ctx.GLib.file_get_contents(path)[1]) : 'null';
                    next = captureIndicators(JSON.parse(text));
                } catch { return; }
                if (indicators.camera === next.camera && indicators.microphone === next.microphone) return;
                indicators = next;
                refreshPrivacy();
            };
            updateIndicators();
            const privacyWatch = watchConfig(updateIndicators);
            life.onCleanup(() => privacyWatch.cancel());
        }).catch((error) => ctx.logError(error, 'Could not watch the capture indicator settings'));
        refreshVol();
        if (!privacyLive) refreshPrivacy();
        // Opening the panel also refreshes status after a missed event or failed read.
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
<node><interface name="org.workspacedesktop.Notifications1">
  <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
  <signal name="Changed"/>
</interface></node>`);
            DndProxy(ctx.Gio.DBus.session, 'org.workspacedesktop.Notifications', '/org/workspacedesktop/Notifications',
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

    const pop = barPopover(Gtk);
    pop.add_css_class('workspace-menu');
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

    // Build Quick Settings popover sections lazily on first open so startup
    // skips probe subprocesses, popover widgets, and hidden MPRIS proxies
    // while keeping the bar status indicators live from login.
    let panelBuilt = false;
    const ensurePanelBuilt = () => {
        if (panelBuilt) return;
        panelBuilt = true;
        for (const build of [buildHeader, buildVolume, buildBrightness, buildToggleGrid, buildMedia]) {
            let w = null;
            try {
                w = build(ctx, life);
            } catch (e) {
                ctx.logError(e, 'section builder threw');
            }
            if (w) panel.append(w);
        }
    };

    // Start building when the pointer reaches the button: the sections' probes
    // (pactl, the backlight list, the network and Bluetooth state) answer
    // asynchronously, and a build that waits for the click opens on a panel
    // whose sections fill in after it appeared. A keyboard open builds on open.
    const warm = new Gtk.EventControllerMotion();
    ctx.connect(warm, 'enter', () => ensurePanelBuilt());
    btn.add_controller(warm);

    const place = () => pop.set_position(positionAway(Gtk, ctx.barEdge));
    place();
    ctx.connect(btn, 'notify::active', () => {
        if (!btn.get_active()) {
            for (const h of closeHooks) {
                try {
                    h();
                } catch (e) {
                    ctx.logError(e, 'close hook threw');
                }
            }
            return;
        }
        ensurePanelBuilt();
        place(); // re-read the edge so a live edge flip tracks (matches settings-gear)
        for (const h of openHooks) {
            try {
                h();
            } catch (e) {
                ctx.logError(e, 'open-refresh threw');
            }
        }
    });

    // One `pactl subscribe` for this bar, fanned out to the indicator and the
    // volume sliders through life.onAudioEvent. Without pactl (wpctl alone) no
    // event reports a volume change, so the readers poll at the old 10 s rate.
    const audioLive = watchAudio(ctx, life, fanAudio);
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
