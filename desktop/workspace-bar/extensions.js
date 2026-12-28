// workspace-bar ExtensionHost — disk-loaded, hot-reloadable bar extensions.
//
// An extension is a DIRECTORY containing:
//   - metadata.json : { uuid, name, position: start|center|end, order?, "api-version" }
//                     read + validated BEFORE any of the extension's code runs (the
//                     security/forward-compat gate).
//   - extension.js  : ESM with a required `enable(ctx) -> Gtk.Widget | { widget, ... }`
//                     and optional `disable()` / `load(ctx)` / `unload()`.
//
// Extensions acquire resources THROUGH `ctx` (tracked timers/handlers/subscriptions),
// so a reload or unload frees everything with no leaked timers or ghost widgets.
//
// Roots, in order: the built-in dir (next to this file) then the user dir under XDG
// data. On uuid collision the USER copy wins (override). Both are watched at runtime,
// so adding / editing / removing an extension takes effect live — no bar restart.
//
// LIMIT (honest): extensions run in-process; GJS has no sandbox. A synchronous infinite
// loop or a native abort in an extension WILL freeze/kill the bar. `ctx` guards every
// callback against THROWS, and only trusted dirs are loaded — this is supply-chain
// hygiene, not isolation. True containment needs out-of-process applets (future).

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { sendNotification } from './notify.js';
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GObject from 'gi://GObject';
import System from 'system';
import { FaultLedger, LOAD_FAILED, crumbMark, crumbClear, crumbDrop, crumbReadStale, SLOW_CALLBACK_MS } from './faults.js';
// Apps launched by extensions go through the launcher's helpers (see ctx.launchApp).
import { openUriOnCore, spawnArgvOnCore, spawnOnCore } from '../workspace-launcher/apps.js';
import { isDotName, pickInstallDirs } from './install-dirs.js';
import { snapshotEntries } from './menuentry.js';
import { classifyExtensionSource, classifyQuarantineCode } from './inspect.js';

const BAR_API_VERSION = 1;
const POSITIONS = ['start', 'center', 'end'];
const DEBOUNCE_MS = 150;

// Live adds skip every dot name: the settings installer works in `.staging-*` and
// `.old-*` folders, and the real name arrives 150 ms later. Startup discovery and
// the restore scan use pickInstallDirs (install-dirs.js), which also accepts a
// parked `.old-*` copy when it is the only copy of its uuid.
const isInstallTemp = isDotName;

/// The uuid in `dir`'s metadata.json, or null when it is missing or does not
/// parse. No other validation: _readManifest does that before a load.
function manifestUuid(dir) {
    try {
        const [ok, bytes] = GLib.file_get_contents(GLib.build_filenamev([dir, 'metadata.json']));
        const m = ok ? JSON.parse(new TextDecoder().decode(bytes)) : null;
        return typeof m?.uuid === 'string' && m.uuid ? m.uuid : null;
    } catch (e) {
        return null;
    }
}

/// The folders startup discovery loads from `root`: subdirectories with a
/// metadata.json, in enumeration order, filtered by pickInstallDirs. A missing
/// root gives an empty list.
///
/// Without that filter, a leftover `.old-<uuid>` had the same root rank as the
/// real folder, so whichever came LAST in filesystem order won: the old code could
/// end up mounted, and the other copy's enable() still ran first.
export function extensionDirsIn(root) {
    let en;
    try {
        en = Gio.File.new_for_path(root).enumerate_children(
            'standard::name,standard::type',
            Gio.FileQueryInfoFlags.NONE,
            null
        );
    } catch (e) {
        return []; // root missing — fine
    }
    const entries = [];
    try {
        let info;
        while ((info = en.next_file(null)) !== null) {
            if (info.get_file_type() !== Gio.FileType.DIRECTORY) continue;
            const name = info.get_name();
            const manifestPath = GLib.build_filenamev([root, name, 'metadata.json']);
            if (!Gio.File.new_for_path(manifestPath).query_exists(null)) continue;
            // Only the uuid, to pair a parked copy with its real folder. A manifest
            // that does not parse still loads (and fails) under its own name.
            entries.push({ name, uuid: manifestUuid(GLib.build_filenamev([root, name])) });
        }
    } finally {
        try {
            en.close(null); // don't leak the dir fd
        } catch (e) {}
    }
    return pickInstallDirs(entries).map((name) => GLib.build_filenamev([root, name]));
}

// Process-wide fault ledger (Stage 1 extension isolation). Shared across every
// ExtensionHost in this bar process — a crash takes the whole process down, so
// attribution and quarantine are process-global, not per-instance. Built lazily,
// and on first build consumes the crash breadcrumb the PREVIOUS bar process may
// have left: if it died mid-entry, the extension that was running gets a hard
// strike (→ quarantine at 3), so a crash-looping extension is disabled instead of
// taking the bar down every login.
let _ledger = null;
function ledger() {
    if (!_ledger) {
        _ledger = new FaultLedger();
        const stale = crumbReadStale();
        if (stale) {
            const q = _ledger.hardStrike(stale.uuid, `crashed the bar during ${stale.phase}`);
            log(`[bar/ext] previous bar process crashed while running ${stale.uuid} (${stale.phase})`
                + (q ? ': now QUARANTINED after repeated crashes' : ''));
        }
    }
    return _ledger;
}

/** Initialize the fault ledger once during bar startup so inspect calls stay read-only. */
export function initFaultLedger() {
    ledger();
}

export function inspectQuarantined() {
    if (!_ledger) return [];
    return _ledger.quarantinedUuids().map((uuid) => {
        const st = _ledger.strikes(uuid);
        return {
            uuid,
            code: classifyQuarantineCode(st.reason),
            hardStrikes: st.hard,
            softStrikes: st.soft,
        };
    });
}

// Every live host, so a runtime quarantine (a soft strike tripping the threshold)
// can tear the offending extension down in EVERY bar it's mounted on — not just
// wait for the next reload, by which time it's still blocking the main loop.
const _hosts = new Set();
// Per-uuid LOAD GENERATION: bumped on every quarantine transition (set OR
// clear). An async _loadExtension captures the generation before its await and
// bails if it changed — a load started before a quarantine can otherwise
// resume after recovery, tear down the freshly re-enabled instance and mount
// STALE code (bot review).
const _loadGen = new Map();
function bumpLoadGen(uuid) {
    _loadGen.set(uuid, (_loadGen.get(uuid) ?? 0) + 1);
}
// Editor rows (and anything else showing quarantine state) subscribe here so a
// re-quarantine at ANY later moment restores their warning immediately — a
// fixed-delay recheck could always be outrun by a slower discovery failure
// (bot review). Returns an unsubscribe function.
const _quarantineWatchers = new Set();
export function onQuarantineChanged(cb) {
    _quarantineWatchers.add(cb);
    return () => _quarantineWatchers.delete(cb);
}
function fireQuarantineChanged(uuid) {
    for (const cb of [..._quarantineWatchers]) {
        try {
            cb(uuid);
        } catch (e) {
            logError(e, '[bar/ext] quarantine watcher threw');
        }
    }
}
function notifyQuarantined(uuid) {
    bumpLoadGen(uuid);
    fireQuarantineChanged(uuid);
    for (const h of _hosts) {
        try {
            h._onQuarantined(uuid);
        } catch (e) {
            logError(e, `[bar/ext] quarantine teardown of ${uuid} failed`);
        }
    }
    announceQuarantine(uuid);
}
// A quarantine used to be a line in the log and a ⚠ in the bar editor, and a
// user who had not opened the editor saw only that a button was gone. Say it
// where they are looking, once per uuid per process, with the way back.
const _announced = new Set();
function announceQuarantine(uuid) {
    if (_announced.has(uuid)) return;
    _announced.add(uuid);
    let name = uuid;
    for (const h of _hosts) {
        const dir = h._knownDirs.get(uuid);
        if (!dir) continue;
        try {
            name = h._readManifest(dir).name || uuid;
            break;
        } catch (e) { /* the uuid is a fine fallback */ }
    }
    const reason = ledger().reason(uuid);
    sendNotification({
        summary: `${name} was disabled`,
        body: reason
            ? `Disabled after repeated errors: ${reason}. Other bar items still work.`
            : 'Disabled after repeated errors. Other bar items still work.',
        icon: 'dialog-warning-symbolic',
        actions: [{ key: 'reenable', label: 'Turn back on' }],
        timeoutMs: 0,
        onAction: (key) => {
            if (key !== 'reenable') return;
            _announced.delete(uuid); // if it trips again, say so again
            const host = [..._hosts].find((h) => !h._disposed);
            if (host) host.clearQuarantine(uuid);
        },
    });
}

// The built-in extensions live next to THIS module (resolved from its own URL, never
// the process CWD, so the bar finds them wherever it's launched from).
const SELF_DIR = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const BUILTIN_DIR = GLib.build_filenamev([SELF_DIR, 'extensions']);
// A package's shell tree is root's. Its extensions must be too, like the code that
// loads them. In a home install or a checkout both are the user's.
const BUILTIN_IS_ROOTS = Gio.File.new_for_uri(import.meta.url)
    .query_info('owner::user', Gio.FileQueryInfoFlags.NONE, null)
    .get_attribute_string('owner::user') === 'root';
// Only a checkout reloads the built-in extensions when their files change. In an
// installed shell a change is an update. The modules they import stay the old ones
// until the bar starts again, and the mix failed to load: an update switched off the
// dash and quick settings, with the power menu in it.
const BUILTIN_RELOADS = GLib.file_test(
    GLib.build_filenamev([SELF_DIR, '..', 'workspace-core', 'Cargo.toml']), GLib.FileTest.EXISTS);
/** Which file this module is, or '' while an update is replacing it. */
function ownFile() {
    try {
        const info = Gio.File.new_for_uri(import.meta.url).query_info(
            'unix::inode,time::modified', Gio.FileQueryInfoFlags.NONE, null);
        return `${info.get_attribute_uint64('unix::inode')}-${info.get_attribute_uint64('time::modified')}`;
    } catch (e) {
        return '';
    }
}
const STARTED_FROM = ownFile();
const USER_DIR = GLib.build_filenamev([
    GLib.get_user_data_dir(),
    'workspace',
    'bar',
    'extensions',
]);
// Where a DISTRIBUTION or an administrator ships extensions: root-owned, so a
// spin can add its own set without touching the shell tree or the user's home.
const SYSTEM_DIRS = [
    '/usr/local/share/workspace/extensions',
    '/usr/share/workspace/extensions',
];
// Extra roots for a session (colon-separated): a dev checkout, a distro spin's
// overlay under /opt — trusted like the user dir (owned by the user).
// The path as the kernel sees it: every symlink component resolved, so the
// ownership walk below looks at the directories that really hold the files and
// not at the names that point there. Absent components are kept as
// given from the first one that does not exist. Every symlink followed on the
// way is reported too, so its own parents can be judged: an alias sitting in
// another account's directory can be re-pointed at will, however sound its
// current target. `null` for a link loop.
function realPath(path, links = []) {
    // Components are resolved IN FILESYSTEM ORDER: a `..` applies to whatever the
    // components before it resolved to, links included, never to the name as
    // written. Normalising `..` away first (canonicalize_filename does) would
    // turn `pivot/../checkout` with `pivot -> /srv/shared/sub` into a different
    // directory than the kernel opens.
    const queue = path.split('/').filter(Boolean);
    let cur = '/';
    let hops = 0;
    while (queue.length) {
        const part = queue.shift();
        if (part === '.') continue;
        if (part === '..') { cur = GLib.path_get_dirname(cur); continue; }
        const next = GLib.build_filenamev([cur, part]);
        let info;
        try {
            info = Gio.File.new_for_path(next).query_info(
                'standard::is-symlink,standard::symlink-target',
                Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS,
                null
            );
        } catch (e) {
            return { path: GLib.build_filenamev([next, ...queue]), links }; // absent from here on
        }
        if (info.get_is_symlink()) {
            if (++hops > 40) return null;
            links.push(next);
            const target = info.get_symlink_target() || '';
            if (GLib.path_is_absolute(target)) cur = '/';
            queue.unshift(...target.split('/').filter(Boolean));
            continue;
        }
        cur = next;
    }
    return { path: cur, links };
}

// One path component and everything above it, NOT following links: owned by
// root or by the user, and (for a directory) not group/other-writable, except
// a sticky world-writable directory such as /tmp where others may create
// entries but cannot rename or remove ours. Absent components are skipped:
// the ancestors that exist decide. Returns the reason it fails, or null.
function chainProblem(path, { strictLeaf = false } = {}) {
    let p = path;
    let leaf = true;
    for (;;) {
        let info;
        try {
            info = Gio.File.new_for_path(p).query_info(
                'unix::mode,owner::user,standard::type,standard::is-symlink',
                Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS,
                null
            );
        } catch (e) {
            info = null;
        }
        if (info) {
            const owner = info.get_attribute_string('owner::user');
            if (owner !== 'root' && owner !== GLib.get_user_name()) return `${p} is owned by ${owner}`;
            if (!info.get_is_symlink()) {
                if (info.get_file_type() !== Gio.FileType.DIRECTORY) return `${p} is not a directory`;
                const mode = info.get_attribute_uint32('unix::mode');
                // The sticky exception is for ANCESTORS (/tmp): others may add
                // entries there but not touch ours. The leaf is where the entries
                // ARE, so a sticky writable root still lets another account add
                // an extension of its own to it. No exception there.
                if (mode & 0o022 && !(mode & 0o1000 && !(strictLeaf && leaf))) return `${p} is group/other-writable`;
            }
        }
        leaf = false;
        const parent = GLib.path_get_dirname(p);
        if (parent === p) return null;
        p = parent;
    }
}

// A root is only as trustworthy as the directories above it: an extension
// directory whose root, or any ancestor of it, another account can write to
// could be swapped between the trust check and the import. Three
// chains are judged: the path as written, every symlink followed on the way
// (each with its own parents), and the resolved path. Returns the resolved
// path to use as the root, or throws with the reason.
function trustedRoot(root) {
    const resolved = realPath(root);
    if (!resolved) throw new Error(`${root}: symlink loop`);
    for (const chain of resolved.links) {
        const problem = chainProblem(chain);
        if (problem) throw new Error(problem);
    }
    for (const chain of [root, resolved.path]) {
        const problem = chainProblem(chain, { strictLeaf: true });
        if (problem) throw new Error(problem);
    }
    return resolved.path;
}

const EXTRA_ROOTS = (GLib.getenv('WORKSPACE_EXTENSION_ROOTS') || '')
    .split(':')
    .map((p) => p.trim())
    .filter((p) => p && GLib.path_is_absolute(p))
    // RESOLVED, not merely normalised: the root the bar loads from is the
    // directory the files really live in, with every link followed and every
    // `..` applied to what came before it, never an alias someone else could
    // re-point. A root spelled with a trailing slash or a `..` would
    // otherwise rank its own children as outside itself. Duplicates of the
    // fixed roots are dropped so every root keeps exactly one rank.
    .flatMap((p) => {
        try {
            return [trustedRoot(p)];
        } catch (e) {
            log(`[bar/host] ignoring extension root ${p}: ${e.message}`);
            return [];
        }
    })
    .filter((p) => p !== BUILTIN_DIR && p !== USER_DIR && !SYSTEM_DIRS.includes(p));

// Every root, LOWEST precedence first: on a uuid collision the later root wins.
// That preserves the old rule (the user's copy overrides the built-in) and slots
// the system and extra roots between: built-in < system < extra < user.
const ROOTS = [BUILTIN_DIR, ...SYSTEM_DIRS, ...EXTRA_ROOTS, USER_DIR];

// The precedence rank of the root claiming `dir` (highest match wins so nested
// roots resolve to the more specific one), or -1 for a path under no root.
function rootRank(dir) {
    for (let i = ROOTS.length - 1; i >= 0; i--) {
        if (dir === ROOTS[i] || dir.startsWith(ROOTS[i] + '/')) return i;
    }
    return -1;
}
const rootOf = (dir) => ROOTS[rootRank(dir)] ?? null;
const isSystemDir = (dir) => SYSTEM_DIRS.some((r) => dir === r || dir.startsWith(r + '/'));

// Wrap an extension callback so a THROW is logged and contained instead of escaping
// into the GTK main loop. For GLib sources, returning SOURCE_REMOVE on throw kills only
// that one timer rather than letting the exception abort the loop.
// Nanoseconds this thread has spent WAITING for a CPU (Linux: the second field
// of /proc/thread-self/schedstat, run-queue wait). Wall-clock time is the wrong
// ruler for blame: a callback that took a second because every core was busy
// compiling did not hold anything — it was queued like everyone else. But CPU
// time alone is the wrong ruler too: a callback that blocks on a synchronous
// D-Bus call or a file read holds the main loop just as surely while using no
// CPU. So the charge is wall time MINUS run-queue wait: everything the
// callback did, minus the time the machine kept it from doing anything.
// ~10us a read, so two reads per callback are cheap. -1 when unavailable (not
// Linux, or /proc not mounted), in which case wall time is all there is.
function threadRunqueueWaitNs() {
    try {
        const [ok, bytes] = GLib.file_get_contents('/proc/thread-self/schedstat');
        if (!ok) return -1;
        // A JS number is exact below 2^53 ns, which is 104 days of waiting for
        // ONE thread; the bar's main thread does not get there in a session.
        const fields = new TextDecoder().decode(bytes).trim().split(/\s+/);
        if (fields.length < 3) return -1;
        const n = Number(fields[1]);
        return Number.isFinite(n) ? n : -1;
    } catch (e) {
        return -1;
    }
}
// Once per uuid per this many ms, log a callback that was slow on the wall clock
// but cheap on the CPU. It is information, not a fault, and a busy machine would
// otherwise fill the log with it.
const STARVED_LOG_EVERY_MS = 60 * 1000;
const _starvedLoggedAt = new Map();

function guard(uuid, fn) {
    return (...args) => {
        // A callback already queued on another host must stop too. For timers,
        // SOURCE_REMOVE also prevents an overdue source from running again.
        if (ledger().isQuarantined(uuid)) return GLib.SOURCE_REMOVE;
        // Breadcrumb BEFORE the call: if this callback hangs (sync infinite loop)
        // or native-aborts, the process dies with the breadcrumb still set, so the
        // next bar start attributes the crash to this extension. Cleared on return.
        const crumb = crumbMark(uuid, 'cb');
        const t0 = GLib.get_monotonic_time();
        const w0 = threadRunqueueWaitNs();
        try {
            return fn(...args);
        } catch (e) {
            logError(e, `[bar/ext ${uuid}] callback threw`);
            return GLib.SOURCE_REMOVE;
        } finally {
            const wallMs = (GLib.get_monotonic_time() - t0) / 1000;
            crumbClear(crumb);
            if (wallMs > SLOW_CALLBACK_MS && !ledger().isQuarantined(uuid)) {
                // The strike is for holding the main loop: the time this callback
                // was on the clock MINUS the time it spent queued for a CPU.
                // Eighteen strikes on this machine — every one during a release
                // build on all cores — took the quick-settings menu away for the
                // rest of the day, and the extension had done ten milliseconds of
                // work each time. Without schedstat (no /proc) wall time is all
                // there is, as before.
                const w1 = w0 >= 0 ? threadRunqueueWaitNs() : -1;
                const waitedMs = w0 >= 0 && w1 >= 0 ? Math.max(0, (w1 - w0) / 1e6) : 0;
                const cpuMs = Math.max(0, wallMs - waitedMs);
                if (cpuMs > SLOW_CALLBACK_MS) {
                    // Soft fault: a callback that held the single main-loop thread past
                    // the threshold blocked every other extension and the bar's own
                    // paint. Strike it — enough soft strikes quarantine a chronically-
                    // janky extension.
                    const q = ledger().softStrike(uuid,
                        `callback held the bar ${Math.round(cpuMs)}ms`);
                    log(`[bar/ext ${uuid}] slow callback held the main loop `
                        + `${Math.round(cpuMs)}ms (${Math.round(wallMs)}ms on the clock, `
                        + `${Math.round(waitedMs)}ms of it queued for a CPU)`
                        + (q ? ': now QUARANTINED (repeated jank)' : ''));
                    // Defer widget teardown past this callback. The guard blocks
                    // further calls as soon as the ledger trips quarantine.
                    if (q) notifyQuarantined(uuid);
                } else {
                    const now = GLib.get_monotonic_time() / 1000;
                    if (now - (_starvedLoggedAt.get(uuid) ?? -Infinity) > STARVED_LOG_EVERY_MS) {
                        _starvedLoggedAt.set(uuid, now);
                        log(`[bar/ext ${uuid}] callback took ${Math.round(wallMs)}ms on the `
                            + `clock but spent ${Math.round(waitedMs)}ms of it queued for a `
                            + `CPU; the machine was busy, not the extension, so no strike`);
                    }
                }
            }
        }
    };
}

// Process-wide hot-reload generations keyed by extension entry file path.
// Incremented when a file monitor sees a disk change, an import fails, or
// quarantine clears, so reloads on the same bar reuse one ESM URL while each
// bar host keeps its own module instance.
const _hotReloadGen = new Map();
let _nextHostKey = 0;
// Modules whose enable() ran and whose disable() has not: a mounted instance,
// or one whose enable() threw or whose load was discarded after it. Such a
// module must not be enabled again (see _loadExtensionInner).
const _liveModules = new WeakSet();

function bumpHotReloadGen(dir) {
    const jsPath = GLib.build_filenamev([dir, 'extension.js']);
    _hotReloadGen.set(jsPath, (_hotReloadGen.get(jsPath) ?? 0) + 1);
}

export class ExtensionHost {
    // `slots` = { start, center, end } persistent Gtk.Box already set on the bar.
    // `core` / `ws` = the shared workspace-core D-Bus proxies (built once in bar.js).
    constructor({ hostKey, slots, core, ws, getBarEdge, getBarSize, getBarMargin, getBarNamespace, barFill, onItemsChanged }) {
        this._hostKey = typeof hostKey === 'string' && hostKey.length
            ? hostKey
            : `host-${++_nextHostKey}`;
        this._slots = slots;
        this._core = core;
        this._ws = ws;
        this._getBarEdge = typeof getBarEdge === 'function' ? getBarEdge : () => 'top';
        this._barFill = barFill === true;
        this._getBarNamespace = getBarNamespace ?? (() => '');
        this._getBarSize = typeof getBarSize === 'function' ? getBarSize : () => 0;
        this._onItemsChanged = typeof onItemsChanged === 'function' ? onItemsChanged : () => {};
        this._getBarMargin = typeof getBarMargin === 'function' ? getBarMargin : () => ({ top: 0, right: 0, bottom: 0, left: 0 });

        this._exts = new Map(); // uuid -> entry
        this._byDir = new Map(); // dir  -> uuid
        this._pendingRootAdds = new Map(); // dir  -> debounce source id
        _hosts.add(this); // for process-wide runtime-quarantine teardown

        this._currentWs = 0;
        this._wsListeners = new Set();
        this._rootMonitors = [];
        this._spacers = []; // [{widget, slot}] — config-only empty flex/space items
        // Whether UNLISTED extensions auto-mount (bar config `autoMount`; default true).
        // false = opt-in bars (docks): only explicit items[] entries mount.
        this._autoMount = true;
        // uuids whose MANIFEST opts out of auto-mounting (`"auto-mount": false`) — e.g.
        // the dock pair, which belongs on a purpose-built dock bar, not every bar.
        this._optIn = new Set();
        // Per-uuid PLACEMENT OVERRIDE from the config items[]. An extension NOT in this map
        // auto-mounts at its manifest position/order exactly as before (additive — an override
        // can never hide or displace an unlisted extension). uuid -> {slot|null, order|null, enabled}.
        this._placement = new Map();
        // uuid -> winning dir (USER > BUILTIN), kept even for hidden/unloaded exts so the editor
        // palette can offer them (and re-enable / re-load resolves the right dir).
        this._knownDirs = new Map();
        this._names = new Map(); // uuid -> friendly name, kept after teardown so a HIDDEN ext still
        // shows its name (not the raw uuid) in the editor's "+ Add extension" palette.
        this._loading = new Set(); // uuids with a re-enable load in flight (coalesce duplicates)
        // Fired after any mount/unmount of host content (extension widgets), INCLUDING the
        // async ones a reconcile-time caller can't see complete (a re-enable mounts only
        // after its dynamic import resolves). bar.js wires the in-bar editor's marker
        // re-sync here. Throws are contained — a chrome hiccup must never break a load.
        this.onContentChanged = null;
        // Extensions that asked to hear about bar geometry changes (ctx.onBarChanged) —
        // a dock re-orients and re-scales its icon stack when the bar moves to a side
        // edge or its thickness changes.
        this._barListeners = new Set();
    }

    // bar.js calls this from its surface reconcile when the edge or size actually changed.
    notifyBarChanged() {
        for (const cb of [...this._barListeners]) {
            try {
                cb({ edge: this._getBarEdge(), size: this._getBarSize() });
            } catch (e) {
                logError(e, '[bar/host] onBarChanged listener threw');
            }
        }
    }

    _notifyContentChanged() {
        if (!this.onContentChanged) return;
        try {
            this.onContentChanged();
        } catch (e) {
            logError(e, '[bar/host] onContentChanged threw');
        }
    }

    start() {
        // Make the user dir exist so its FileMonitor has something to watch.
        try {
            GLib.mkdir_with_parents(USER_DIR, 0o755);
        } catch (e) {
            logError(e, '[bar/host] could not create user extension dir');
        }

        // Seed the active workspace, then keep it current via a SINGLE signal sub that
        // fans out to every extension's onActiveChanged listener. The seed RETRIES while
        // the Core isn't up yet (the bar can start first): ActiveChanged only fires on a
        // *change*, so without a successful seed the switcher would be stuck showing
        // ws 0 (and setLayout would target it) until the user happened to switch.
        this._seedCurrentWs(0);
        this._wsSignalId = this._ws.connectSignal('ActiveChanged', (_p, _s, [id]) =>
            this._setCurrentWs(id)
        );

        // Discover sequentially (BUILTIN fully, THEN USER) so a USER override resolves
        // deterministically against its built-in, then install the runtime watchers.
        this._discoverAll().catch((e) => logError(e, '[bar/host] discovery failed'));
    }

    async _discoverAll() {
        if (this._disposed) return; // the bar was destroyed while discovery was queued
        // Lowest-precedence root first, so an override resolves deterministically
        // against what it overrides (the skip in _loadExtensionInner keys on rank).
        for (const root of ROOTS) await this._discoverRoot(root);
        if (this._disposed) return;
        // Watch the roots that exist. One that is absent gets its PARENT watched
        // instead, so a system root created after the bar started (a package
        // installed mid-session) is discovered without a reload; if the parent is
        // absent too (/usr/share/workspace never created) there is nothing to
        // watch, and the next reload picks it up — not worth a poll on every
        // distro that ships no extensions.
        for (const root of ROOTS) {
            if (GLib.file_test(root, GLib.FileTest.IS_DIR) || root === USER_DIR) {
                this._watchRoot(root);
            } else {
                this._watchParent(root);
            }
        }
    }

    // Tear the WHOLE host down — its bar is being destroyed (multi-bar reconcile).
    // Frees every extension (their ctx-tracked timers/signals/monitors), the root
    // watchers, pending debounces and the shared workspace subscription. Not
    // restartable; in-flight async loads bail on the flag.
    dispose() {
        this._disposed = true;
        _hosts.delete(this);
        for (const uuid of [...this._exts.keys()]) {
            this._teardown(uuid, /*keepMonitor=*/ false);
        }
        this._parentMonitors?.clear();
        for (const m of this._rootMonitors) {
            try {
                m.cancel();
            } catch (e) {}
        }
        this._rootMonitors = [];
        for (const id of this._pendingRootAdds.values()) GLib.source_remove(id);
        this._pendingRootAdds.clear();
        if (this._rootRecovery) {
            for (const id of this._rootRecovery.values()) GLib.source_remove(id);
            this._rootRecovery.clear();
        }
        if (this._seedRetry) {
            GLib.source_remove(this._seedRetry);
            this._seedRetry = 0;
        }
        if (this._wsSignalId) {
            try {
                this._ws.disconnectSignal(this._wsSignalId);
            } catch (e) {}
            this._wsSignalId = 0;
        }
        this._wsListeners.clear();
        this.onContentChanged = null;
    }

    _setCurrentWs(id) {
        this._currentWs = id;
        for (const cb of this._wsListeners) cb(id);
    }

    // Seed the active workspace from the Core, retrying with backoff while the Core
    // isn't reachable yet (bounded so a permanently-down Core doesn't retry forever).
    _seedCurrentWs(attempt) {
        this._core.GetSnapshotRemote((res, err) => {
            if (this._disposed) return; // the bar died while the call was in flight
            if (err) {
                if (attempt < 20) {
                    this._seedRetry = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 500, () => {
                        this._seedRetry = 0;
                        this._seedCurrentWs(attempt + 1);
                        return GLib.SOURCE_REMOVE;
                    });
                } else {
                    logError(err, '[bar/host] GetSnapshot failed after retries');
                }
                return;
            }
            const [snap] = res;
            const active = snap['active_workspace'];
            if (active !== undefined) this._setCurrentWs(active.deepUnpack());
        });
    }

    // --- discovery -----------------------------------------------------------------

    async _discoverRoot(root) {
        // An extra root is judged again every time it is discovered, not only
        // at startup: the one that was absent then and has arrived now must be
        // held to the same rule, on the path it resolves to now.
        if (EXTRA_ROOTS.includes(root)) {
            try {
                // Already resolved at startup; a root that has since become an
                // alias, or grown a loose ancestor, fails here.
                if (trustedRoot(root) !== root) throw new Error('the root is no longer the directory it resolved to at startup');
            } catch (e) {
                log(`[bar/host] not loading from extension root ${root}: ${e.message}`);
                return;
            }
        }
        for (const subdir of extensionDirsIn(root)) {
            try {
                await this._loadExtension(subdir);
            } catch (e) {
                logError(e, `[bar/host] failed to load ${subdir}`);
            }
        }
    }

    // --- manifest + trust gate (run BEFORE importing any code) ----------------------

    _readManifest(dir) {
        const path = GLib.build_filenamev([dir, 'metadata.json']);
        const [ok, bytes] = GLib.file_get_contents(path);
        if (!ok) throw new Error(`cannot read ${path}`);
        const m = JSON.parse(new TextDecoder().decode(bytes));
        if (typeof m.uuid !== 'string' || !m.uuid) throw new Error('manifest: uuid missing');
        if (typeof m.name !== 'string' || !m.name) throw new Error('manifest: name missing');
        if (!POSITIONS.includes(m.position))
            throw new Error(`manifest: position must be start|center|end (got ${m.position})`);
        if (m['api-version'] !== BAR_API_VERSION)
            throw new Error(
                `manifest: needs bar API v${m['api-version']}, this bar is v${BAR_API_VERSION}`
            );
        m.order = Number.isInteger(m.order) ? m.order : 0;
        // `"auto-mount": false` = the extension mounts only when explicitly placed in a
        // bar's items[] (never as an unlisted auto-mount, regardless of the bar's own
        // autoMount setting).
        m.autoMount = m['auto-mount'] !== false;
        return m;
    }

    // Refuse to import code that isn't plausibly trusted. The trust boundary is the
    // whole extension directory, not just extension.js: if the dir or metadata.json is
    // writable by others, an attacker could swap the manifest or add files. So check
    // ownership + non-group/other-writable on the DIR, the manifest, AND extension.js,
    // and require all to sit under a known root (no symlink/.. escape).
    _assertTrusted(dir, jsPath) {
        // The entry may be a symlink (a user dir that links a checkout). Then
        // the link, every link it leads through, and the directory it resolves
        // to are held to the root rule: owned by root or the user all the way
        // up, nothing writable by others.
        const entry = realPath(dir);
        if (!entry) throw new Error(`symlink loop under ${dir}`);
        for (const chain of entry.links) {
            const problem = chainProblem(chain);
            if (problem) throw new Error(`refusing ${dir}: ${problem}`);
        }
        // ...and the owning ROOT is re-judged on EVERY load, whichever path led
        // here (discovery, a live change, the fallback after a removal): a root
        // accepted while absent may have been created since by another account,
        // and only a check at import time sees that. An extra root
        // must still resolve to itself and pass the chain rule; the fixed roots
        // are root's (/usr) or the user's own (the shell tree, the user dir).
        const owningRoot = rootOf(entry.path) ?? rootOf(GLib.canonicalize_filename(dir, null));
        if (EXTRA_ROOTS.includes(owningRoot)) {
            let resolvedRoot;
            try {
                resolvedRoot = trustedRoot(owningRoot);
            } catch (e) {
                throw new Error(`refusing ${dir}: its root ${owningRoot} is no longer trusted: ${e.message}`);
            }
            if (resolvedRoot !== owningRoot) throw new Error(`refusing ${dir}: its root ${owningRoot} now resolves elsewhere`);
        }
        {
            const problem = chainProblem(entry.path, { strictLeaf: true });
            if (problem) throw new Error(`refusing ${dir}: ${problem}`);
        }
        const manifest = GLib.build_filenamev([dir, 'metadata.json']);
        for (const p of [dir, manifest, jsPath]) {
            const canon = GLib.canonicalize_filename(p, null);
            if (rootRank(canon) < 0) throw new Error(`refusing path outside trusted roots: ${canon}`);
            const info = Gio.File.new_for_path(p).query_info(
                'unix::mode,owner::user',
                Gio.FileQueryInfoFlags.NONE,
                null
            );
            // A SYSTEM root is the distribution's: its files are root's, like the
            // rest of /usr, and so is a packaged shell tree. A user-owned file THERE
            // would be the anomaly. Every other root is the user's own. (GJS has no GLib.get_user_id();
            // compare the owner USERNAME instead.)
            const owner = info.get_attribute_string('owner::user');
            const rootsOwn = isSystemDir(canon) || (BUILTIN_IS_ROOTS && canon.startsWith(`${BUILTIN_DIR}/`));
            const wanted = rootsOwn ? 'root' : GLib.get_user_name();
            if (owner !== wanted)
                throw new Error(`owned by ${owner}, expected ${wanted}: ${p}`);
            if (info.get_attribute_uint32('unix::mode') & 0o022)
                throw new Error(`group/other-writable, refusing: ${p}`);
        }
    }

    _cacheBust(jsPath) {
        const info = Gio.File.new_for_path(jsPath).query_info(
            'unix::inode,time::modified,time::modified-usec,standard::size',
            Gio.FileQueryInfoFlags.NONE,
            null
        );
        const ino = info.get_attribute_uint64('unix::inode');
        const sec = info.get_attribute_uint64('time::modified');
        const usec = info.get_attribute_uint32('time::modified-usec');
        const size = info.get_attribute_uint64('standard::size');
        const gen = _hotReloadGen.get(jsPath) ?? 0;
        return `${encodeURIComponent(this._hostKey)}-${ino}-${sec}-${usec}-${size}-${gen}`;
    }

    // --- load / reload (atomic staged: import + validate NEW before tearing down OLD)

    async _loadExtension(dir) {
        // One owner per folder. Every load passes here (discovery, a hot edit or
        // reconcile, the root settle, a restore, a re-enable), so this is where a
        // folder that now names another uuid stops belonging to the extension
        // mounted from it: an in-place uuid edit, or a parked folder that came back
        // with another extension. The uuid as written counts (manifestUuid), even
        // if the rest of the manifest fails validation and the load below throws.
        // While no uuid can be read, the mounted one stays: a broken edit.
        const onDisk = manifestUuid(dir);
        if (onDisk !== null) this._retireOtherOwner(dir, onDisk);
        // The uuid this load works on: _loadExtensionInner reads the same manifest
        // synchronously before its first await. Read again after a failure, the
        // folder could name another uuid by then and get blamed for this one.
        let loadUuid = null;
        try {
            loadUuid = this._readManifest(dir).uuid;
        } catch (e) { /* the inner load throws the same error */ }
        try {
            await this._loadExtensionInner(dir);
        } catch (e) {
            this._forgetRenamedKnown(dir);
            // A bar that is built after an update, for a new screen, reads the new
            // files too. A failure then says nothing about the extension. The
            // session starts the bar again, and that one has every module new.
            if (!BUILTIN_RELOADS && dir.startsWith(`${BUILTIN_DIR}/`) && ownFile() !== STARTED_FROM) {
                logError(e, `[bar/host] ${dir} comes from an update, starting the bar again`);
                crumbDrop();
                System.exit(1);
            }
            // A failed load of an extension WITH fault history restores its
            // quarantine: a sibling bar's late discovery failing after the user's
            // re-enable otherwise leaves the editor showing "recovered" with no
            // retry control anywhere (bot review). Fresh extensions (no history)
            // keep the plain throw/log path. So does a broken edit of a running
            // extension: the copy that works stays in the bar.
            if (loadUuid && !this._exts.has(loadUuid) && ledger().reason(loadUuid)) {
                ledger().requarantine(loadUuid, `${LOAD_FAILED}: ${e.message ?? e}`);
                notifyQuarantined(loadUuid);
            }
            throw e;
        }
        this._forgetRenamedKnown(dir);
    }

    /// After a load of `dir`, whatever it did (mounted, returned early: hidden,
    /// quarantined, outranked, stale; or threw): the load recorded `dir` in
    /// _knownDirs/_names for the uuid it read before its import, and the folder
    /// can name another uuid by now. A remembered folder that does not hold its
    /// uuid any more would have the palette offer an extension that is not
    /// there, and enabling it would load whatever the folder holds now. So for
    /// every uuid remembered at `dir` that is not mounted from it and that the
    /// folder no longer names (a readable, different uuid), drop the entry and
    /// remember its next trusted copy in another root instead, if there is one.
    /// When the folder's uuid cannot be read, the extension mounted from it is
    /// its last-good owner and counts as the uuid it holds: the owner keeps its
    /// entries, and other uuids remembered there are dropped the same way. With
    /// nothing mounted from it, the folder keeps its entries, like a broken edit.
    _forgetRenamedKnown(dir) {
        let now = manifestUuid(dir);
        if (now === null) {
            const owner = this._byDir.get(dir);
            if (owner === undefined || this._exts.get(owner)?.dir !== dir) return;
            now = owner;
        }
        for (const [u, d] of [...this._knownDirs]) {
            if (d !== dir || u === now || this._exts.get(u)?.dir === dir) continue;
            this._knownDirs.delete(u);
            this._names.delete(u);
            for (let i = ROOTS.length - 1; i >= 0; i--) {
                const cand = this._candidateDirFor(u, ROOTS[i]);
                if (!cand || cand === dir) continue;
                let m;
                try {
                    this._assertTrusted(cand, GLib.build_filenamev([cand, 'extension.js']));
                    m = this._readManifest(cand);
                } catch (e) {
                    continue; // untrusted or invalid: never remembered
                }
                this._knownDirs.set(u, cand);
                this._names.set(u, m.name);
                if (!m.autoMount) this._optIn.add(u);
                else this._optIn.delete(u);
                break;
            }
            // No copy left: the opt-in flag came from the manifest that moved on.
            if (!this._knownDirs.has(u)) this._optIn.delete(u);
            log(`[bar/host] ${dir} now holds ${now}: no longer offering it as ${u}${this._knownDirs.has(u) ? ` (now ${this._knownDirs.get(u)})` : ''}`);
        }
    }

    async _loadExtensionInner(dir) {
        if (this._disposed) return; // host torn down while this load was in flight
        const manifest = this._readManifest(dir); // throws on bad/incompatible manifest
        const uuid = manifest.uuid;

        // Root precedence (built-in < system < extra < user): if this uuid is
        // already live from a higher-precedence root, don't let the lower one
        // clobber it during discovery.
        const existing = this._exts.get(uuid);
        if (existing && existing.dir !== dir && rootRank(existing.dir) > rootRank(dir)) {
            return;
        }

        // Trust gate FIRST — so nothing untrusted is recorded in _knownDirs (which the editor
        // palette offers for re-enable), let alone imported. Cheap stat checks; runs even for a
        // hidden ext, so a group-writable/foreign dir is never remembered or shown.
        const jsPath = GLib.build_filenamev([dir, 'extension.js']);
        this._assertTrusted(dir, jsPath);

        // Remember the winning dir (highest root rank) for this uuid — even when
        // hidden/unloaded — so the editor palette can offer it and re-enable
        // resolves the right dir.
        // The opt-in flag follows the same copy. A lower-ranked load that started
        // while a higher one was still importing must not overwrite it: the higher
        // copy mounts, and _reconcilePlacement would read the lower manifest's flag.
        const prevKnown = this._knownDirs.get(uuid);
        if (!(prevKnown && prevKnown !== dir && rootRank(prevKnown) > rootRank(dir))) {
            this._knownDirs.set(uuid, dir);
            this._names.set(uuid, manifest.name); // survives teardown for the palette
            if (!manifest.autoMount) this._optIn.add(uuid);
            else this._optIn.delete(uuid); // a manifest flipped back to auto-mount unblocks on reload
        }

        // Hidden by an override (enabled:false) — or UNLISTED on an opt-in bar
        // (autoMount:false) or with an opt-in MANIFEST — → never import its code. If
        // it's currently loaded (a live hide), tear it down. knownDirs/names were
        // recorded above, so the editor palette still offers it for adding.
        const placement = this._placement.get(uuid);
        const unlistedBlocked = !placement && (!this._autoMount || !manifest.autoMount);
        if ((placement && placement.enabled === false) || unlistedBlocked) {
            if (this._exts.has(uuid)) this._teardown(uuid, /*keepMonitor=*/ false);
            return;
        }

        // QUARANTINE gate (Stage 1): an extension that has crashed or hung the bar
        // enough times is disabled until the user clears it — never imported, so it
        // can't take the process down again. It stays in _knownDirs/_names above, so
        // the editor palette still offers it (clearing the quarantine re-enables it).
        if (ledger().isQuarantined(uuid)) {
            if (this._exts.has(uuid)) this._teardown(uuid, /*keepMonitor=*/ false);
            log(`[bar/ext] skipping quarantined extension ${uuid}: ${ledger().reason(uuid)}`);
            announceQuarantine(uuid);
            return;
        }

        // STAGING: import the new module, then build the new instance, all BEFORE
        // retiring the old one. If the import throws (syntax error mid-edit) OR enable()
        // throws, we return having touched nothing — the last-good instance lives on.
        const loadGen = _loadGen.get(uuid) ?? 0;
        const importCrumb = crumbMark(uuid, 'import');
        let mod;
        try {
            mod = await import(`file://${jsPath}?v=${this._cacheBust(jsPath)}`);
            // An unchanged file has the same import URL, so this can be a module
            // whose enable() already ran and was never undone. The staged path
            // enables the new instance while the old one is still mounted, then
            // disables the old one; with one module that disable() tears down
            // what the new enable() set up (a settings reload, two overlapping
            // loads of one folder). An enable() that threw, or a load discarded
            // after it, leaves module state that a second enable() would double.
            // A new generation gives this load its own module. Bounded: each try
            // mints a URL no instance has enabled yet.
            for (let tries = 0; tries < 3 && _liveModules.has(mod); tries++) {
                bumpHotReloadGen(dir);
                mod = await import(`file://${jsPath}?v=${this._cacheBust(jsPath)}`);
            }
        } catch (e) {
            // SpiderMonkey caches rejected ESM evaluations per URL; bump the
            // generation so a subsequent retry re-evaluates the file cleanly.
            bumpHotReloadGen(dir);
            throw e;
        } finally {
            crumbClear(importCrumb);
        }
        if ((_loadGen.get(uuid) ?? 0) !== loadGen) {
            log(`[bar/ext] discarding stale in-flight load of ${uuid} (quarantine state changed)`);
            return;
        }
        if (typeof mod.enable !== 'function')
            throw new Error(`${uuid}: extension.js must export enable()`);

        const ctx = this._makeContext(uuid, dir);
        let widget;
        let contextMenu = null;
        // Breadcrumb across load()+enable() — the riskiest sync entry (a fresh or
        // just-edited extension). A hard crash here is attributed on the next start.
        const enableCrumb = crumbMark(uuid, 'enable');
        try {
            _liveModules.add(mod); // even if load() or enable() throws part way
            mod.load?.(ctx);
            const ret = mod.enable(ctx);
            widget = ret instanceof Gtk.Widget ? ret : ret?.widget;
            if (!(widget instanceof Gtk.Widget))
                throw new Error(`${uuid}: enable() must return a Gtk.Widget (or { widget })`);
            // Optional `{ widget, contextMenu }` shape: the extension contributes its
            // own entries to its item's right-click menu (e.g. a taskbar's "Pin app").
            // Bound to the return object, so a plain-method `contextMenu() { return
            // this.entries; }` sees ITS `this` — not the host's internal record.
            if (typeof ret?.contextMenu === 'function') contextMenu = ret.contextMenu.bind(ret);
        } catch (e) {
            ctx._dispose(); // reclaim anything a half-finished enable() acquired
            throw e; // old instance untouched → last-good stays mounted
        } finally {
            crumbClear(enableCrumb);
        }

        // A hide (enabled:false) may have landed WHILE we were importing/building (the pre-await
        // bail only saw the old map). Re-check now: if it's hidden, discard the fresh instance and
        // tear down any copy a racing hide left mounted — keeping the enabled gate symmetric with
        // the slot/order reads below (both honor the map as of resume time).
        if (this._disposed) {
            ctx._dispose(); // the bar is gone; free what the half-built instance took
            return;
        }
        const nowP = this._placement.get(uuid);
        if ((nowP && nowP.enabled === false) || (!nowP && (!this._autoMount || !manifest.autoMount))) {
            ctx._dispose();
            if (this._exts.has(uuid)) this._teardown(uuid, /*keepMonitor=*/ false);
            return;
        }
        // A QUARANTINE may equally have landed while we were importing (a soft
        // strike from another callback, or a concurrent load's attribution). The
        // pre-import gate only saw the ledger as of then — recheck before mounting,
        // or an in-flight reload would remount an extension the ledger just banned.
        if (ledger().isQuarantined(uuid)) {
            ctx._dispose();
            if (this._exts.has(uuid)) this._teardown(uuid, /*keepMonitor=*/ false);
            log(`[bar/ext] discarding in-flight load of quarantined ${uuid}`);
            return;
        }

        // Root precedence again, against what is mounted NOW. `existing` was read
        // before the import, and another load of this uuid can mount while the import
        // runs. Example: the settings installer parks the user copy as `.old-*`, the
        // unload restores the built-in, and the staged user copy lands under the real
        // name and mounts before the built-in's import resolves. Mounting here would
        // put the built-in over the newer user copy until a restart.
        const current = this._exts.get(uuid);
        if (current && current.dir !== dir && rootRank(current.dir) > rootRank(dir)) {
            ctx._dispose();
            log(`[bar/ext] discarding in-flight load of ${uuid} from ${dir}: ${current.dir} outranks it`);
            return;
        }

        // The folder as of now, not as of the manifest read before the import:
        // its metadata.json can name another uuid by now (an edit, a replace), and
        // another load can have mounted from it meanwhile. A folder that names
        // another uuid makes this load stale, whoever owns the folder or not:
        // drop the fresh instance and touch nothing (the load for that uuid, or
        // the next event, settles the folder). While the folder still names this
        // uuid, this uuid takes it and any other owner leaves first. While no uuid
        // can be read, another uuid that owns the folder is its last-good owner:
        // drop this load and keep that owner, its monitor and its remembered
        // entries; its folder monitor reloads whichever uuid the folder names once
        // metadata.json is readable again.
        const nowOnDisk = manifestUuid(dir);
        if (nowOnDisk !== null && nowOnDisk !== uuid) {
            ctx._dispose();
            log(`[bar/ext] discarding in-flight load of ${uuid} from ${dir}: the folder now names ${nowOnDisk}`);
            return;
        }
        const owner = this._byDir.get(dir);
        if (nowOnDisk === null && owner !== undefined && owner !== uuid) {
            ctx._dispose();
            log(`[bar/ext] discarding in-flight load of ${uuid} from ${dir}: its metadata.json has no uuid to read and ${owner} owns it`);
            return;
        }
        this._retireOtherOwner(dir, uuid);

        // New instance built clean — NOW retire the old + mount the new. Reuse the dir
        // monitor ONLY for a same-dir reload; an override from a different dir (USER
        // replacing BUILTIN) must cancel the old monitor and watch the new dir. Both
        // decisions use `current`: a stale `existing` could keep the other dir's
        // monitor running and hand this entry a monitor that was already cancelled.
        const sameDir = current?.dir === dir;
        if (current) this._teardown(uuid, /*keepMonitor=*/ sameDir);
        // Mount at the placement override (or the manifest default) — so a reload/hot-save always
        // re-applies the override with no separate re-apply step.
        const slot = this._desiredSlot(uuid, manifest);
        const order = this._desiredOrder(uuid, manifest);
        this._mountInSlot(slot, order, widget);
        // A parked folder's entry has no monitor any more (_parkLoaded): watch again.
        const monitor = sameDir && current.monitor ? current.monitor : this._watchExtensionDir(dir, uuid);
        this._exts.set(uuid, {
            dir,
            root: rootOf(dir) ?? BUILTIN_DIR,
            manifest,
            mod,
            ctx,
            widget,
            contextMenu, // optional right-click menu provider (see contextMenuFor)
            monitor,
            mountedSlot: slot, // the slot the widget is ACTUALLY in (may differ from manifest)
            debounce: 0,
            // The settings blob this instance was built with — reconcile reloads
            // only when the CONFIG's blob differs (stamped here, or the first
            // reconcile after load would see undefined and reload forever).
            _settingsKey: JSON.stringify(this._placement.get(uuid)?.settings ?? {}),
        });
        this._byDir.set(dir, uuid);
        log(`[bar/host] ${current ? 'reloaded' : 'loaded'} ${uuid}`);
        this._notifyContentChanged();
    }

    // --- extension placement (per-uuid additive overrides from items[]) --------------
    //
    // items[] can carry an extension override {type:'extension', uuid, slot?, order?, enabled}.
    // It's ADDITIVE: an extension with NO override auto-mounts at its manifest position/order (as
    // before), so an absent/partial/spacer-only items[] can never hide or move an unlisted
    // extension. An override moves an extension (slot/order) or hides it (enabled:false). Every
    // mount (discovery, hot-reload, re-enable) funnels through _desiredSlot/_desiredOrder, so an
    // override survives a reload with no separate re-apply.

    // Re-apply the full extension placement from items[]. Idempotent; safe before start() (empty
    // maps → no-op). Spacers are handled separately by setSpacers (bar.js calls both).
    applyPlacement(items, autoMount = true) {
        this._autoMount = autoMount !== false;
        const next = new Map();
        if (Array.isArray(items)) {
            for (const it of items) {
                if (!it || it.type === 'spacer') continue; // spacers owned by setSpacers
                if (typeof it.uuid !== 'string' || !it.uuid) continue;
                next.set(it.uuid, {
                    slot: it.slot ?? null,
                    order: Number.isInteger(it.order) ? it.order : null,
                    enabled: it.enabled !== false,
                    // Per-placement settings blob (ctx.settings). Kept on the
                    // placement so a config edit can hot-swap a widget's style.
                    settings:
                        typeof it.settings === 'object' && it.settings !== null ? it.settings : {},
                });
            }
        }
        const prev = this._placement;
        this._placement = next; // synchronous swap: in-flight discovery sees the new map
        // Reconcile the uuids that could have changed placement: currently loaded, plus any with an
        // old or new override. NOT every _knownDirs uuid — an unlisted, unloaded ext auto-mounts via
        // discovery on its own, and reconciling it here would re-attempt (and re-throw) a load that
        // hard-failed its trust check or enable(), on every unrelated items[] edit.
        const uuids = new Set([...this._exts.keys(), ...prev.keys(), ...next.keys()]);
        for (const uuid of uuids) this._reconcilePlacement(uuid);
    }

    // Bring one extension into line with its override: mount/move/hide/re-enable as needed.
    _reconcilePlacement(uuid) {
        const p = this._placement.get(uuid);
        // UNLISTED → per-bar autoMount, minus manifest opt-outs.
        const wantEnabled = p ? p.enabled : this._autoMount && !this._optIn.has(uuid);
        const loaded = this._exts.get(uuid);
        if (!wantEnabled) {
            if (loaded) this._teardown(uuid, /*keepMonitor=*/ false);
            return;
        }
        if (!loaded) {
            // Re-enable a hidden ext: load from its known dir, but coalesce so a burst of
            // applyPlacement calls (editor preview at motion rate) can't start N concurrent loads.
            const dir = this._knownDirs.get(uuid);
            if (dir && !this._loading.has(uuid)) {
                this._loading.add(uuid);
                this._loadExtension(dir)
                    .catch((e) => logError(e, `[bar/host] re-enable ${uuid} failed`))
                    .finally(() => this._loading.delete(uuid));
            }
            return;
        }
        // Settings changed under a live extension: ctx.settings is snapshotted at
        // enable(), so a differing blob needs a reload (same staged path as a
        // file edit — the old instance survives a failed rebuild).
        const wantSettings = JSON.stringify(p?.settings ?? {});
        if ((loaded._settingsKey ?? '{}') !== wantSettings) {
            loaded._settingsKey = wantSettings;
            const dir = this._knownDirs.get(uuid) ?? loaded.dir;
            if (dir && !this._loading.has(uuid)) {
                this._loading.add(uuid);
                this._loadExtension(dir)
                    .catch((e) => logError(e, `[bar/host] settings reload ${uuid} failed`))
                    .finally(() => this._loading.delete(uuid));
            }
            return;
        }
        this._placeWidget(uuid, loaded);
    }

    // Move an already-mounted extension widget to its desired slot/order. No-op when already there
    // (prevents a whole-bar flash). Removes from the ACTUAL parent (post-move), plain remove+mount.
    _placeWidget(uuid, e) {
        const slot = this._desiredSlot(uuid, e.manifest);
        const order = this._desiredOrder(uuid, e.manifest);
        if (e.mountedSlot === slot && (e.widget._barOrder ?? 0) === order) return;
        try {
            this._slots[e.mountedSlot ?? e.manifest.position].remove(e.widget);
        } catch (err) {
            // best-effort unmount from wherever it currently is
        }
        this._mountInSlot(slot, order, e.widget);
        e.mountedSlot = slot;
        this._notifyContentChanged(); // a move can empty/populate a slot (center-slot detach)
    }

    _desiredSlot(uuid, manifest) {
        const p = this._placement.get(uuid);
        return p && p.slot ? p.slot : manifest.position;
    }

    _desiredOrder(uuid, manifest) {
        const p = this._placement.get(uuid);
        return p && Number.isInteger(p.order) ? p.order : manifest.order;
    }

    // The editor palette: every extension the bar knows about (loaded, or known-on-disk but hidden/
    // still-discovering), with its effective placement + shown/hidden state. Reads host state only.
    listExtensions() {
        const uuids = new Set([...this._exts.keys(), ...this._knownDirs.keys(), ...this._placement.keys()]);
        const out = [];
        for (const uuid of uuids) {
            const e = this._exts.get(uuid);
            const p = this._placement.get(uuid);
            out.push({
                uuid,
                name: (e && e.manifest.name) || this._names.get(uuid) || uuid,
                mounted: this._exts.has(uuid),
                // An unlisted extension that doesn't auto-mount here (opt-in bar, or
                // opt-in manifest) reads as NOT on the bar, so the "+ Add extension"
                // palette offers it.
                enabled: p
                    ? p.enabled
                    : (this._autoMount && !this._optIn.has(uuid)) || this._exts.has(uuid),
                manifestSlot: e ? e.manifest.position : null,
                currentSlot: (e && e.mountedSlot) || (p && p.slot) || (e && e.manifest.position) || 'start',
                currentOrder: (e && (e.widget._barOrder ?? null)) ?? (p && p.order) ?? (e && e.manifest.order) ?? 0,
                // Stage 1: quarantined after repeated crashes/hangs — the palette can
                // show it as auto-disabled and offer "re-enable" (clearQuarantine).
                quarantined: ledger().isQuarantined(uuid),
                quarantineReason: ledger().isQuarantined(uuid) ? ledger().reason(uuid) : '',
            });
        }
        return out;
    }

    // The uuids this bar process has quarantined (crashed/hung too often).
    quarantinedUuids() {
        return ledger().quarantinedUuids();
    }

    // Read-only snapshot of extension state for Bar1.Inspect (no settings or raw exception strings).
    inspectState() {
        const l = _ledger;
        const extensions = this.listExtensions().map((item) => {
            const e = this._exts.get(item.uuid);
            const dir = e?.dir ?? this._knownDirs.get(item.uuid) ?? '';
            const st = l ? l.strikes(item.uuid) : { hard: 0, soft: 0, quarantined: false, reason: '' };
            return {
                uuid: item.uuid,
                name: item.name,
                slot: item.currentSlot,
                order: item.currentOrder,
                mounted: item.mounted,
                enabled: item.enabled,
                loading: this._loading.has(item.uuid),
                source: classifyExtensionSource(dir, {
                    builtinDir: BUILTIN_DIR,
                    systemDirs: SYSTEM_DIRS,
                    extraRoots: EXTRA_ROOTS,
                    userDir: USER_DIR,
                }),
                quarantined: st.quarantined,
                quarantineCode: st.quarantined ? classifyQuarantineCode(st.reason) : '',
                hardStrikes: st.hard,
                softStrikes: st.soft,
            };
        });
        return {
            autoMount: this._autoMount,
            spacers: this._spacers.length,
            extensions,
        };
    }

    // Clear a quarantine and try to load the extension again (user re-enable).
    // The ledger is process-wide, so the reload runs in EVERY live host — an
    // extension mounted on several bars must come back on all of them, not just
    // the bar whose editor the user clicked in (bot review). Returns a promise
    // that settles when every reload has finished, so the editor can refresh its
    // row only once the extension is actually back (bot review).
    clearQuarantine(uuid) {
        bumpLoadGen(uuid);
        ledger().clearQuarantine(uuid);
        fireQuarantineChanged(uuid);
        const loads = [];
        const bumped = new Set();
        for (const h of _hosts) {
            // A host with no known dir for this uuid hasn't REACHED it yet:
            // _knownDirs is recorded before the quarantine gate, so any host whose
            // discovery saw the extension (even while quarantined) has an entry.
            // The ledger is clear now, so a still-discovering host mounts it the
            // moment its in-flight discovery arrives — skipping here is correct,
            // not a silent miss (bot review).
            const dir = h._knownDirs.get(uuid);
            if (dir && !h._disposed) {
                if (!bumped.has(dir)) {
                    bumped.add(dir);
                    bumpHotReloadGen(dir);
                }
                loads.push(h._loadExtension(dir));
            }
        }
        // Resolve to a SUCCESS boolean, not a blanket allSettled: a reload that
        // rejects (bad manifest, failed trust check, enable() threw) must reach
        // the editor as failure so the Re-enable control comes back — swallowing
        // it displayed a broken extension as recovered (bot review). A host where
        // the extension is hidden/opted-out fulfills without mounting; that is
        // not a failure.
        return Promise.allSettled(loads).then((results) => {
            const failed = results.filter((r) => r.status === 'rejected');
            for (const f of failed) logError(f.reason, `[bar/ext] re-enable ${uuid} failed`);
            if (failed.length > 0) {
                // RESTORE the quarantine on failure: the ledger was cleared above,
                // so without this a rebuilt editor would read quarantined:false and
                // lose the Re-enable control for an extension that never came back
                // (bot review). Strikes stay reset — requarantine() only re-flags —
                // so the next Re-enable retries cleanly.
                ledger().requarantine(uuid, `re-enable failed: ${failed[0].reason?.message ?? 'reload error'}`);
                // And tear down the hosts where the reload SUCCEEDED: the ledger
                // says quarantined again, so a mounted instance lingering on some
                // bars would contradict it (and keep a half-recovered extension
                // half-running). Same idle-teardown path as a runtime quarantine.
                notifyQuarantined(uuid);
                return false;
            }
            return true;
        });
    }

    // Defer teardown until the extension's running callback returns, so its
    // resources stay valid while it unwinds. Use a higher priority than extension
    // timers. A timer whose callback outlasts its interval is always due and can
    // prevent an ordinary idle source from ever running.
    _onQuarantined(uuid) {
        if (this._disposed || !this._exts.has(uuid)) return;
        GLib.idle_add(GLib.PRIORITY_HIGH, () => {
            if (!this._disposed && this._exts.has(uuid) && ledger().isQuarantined(uuid)) {
                log(`[bar/ext] tearing down runtime-quarantined ${uuid}`);
                this._teardown(uuid, /*keepMonitor=*/ false);
            }
            return GLib.SOURCE_REMOVE;
        });
    }

    // --- in-bar editing support (inbar.js) --------------------------------------------

    // The slot's mounted content in VISUAL order, as config-item references: an extension
    // by uuid, a spacer by its index among items[]'s spacer-type entries (setSpacers mounts
    // spacers in items[] array order, so the nth mounted spacer IS the nth spacer item —
    // stable without ids). Foreign children (the in-bar editor's insertion markers) are
    // skipped: they're in neither map.
    slotSequence(slot) {
        const box = this._slots[slot];
        const out = [];
        if (!box) return out;
        const spacerIndex = new Map(this._spacers.map((s, i) => [s.widget, i]));
        const uuidOf = new Map([...this._exts].map(([uuid, e]) => [e.widget, uuid]));
        for (let c = box.get_first_child(); c; c = c.get_next_sibling()) {
            if (uuidOf.has(c)) out.push({ kind: 'extension', uuid: uuidOf.get(c) });
            else if (spacerIndex.has(c)) out.push({ kind: 'spacer', spacerIndex: spacerIndex.get(c) });
        }
        return out;
    }

    // The extension-contributed context-menu entries for `uuid`'s bar item, from the
    // `{ widget, contextMenu }` enable() shape: `[{ label, activate }]`, validated and
    // exception-contained — a broken provider yields [] instead of a broken menu.
    // `(x, y)` are the right-click coordinates in the EXTENSION WIDGET's space (or -1
    // when unknown), so a multi-item widget (a taskbar) can offer per-item entries.
    contextMenuFor(uuid, x = -1, y = -1) {
        const e = this._exts.get(uuid);
        if (!e || typeof e.contextMenu !== 'function') return [];
        try {
            const items = e.contextMenu(x, y) || [];
            // SNAPSHOT into plain objects: the caller re-reads .label outside this
            // guard, and a throwing getter there would break the whole menu — the
            // exact failure this containment promises to prevent. activate is BOUND
            // to its own entry, so a plain-method `activate() { this.thing() }` keeps
            // working after the snapshot strips it off its object.
            // Every field is read once and type-checked (menuentry.js), and
            // only the first MAX_ENTRIES entries and MAX_CHOICES choices are
            // looked at, whatever the extension returns.
            return snapshotEntries(items);
        } catch (err) {
            logError(err, `[bar/ext ${uuid}] contextMenu() threw`);
            return [];
        }
    }

    // The mounted widget for `uuid` (the in-bar chrome translates click coordinates
    // into its space for contextMenuFor), or null while unmounted.
    extensionWidget(uuid) {
        const e = this._exts.get(uuid);
        return e ? e.widget : null;
    }

    // Identify the mounted item a widget belongs to (any descendant — e.g. a label deep in
    // an extension's own tree). Walks up to the direct child of a slot box, then matches it
    // against the mounted extensions/spacers. Null for anything else (bar background, slot
    // padding, insertion markers, popover content).
    identify(w) {
        let c = w;
        let slot = null;
        while (c) {
            const p = c.get_parent();
            slot = p ? POSITIONS.find((k) => this._slots[k] === p) : null;
            if (slot) break;
            c = p;
        }
        if (!c || !slot) return null;
        for (const [uuid, e] of this._exts) {
            if (e.widget === c) return { kind: 'extension', uuid, slot };
        }
        const i = this._spacers.findIndex((s) => s.widget === c);
        if (i >= 0) return { kind: 'spacer', spacerIndex: i, slot };
        return null;
    }

    // --- spacers (config-only empty flex/space, interleaved with extensions) ---------
    //
    // A spacer is NOT an extension — it mounts no code, just an empty Gtk.Box that either
    // grows to eat slack (grow) or holds a fixed pixel size along the bar axis. Spacers are
    // layered on TOP of the auto-mounted extensions via setSpacers(), so extension mounting
    // (which ignores items[]) is untouched. `horizontal` = the bar runs left↔right.

    _makeSpacer(spec, horizontal) {
        const box = new Gtk.Box();
        box._isSpacer = true; // _mountInSlot sets _barOrder for every widget type
        if (spec.grow) {
            // Expand propagates slot-box → CenterBox, so a grow spacer springs its siblings apart
            // (and gives right/end alignment) with no flat-layout rewrite.
            if (horizontal) box.set_hexpand(true);
            else box.set_vexpand(true);
        } else if (horizontal) {
            box.set_size_request(spec.size, -1);
        } else {
            box.set_size_request(-1, spec.size);
        }
        return box;
    }

    // Re-apply the full spacer set: drop the previously-mounted spacers, then mount the desired
    // ones interleaved by order. Idempotent — safe to call on every reconcile / edge flip.
    setSpacers(items, horizontal) {
        for (const s of this._spacers) {
            try {
                this._slots[s.slot].remove(s.widget);
            } catch (e) {
                // slot may have changed shape; best-effort unmount
            }
        }
        this._spacers = [];
        if (Array.isArray(items)) {
            for (const it of items) {
                if (!it || it.type !== 'spacer') continue;
                const slot = this._slots[it.slot] ? it.slot : 'start';
                const w = this._makeSpacer(it, horizontal);
                this._mountInSlot(slot, it.order ?? 0, w);
                this._spacers.push({ widget: w, slot });
            }
        }
        this._notifyContentChanged(); // spacer add/remove can empty/populate a slot
    }

    // --- mounting (single item, no whole-bar rebuild) -------------------------------

    _mountInSlot(pos, order, w) {
        const box = this._slots[pos];
        w._barOrder = order;
        let after = null;
        for (let c = box.get_first_child(); c; c = c.get_next_sibling()) {
            if ((c._barOrder ?? 0) <= order) after = c;
            else break;
        }
        if (after) box.insert_child_after(w, after);
        else box.prepend(w);
    }

    // --- teardown -------------------------------------------------------------------

    _teardown(uuid, keepMonitor) {
        const e = this._exts.get(uuid);
        if (!e) return;
        try {
            e.mod.disable?.();
        } catch (err) {
            logError(err, `[bar/ext ${uuid}] disable() threw`);
        }
        _liveModules.delete(e.mod);
        try {
            // Remove from the slot the widget is ACTUALLY in (may have been moved off its manifest
            // position by a placement override), not the manifest default.
            this._slots[e.mountedSlot ?? e.manifest.position].remove(e.widget);
        } catch (err) {
            logError(err, `[bar/ext ${uuid}] unmount failed`);
        }
        try {
            e.mod.unload?.();
        } catch (err) {
            logError(err, `[bar/ext ${uuid}] unload() threw`);
        }
        e.ctx._dispose(); // frees EVERY tracked timer/handler/subscription
        // NOT run_dispose(): the slot.remove() above already dropped the last
        // container ref, so GJS finalizes the widget once the extension's own
        // closures release it. run_dispose() force-disposes the GObject under a
        // still-live wrapper, and an in-flight D-Bus/subprocess callback then
        // throws "already disposed" (the hazard wallpaper.js explicitly warns
        // about). Let normal GC handle it.
        if (e.debounce) GLib.source_remove(e.debounce);
        if (!keepMonitor && e.monitor) e.monitor.cancel();
        this._exts.delete(uuid);
        // Only our own mapping: another uuid that owns the folder now keeps its.
        if (this._byDir.get(e.dir) === uuid) this._byDir.delete(e.dir);
        this._notifyContentChanged();
    }

    // --- the context handed to each extension (fresh per (re)load) ------------------

    _makeContext(uuid, dir) {
        const timeouts = new Set();
        const handlers = []; // { obj, id }
        const subs = []; // { proxy, id }
        const wsCbs = [];
        const barCbs = []; // guarded callbacks added to this._barListeners
        const cleanups = []; // arbitrary teardown fns (LIFO)
        const getBarEdge = this._getBarEdge; // captured for the barEdge getter (a getter's `this` is the ctx)
        const getBarSize = this._getBarSize;
        const getBarMargin = this._getBarMargin;
        const getBarNamespace = this._getBarNamespace;

        const ctx = {
            uuid,
            // Per-extension state dir, CREATED on first access so a writer never hits
            // ENOENT (and the cost is only paid by extensions that actually use it).
            get dataDir() {
                const d = GLib.build_filenamev([
                    GLib.get_user_state_dir(),
                    'workspace',
                    'bar',
                    uuid,
                ]);
                try {
                    GLib.mkdir_with_parents(d, 0o755);
                } catch (e) {
                    logError(e, `[bar/ext ${uuid}] could not create dataDir`);
                }
                return d;
            },

            // Toolkit handles, so extension.js needs no gi:// imports of its own.
            Gtk,
            Gdk,
            GLib,
            Gio,
            GObject,

            // The bar's current edge ('top'|'bottom'|'left'|'right') — read live, so a widget
            // can open its popover AWAY from the edge (a bottom bar opens upward, etc.).
            get barEdge() {
                return getBarEdge();
            },

            // Core uses the layer namespace to pause previews on hidden bars.
            get barNamespace() {
                return getBarNamespace();
            },
            // The bar's configured thickness in px (0 = natural/unknown) — read live,
            // so a dock can scale its icon squares to nearly fill the bar.
            get barSize() {
                return getBarSize();
            },
            // The bar's distance to each screen edge in px: { top, right, bottom, left }.
            // 0 means that side touches. Read live, when a widget opens something
            // that has to match the bar's shape.
            get barMargin() {
                return getBarMargin();
            },

            // True when the bar runs along its whole edge, false when it is only as
            // long as its items. A bar that changes this is built anew.
            barFill: this._barFill,

            // Raw proxies — a documented escape hatch, NOT an enforcement boundary.
            core: this._core,
            workspaces: this._ws,

            // Per-placement settings blob from the bar config (items[].settings),
            // {} when unset — how one extension renders differently per bar
            // (e.g. the workspace switcher's "dots" vs "pager" style).
            settings: this._placement.get(uuid)?.settings || {},

            // Curated workspace-core helpers (no D-Bus boilerplate; errors logged, never thrown).
            currentWorkspace: () => this._currentWs,
            activateWorkspace: (id) =>
                this._ws.ActivateRemote(id, (_r, err) => {
                    if (err) logError(err, `[bar/ext ${uuid}] Activate failed`);
                }),
            setLayout: (mode, wsId = this._currentWs) =>
                this._ws.SetLayoutRemote(wsId, mode, (_r, err) => {
                    if (err) logError(err, `[bar/ext ${uuid}] SetLayout(${mode}) failed`);
                }),
            onActiveChanged: (cb) => {
                const g = guard(uuid, cb);
                this._wsListeners.add(g);
                wsCbs.push(g);
            },

            // TRACKED resource primitives — each auto-freed on disable/reload.
            // A one-shot callback (returns SOURCE_REMOVE, or is force-removed by guard()
            // on throw) prunes its own id from `timeouts` the instant it fires — GLib
            // recycles freed source ids, so a stale id left in the set would make
            // `_dispose` source_remove() a since-recycled id belonging to ANOTHER
            // extension's timer or a GTK frame source, silently cancelling it.
            timeoutAdd: (ms, cb) => {
                let id = 0;
                const g = guard(uuid, cb);
                id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, (...a) => {
                    const r = g(...a);
                    // GJS marshals the return to gboolean: any TRUTHY value keeps the
                    // source (SOURCE_CONTINUE===true, but also 1, "x", …), any FALSY
                    // value (false/undefined/0/null/NaN) removes it. Prune iff falsy,
                    // matching GLib exactly — else a since-freed id lingers and
                    // _dispose() source_remove()s a RECYCLED id (another extension's
                    // timer or a GTK frame source). The original `=== SOURCE_REMOVE`
                    // missed undefined returns; `!== SOURCE_CONTINUE` would wrongly
                    // prune a still-live source that returned a truthy non-true value.
                    if (!r) timeouts.delete(id);
                    return r;
                });
                timeouts.add(id);
                return id;
            },
            // Cancel a pending timeoutAdd/timeoutAddSeconds source early (a debounce
            // restarting). A plain GLib.source_remove leaves the id in `timeouts`,
            // and _dispose would later remove whatever source got that id next.
            // Ids this ctx did not hand out, or that already fired, are ignored.
            timeoutRemove: (id) => {
                if (id && timeouts.delete(id)) GLib.source_remove(id);
            },
            // Launching. Every app an extension starts goes through these, never
            // Gio.AppInfo.launch() / launch_default_for_uri(): the bar runs with
            // gtk4-layer-shell preloaded (fatal to GTK2/3 apps that inherit it), a
            // DBus-activated launch can land on the HOST display when nested, and
            // under a systemd session apps belong in app.slice so a compositor
            // restart cannot take them down. All three throw on failure.
            launchApp: (info, paths = []) => spawnOnCore(info, paths),
            // `opts.contentType` (a string) lets the caller skip a synchronous
            // file query; anything else is ignored.
            openUri: (uri, opts) => openUriOnCore(uri, {
                contentType: typeof opts?.contentType === 'string' ? opts.contentType : null,
            }),
            spawnDetached: (argv, label, extraEnv = []) => spawnArgvOnCore(argv, label, null, extraEnv),
            timeoutAddSeconds: (s, cb) => {
                let id = 0;
                const g = guard(uuid, cb);
                // Never below a second (a zero interval is a busy loop on this
                // process's main loop, for every extension at once) and never
                // above what the guint argument holds.
                const secs = Math.min(86_400, Math.max(1, Math.trunc(Number(s)) || 1));
                id = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, secs, (...a) => {
                    const r = g(...a);
                    if (!r) timeouts.delete(id); // prune iff falsy — see timeoutAdd
                    return r;
                });
                timeouts.add(id);
                return id;
            },
            connect: (obj, sig, cb) => {
                const id = obj.connect(sig, guard(uuid, cb));
                handlers.push({ obj, id });
                return id;
            },
            subscribeSignal: (proxy, name, cb) => {
                const id = proxy.connectSignal(name, guard(uuid, cb));
                subs.push({ proxy, id });
                return id;
            },
            onCleanup: (fn) => cleanups.push(fn),

            // Hear about bar geometry changes (edge flips, thickness edits), so
            // geometry-aware widgets (docks) can re-lay themselves out. cb receives
            // { edge, size }; auto-unsubscribed on teardown like every other ctx
            // registration.
            onBarChanged: (cb) => {
                const g = guard(uuid, cb);
                barCbs.push(g);
                this._barListeners.add(g);
            },

            // A dock calls this after it added or removed items. The bar then checks
            // that everything fits and lowers ctx.barSize if it does not.
            itemsChanged: () => this._onItemsChanged(),

            // Whether another extension is currently mounted on this bar — for soft
            // integrations (the taskbar hides "Pin <app>" when the pinned dock is off).
            extensionEnabled: (otherUuid) => this._exts.has(otherUuid),

            log: (...a) => log(`[bar/ext ${uuid}] ${a.join(' ')}`),
            logError: (e, m) => logError(e, `[bar/ext ${uuid}] ${m ?? ''}`),

            // Host-internal: free everything this ctx handed out. Tolerates partials.
            _dispose: () => {
                for (const id of timeouts) {
                    try {
                        GLib.source_remove(id);
                    } catch (e) {}
                }
                timeouts.clear();
                for (const { obj, id } of handlers) {
                    try {
                        obj.disconnect(id);
                    } catch (e) {}
                }
                handlers.length = 0;
                for (const { proxy, id } of subs) {
                    try {
                        proxy.disconnectSignal(id);
                    } catch (e) {}
                }
                subs.length = 0;
                for (const g of wsCbs) this._wsListeners.delete(g);
                wsCbs.length = 0;
                for (const g of barCbs) this._barListeners.delete(g);
                barCbs.length = 0;
                for (let i = cleanups.length - 1; i >= 0; i--) {
                    try {
                        cleanups[i]();
                    } catch (e) {
                        logError(e, `[bar/ext ${uuid}] onCleanup threw`);
                    }
                }
                cleanups.length = 0;
            },
        };
        return ctx;
    }

    // --- runtime hot-reload (FileMonitors + debounce + reconcile) -------------------

    _watchRoot(root) {
        if (!BUILTIN_RELOADS && root === BUILTIN_DIR) return;
        let monitor;
        try {
            monitor = Gio.File.new_for_path(root).monitor_directory(
                Gio.FileMonitorFlags.WATCH_MOVES,
                null
            );
        } catch (e) {
            return; // root may not exist; that's fine
        }
        monitor.connect('changed', (_m, file, other, event) => {
            const E = Gio.FileMonitorEvent;
            const dir = file.get_path();
            // With WATCH_MOVES a rename inside the root is ONE event: `file` is the
            // old name, `other` the new. The settings installer replaces an
            // extension in two renames: the live folder to `.old-*`, then its
            // `.staging-*` copy onto the extension's name.
            //
            // A loaded folder renamed to a dot name is parked, not gone: keep it
            // mounted and settle it in the same debounce as the add. If the name
            // is back by then, the load builds the new instance before it retires
            // the old one, so the item never disappears and no built-in flashes
            // in. Only if it is still gone does the debounce unload it.
            //
            // Any other rename is the old name leaving and the new name arriving.
            // _scheduleRootAdd skips dot names, so `.staging-*` and `.old-*` never
            // load live. That includes a lone `.old-*` copy that is mounted itself
            // (from startup or a restore): it cannot be parked, because the settle
            // never runs for a dot name, so its rename is a plain removal and the
            // restore picks what counts now.
            if (event === E.RENAMED) {
                const to = other && other.get_path();
                if (to && isInstallTemp(GLib.path_get_basename(to)) && this._byDir.has(dir)
                    && !isInstallTemp(GLib.path_get_basename(dir))) {
                    this._parkLoaded(dir);
                    this._scheduleRootAdd(dir);
                    return;
                }
                this._unloadByDir(dir);
                if (to) this._scheduleRootAdd(to);
                return;
            }
            if (event === E.CREATED || event === E.MOVED_IN) {
                // A whole extension dir appeared — debounce (its files may not be there yet).
                this._scheduleRootAdd(dir);
            } else if (event === E.DELETED || event === E.MOVED_OUT) {
                this._unloadByDir(dir);
                // Some backends report the watched directory's own removal here, with
                // `file` being the root. That is one event standing for every extension
                // under it.
                if (dir === root) this._unloadUnderRoot(root);
                // The ROOT itself can go (an installer replacing the payload
                // tree). Its monitor dies with it, so nothing would ever notice
                // the tree coming back — the bar just stayed empty, with the
                // power menu it was hosting (dogfooding report: "the top bar is
                // now empty so i don't know how to even log out"). Poll for the
                // root's return and re-discover.
                this._scheduleRootRecovery(root);
            }
        });
        this._rootMonitors.push(monitor);
        this._watchParent(root);
    }

    /// Watch `root`'s parent directory for the root itself leaving or arriving.
    /// Called for every root that exists (from `_watchRoot`) and for every
    /// configured root that does not exist yet.
    _watchParent(root) {
        // The root's own disappearance is watched from its PARENT.
        //
        // A directory monitor reports what happens to a directory's CHILDREN. Whether it
        // also reports the directory itself being deleted or moved away is up to the
        // backend, so relying on it is relying on a promise GIO does not make — and the
        // failure is the loud kind: the extension root is replaced during an install,
        // no event arrives, nothing rediscovers, and the bar hosting the power menu
        // stays empty ("the top bar is now empty so i don't know how to even log out").
        //
        // Watching the parent for the root's own basename answers that directly, and
        // catches the replacement arriving as well as the original leaving. The polling
        // recovery below stays: it is what covers a root that goes with a whole ancestor
        // tree, which no parent watch can see either.
        const parent = GLib.path_get_dirname(root);
        const base = GLib.path_get_basename(root);
        if (!parent || parent === root) return;
        // ONE monitor per parent, DISPATCHING per basename. `_watchRoot` runs again
        // every time a vanished root comes back, and unlike the root's own monitor
        // the parent's survives that — the parent never went anywhere; re-arming
        // would stack a second live monitor per recovery. And two roots can share a
        // parent (WORKSPACE_EXTENSION_ROOTS=/opt/a:/opt/b): the one monitor answers
        // for every root registered under it, or the second root's replacement
        // would go unseen entirely.
        this._parentWatch ??= new Map(); // parent -> Map(basename -> root)
        const entries = this._parentWatch.get(parent);
        if (entries) {
            entries.set(base, root);
            return;
        }
        let parentMonitor;
        try {
            parentMonitor = Gio.File.new_for_path(parent).monitor_directory(
                Gio.FileMonitorFlags.WATCH_MOVES,
                null
            );
        } catch (e) {
            return; // no parent to watch (or unreadable): the poll still covers us
        }
        const registered = new Map([[base, root]]);
        this._parentWatch.set(parent, registered);
        parentMonitor.connect('changed', (_m, file, other, event) => {
            const E = Gio.FileMonitorEvent;
            const rootOfFile = (f) => {
                const name = f && GLib.path_get_basename(f.get_path() || '');
                return (name && registered.get(name)) || null;
            };
            const gone = (hitRoot) => {
                // The whole tree went, so every extension in it went with it. No
                // per-directory event will arrive to say so.
                this._unloadUnderRoot(hitRoot);
                this._scheduleRootRecovery(hitRoot);
            };
            const back = (hitRoot) => {
                // The tree is back. Rediscover the ROOT — not _scheduleRootAdd,
                // which takes a single extension directory — and re-arm its
                // watcher, then stand the poll down.
                this._rediscoverRoot(hitRoot);
            };
            // With WATCH_MOVES a rename inside the parent arrives as ONE event:
            // `file` is the old name, `other` the new. `extensions` renamed away
            // is a root leaving; something renamed to `extensions` is a root
            // arriving; an installer swapping `extensions.new` into place is
            // both at once, for two registered names if both are roots.
            if (event === E.RENAMED) {
                const from = rootOfFile(file);
                const to = rootOfFile(other);
                if (from) gone(from);
                if (to) back(to);
                return;
            }
            const hitRoot = rootOfFile(file);
            if (!hitRoot) return;
            if (event === E.DELETED || event === E.MOVED_OUT) gone(hitRoot);
            else if (event === E.CREATED || event === E.MOVED_IN) back(hitRoot);
        });
        this._rootMonitors.push(parentMonitor);
    }

    /// Reload everything under `root` and watch it again. Used both when the poll
    /// below notices the tree is back and when the parent monitor sees it arrive.
    _rediscoverRoot(root) {
        if (this._disposed || !GLib.file_test(root, GLib.FileTest.IS_DIR)) return;
        const pending = this._rootRecovery?.get(root);
        if (pending) {
            // It came back on its own; the poll has nothing left to wait for.
            GLib.source_remove(pending);
            this._rootRecovery.delete(root);
        }
        log(`[bar/host] extension root came back: ${root}`);
        this._discoverRoot(root)
            .then(() => {
                if (!this._disposed) this._watchRoot(root);
            })
            .catch((e) => logError(e, '[bar/host] root recovery failed'));
    }

    /// Wait for a vanished extension root to reappear, then rediscover it and
    /// re-arm its watcher. Bounded: gives up after ~60s so a permanently removed
    /// root costs one minute of 2s polls, not a forever timer.
    _scheduleRootRecovery(root) {
        this._rootRecovery ??= new Map();
        if (this._rootRecovery.has(root)) return;
        if (GLib.file_test(root, GLib.FileTest.IS_DIR)) return; // still there
        let tries = 0;
        const id = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 2, () => {
            if (this._disposed) {
                this._rootRecovery.delete(root);
                return GLib.SOURCE_REMOVE;
            }
            tries += 1;
            if (GLib.file_test(root, GLib.FileTest.IS_DIR)) {
                this._rootRecovery.delete(root);
                this._rediscoverRoot(root);
                return GLib.SOURCE_REMOVE;
            }
            if (tries >= 30) {
                this._rootRecovery.delete(root);
                return GLib.SOURCE_REMOVE;
            }
            return GLib.SOURCE_CONTINUE;
        });
        this._rootRecovery.set(root, id);
    }

    _watchExtensionDir(dir, uuid) {
        if (!BUILTIN_RELOADS && dir.startsWith(`${BUILTIN_DIR}/`)) return null;
        let monitor;
        try {
            monitor = Gio.File.new_for_path(dir).monitor_directory(
                Gio.FileMonitorFlags.WATCH_MOVES,
                null
            );
        } catch (e) {
            return null;
        }
        monitor.connect('changed', (_m, file, other, event) => {
            const E = Gio.FileMonitorEvent;
            // Check BOTH the event file AND the rename destination: editors that save
            // atomically (e.g. gedit/GNOME apps write a temp then rename it OVER
            // extension.js) fire RENAMED with the TEMP as `file` and extension.js as
            // `other` — filtering on `file` alone missed the save entirely.
            const names = [file && file.get_basename(), other && other.get_basename()];
            if (!names.includes('extension.js') && !names.includes('metadata.json')) return;
            if (
                event === E.CHANGES_DONE_HINT ||
                event === E.CREATED ||
                event === E.RENAMED ||
                event === E.MOVED_IN ||
                event === E.DELETED
            ) {
                this._scheduleReconcile(uuid, dir);
            }
        });
        return monitor;
    }

    // Per-uuid debounce: editors emit several events per save; coalesce to one reconcile.
    _scheduleReconcile(uuid, dir) {
        const e = this._exts.get(uuid);
        if (e) {
            if (e.debounce) GLib.source_remove(e.debounce);
            e.debounce = GLib.timeout_add(GLib.PRIORITY_DEFAULT, DEBOUNCE_MS, () => {
                e.debounce = 0;
                this._reconcile(uuid, dir);
                return GLib.SOURCE_REMOVE;
            });
        } else {
            this._reconcile(uuid, dir);
        }
    }

    // A new dir appeared in a root: wait for its files to settle, then load it. Dedupe
    // per dir (a burst of CREATE events must not arm several loads of the same dir).
    // Dot names are skipped: the settings installer fills `.staging-*` and parks the
    // replaced copy as `.old-*`, and loading either ran code from a folder that was
    // about to move or be deleted.
    //
    // The same debounce settles a parked folder (see _watchRoot): when it fires and
    // nothing is at `dir` any more but an extension is still loaded from it, that
    // extension really left.
    _scheduleRootAdd(dir) {
        if (isInstallTemp(GLib.path_get_basename(dir))) return;
        const prev = this._pendingRootAdds.get(dir);
        if (prev) GLib.source_remove(prev);
        const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, DEBOUNCE_MS, () => {
            this._pendingRootAdds.delete(dir);
            const parked = this._byDir.get(dir);
            // Gone means no directory at the name: nothing there, a regular file, or
            // a symlink that does not lead to a directory. IS_DIR follows symlinks,
            // as discovery's enumeration does; the load below still runs the trust
            // gate on whatever the name resolves to.
            if (!GLib.file_test(dir, GLib.FileTest.IS_DIR)) {
                // Whether or not an instance is still mounted from it (a hide during
                // the debounce tears it down early), the folder is gone: drop what
                // names it, or the editor palette keeps offering a missing folder.
                this._unloadByDir(dir);
                return GLib.SOURCE_REMOVE;
            }
            const manifestPath = GLib.build_filenamev([dir, 'metadata.json']);
            if (!Gio.File.new_for_path(manifestPath).query_exists(null)) {
                // The folder is back without a manifest yet (a copy in progress, a
                // staging folder without one, a hand edit). Like a broken manifest
                // below: keep the last-good instance and watch the folder, so the
                // manifest's arrival reloads it. A new folder without one waits for
                // its own events.
                if (parked) {
                    log(`[bar/host] keeping ${parked} mounted: the folder that replaced it at ${dir} has no metadata.json yet`);
                    this._rewatchParked(dir);
                }
                return GLib.SOURCE_REMOVE;
            }
            // If the name now holds a different extension, _loadExtension retires
            // the parked one first (see there). A manifest without a uuid to read
            // (bad JSON, none given) is a broken edit: the last-good instance
            // stays mounted, the load rejects the copy, and _rewatchParked
            // watches the folder again, so fixing metadata.json reloads it like
            // any hot edit.
            if (parked && manifestUuid(dir) === null) {
                log(`[bar/host] keeping ${parked} mounted: the folder that replaced it at ${dir} has no uuid to read in metadata.json`);
            }
            bumpHotReloadGen(dir);
            this._loadExtension(dir)
                .catch((err) => logError(err, `[bar/host] failed to load new ${dir}`))
                .finally(() => this._rewatchParked(dir));
            return GLib.SOURCE_REMOVE;
        });
        this._pendingRootAdds.set(dir, id);
    }

    /// A loaded folder was renamed to a dot name. Its dir monitor followed the
    /// folder to the new name, and a pending reconcile would find no extension.js
    /// at the old path and unload it. Stop both; the root debounce settles it.
    _parkLoaded(dir) {
        const e = this._exts.get(this._byDir.get(dir));
        if (!e) return;
        if (e.debounce) {
            GLib.source_remove(e.debounce);
            e.debounce = 0;
        }
        if (e.monitor) {
            e.monitor.cancel();
            e.monitor = null;
        }
    }

    /// After a parked folder's settle: when the load kept the old instance (the
    /// new copy failed its trust check, its manifest or enable()), watch the folder
    /// at its name again so a fix there still hot-reloads.
    _rewatchParked(dir) {
        const uuid = this._byDir.get(dir);
        const e = uuid && this._exts.get(uuid);
        if (this._disposed || !e || e.monitor || !GLib.file_test(dir, GLib.FileTest.IS_DIR)) return;
        e.monitor = this._watchExtensionDir(dir, uuid);
    }

    // Decide add/reload/remove from "does the entry file exist NOW?" — robust to
    // whichever raw event fired.
    _reconcile(uuid, dir) {
        // An event from a folder this uuid is no longer mounted from (it moved to
        // another folder, or another uuid took this one): not ours to act on. The
        // folder's real owner has its own monitor.
        const mounted = this._exts.get(uuid);
        if (mounted && mounted.dir !== dir) return;
        const jsPath = GLib.build_filenamev([dir, 'extension.js']);
        if (!Gio.File.new_for_path(jsPath).query_exists(null)) {
            this._teardown(uuid, /*keepMonitor=*/ false);
            this._restoreBuiltin(uuid, dir);
            return;
        }
        bumpHotReloadGen(dir);
        this._loadExtension(dir).catch((err) =>
            logError(err, `[bar/ext ${uuid}] reload failed (keeping last-good)`)
        );
    }

    /// Unload every extension living under `root`.
    ///
    /// Losing the root is losing all of them, but only the CHILD monitor reports a
    /// child leaving — when the root itself goes, no per-directory event ever arrives.
    /// Without this they stayed mounted, with their `_knownDirs` entries intact, long
    /// after their files were gone: still drawn in the bar, still listed in the editor's
    /// palette, and behaving differently from an extension deleted on its own.
    _unloadUnderRoot(root) {
        const prefix = root.endsWith('/') ? root : `${root}/`;
        // Snapshot: _unloadByDir mutates the maps it would otherwise be iterating.
        const dirs = [...this._byDir.keys(), ...this._knownDirs.values()].filter(
            (d) => typeof d === 'string' && (d === root || d.startsWith(prefix))
        );
        for (const dir of new Set(dirs)) this._unloadByDir(dir);
    }

    /// `dir` now holds `keepUuid`. If another uuid is mounted from it, that one
    /// leaves like a removed folder: teardown (which cancels its folder monitor),
    /// its _knownDirs and _names entries for `dir`, and the restore of its next
    /// copy from another root. `keepUuid`'s own entries stay, so the load that
    /// follows keeps what it recorded. Returns whether an owner was retired.
    _retireOtherOwner(dir, keepUuid) {
        const owner = this._byDir.get(dir);
        if (owner === undefined || owner === keepUuid) return false;
        log(`[bar/host] ${dir} now holds ${keepUuid}, not ${owner}: unloading ${owner}`);
        if (this._exts.get(owner)?.dir === dir) this._teardown(owner, /*keepMonitor=*/ false);
        else this._byDir.delete(dir); // a mapping with no matching entry
        for (const [u, d] of this._knownDirs) {
            if (d === dir && u !== keepUuid) {
                this._knownDirs.delete(u);
                this._names.delete(u);
            }
        }
        this._restoreBuiltin(owner, dir).catch((e) => logError(e, `[bar/host] restore of ${owner} failed`));
        return true;
    }

    _unloadByDir(dir) {
        const uuid = this._byDir.get(dir);
        if (uuid) this._teardown(uuid, /*keepMonitor=*/ false);
        // Prune any known-dir entry pointing at the removed dir (covers a HIDDEN ext whose _byDir
        // was already cleared by teardown) so its palette entry doesn't ghost after a live delete.
        // BEFORE the fallback loads: _loadExtensionInner records the fallback's dir only when
        // _knownDirs does not still name the removed, higher-ranked one, and a fallback that
        // went unrecorded could not be re-enabled from the palette until rediscovery.
        for (const [u, d] of this._knownDirs) {
            if (d === dir) {
                this._knownDirs.delete(u);
                this._names.delete(u);
            }
        }
        if (uuid) this._restoreBuiltin(uuid, dir);
    }

    // When the WINNING copy of a uuid is removed live, fall back to the highest
    // remaining root that still ships it — whichever pair of roots the override
    // and the shadowed copy live in — so deleting an override never needs a
    // restart to get the shadowed copy back.
    async _restoreBuiltin(uuid, removedDir) {
        if (rootRank(removedDir) < 0 || this._exts.has(uuid)) return;
        if (uuid.includes('/') || uuid.includes('..')) return; // a uuid is a name, not a path
        for (let i = ROOTS.length - 1; i >= 0; i--) {
            const candidate = this._candidateDirFor(uuid, ROOTS[i]);
            if (!candidate || candidate === removedDir) continue;
            try {
                await this._loadExtension(candidate);
                return;
            } catch (err) {
                // This root's copy would not load (trust, manifest, syntax): the
                // NEXT root down may still ship a good one.
                logError(err, `[bar/host] restore of ${uuid} from ${candidate} failed; trying the next root`);
            }
        }
    }

    // The directory under `root` shipping `uuid`, if any: the conventional name
    // first (extension dirs are named by their uuid), then a manifest scan for
    // the exceptions. Only walked on a live removal — rare.
    _candidateDirFor(uuid, root) {
        // A candidate counts only when it stays under its root AND its manifest
        // really names this uuid — a directory's name is convention, not identity,
        // and restoring uuid A from a folder whose manifest says B would both load
        // the wrong thing and end the search early.
        const check = (dir) => {
            try {
                const canon = GLib.canonicalize_filename(dir, null);
                if (!(canon === root || canon.startsWith(root + '/'))) return null;
                return this._readManifest(canon).uuid === uuid ? canon : null;
            } catch (e) {
                return null;
            }
        };
        const direct = check(GLib.build_filenamev([root, uuid]));
        if (direct) return direct;
        // The same folders startup discovery would load, so a parked `.old-*` copy
        // counts here only when it is the only copy of its uuid in this root.
        try {
            for (const d of extensionDirsIn(root)) {
                const hit = check(d);
                if (hit) return hit;
            }
        } catch (e) { /* unreadable root */ }
        return null;
    }
}
