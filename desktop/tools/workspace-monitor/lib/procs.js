// workspace-monitor/lib/procs — which processes ARE the shell, what language they
// are, and what they cost. Pure /proc reading, no GTK: tests/procs.test.js drives
// the parsing with captured fixtures.
//
// A shell process is one whose command line runs out of the install payload
// (`…/lib/workspace/<component>/…`) or one of the known native helpers. Language
// follows from that: `workspace-core` and `workspace-resolver` are Rust binaries, everything
// launched through `gjs -m` is JavaScript, xwayland-satellite/Xwayland are the X11
// bridge. btop shows a wall of `gjs` — the whole point here is the component name.

import GLib from 'gi://GLib';

/** Linux USER_HZ. /proc/<pid>/stat times are in these ticks; the kernel has reported
 *  100 on every architecture for two decades and it is part of the /proc ABI. */
export const CLK_TCK = 100;

/** Interpreters whose first non-flag argument is the thing actually being run. */
const INTERPRETERS = new Set(['sh', 'bash', 'dash', 'zsh', 'fish', 'python3', 'python', 'node']);

const NATIVE = new Map([
    ['workspace-core', { name: 'workspace-core', kind: 'rust', role: 'compositor' }],
    ['workspace-resolver', { name: 'workspace-resolver', kind: 'rust', role: 'DNS forwarder' }],
    ['xwayland-satellite', { name: 'xwayland-satellite', kind: 'x11', role: 'X11 bridge' }],
    ['Xwayland', { name: 'Xwayland', kind: 'x11', role: 'X server' }],
]);

/**
 * Classify a process from its argv and comm. Returns null when it is not part of
 * the shell.
 * @param {string[]} argv  command line, NUL-split
 * @param {string} comm    /proc/<pid>/comm (15 chars max, kernel-truncated)
 * @returns {{name: string, kind: 'rust'|'js'|'x11', role: string}|null}
 */
export function classify(argv, comm, ctx = {}) {
    const exe = argv[0] ?? '';
    const base = exe.split('/').pop() ?? '';
    let native = NATIVE.get(base) ?? null;
    // comm is truncated to 15 bytes: 'xwayland-satell' — match by prefix.
    if (!native) for (const [key, info] of NATIVE) if (comm.length >= 12 && key.startsWith(comm)) native = info;
    if (native) {
        // The X11 bridge only when it is OURS: a nested Workspace shares /proc with
        // the host desktop's Xwayland. The satellite runs under our unit
        // (or as the Core's child in a dev supervisor); Xwayland is the satellite's
        // child.
        if (native.kind === 'x11') {
            const parent = ctx.parentComm ?? '';
            const unit = ctx.unit ?? '';
            const ours = native.name === 'Xwayland'
                ? parent.startsWith('xwayland-satell')
                : unit === 'workspace-xwayland.service' || parent === 'workspace-core';
            if (!ours) return null;
        }
        return native;
    }
    // gjs -m /…/lib/workspace/<component>/<script>.js [args]
    if (base === 'gjs' || base.startsWith('gjs-')) {
        const script = argv.find((a) => a.endsWith('.js')) ?? '';
        const m = script.match(/\/lib\/workspace\/([^/]+)\/[^/]+\.js$/)
            ?? script.match(/\/desktop\/(workspace-[^/]+)\/[^/]+\.js$/); // a dev checkout
        if (m) {
            // Started ahead of a likely open (the grid's --prewarm, workspace-shot's --start-hidden).
            const hidden = argv.includes('--start-hidden') || argv.includes('--prewarm');
            return { name: m[1], kind: 'js', role: hidden ? 'pre-warmed' : 'component' };
        }
        return null;
    }
    // Anything else run from the payload (a tool, a helper script). Only what was
    // LAUNCHED counts — the executable, or the script an interpreter was handed —
    // never an arbitrary argument: an editor opened on a payload file, or a build
    // script that mentions one, is not the shell.
    const launched = INTERPRETERS.has(base) ? (argv.slice(1).find((a) => !a.startsWith('-')) ?? '') : exe;
    // Anchored: an absolute path, not inline code (`python3 -c '…/lib/workspace/…'`)
    // whose first non-flag argument merely quotes the directory.
    const m = launched.match(/^\/[^\s"']*\/lib\/workspace\/([^/]+)/);
    if (m) return { name: m[1], kind: 'other', role: 'helper' };
    return null;
}

/**
 * Parse /proc/<pid>/stat. The comm field may contain spaces and parentheses, so the
 * line is split at the LAST ')' — everything after it is the fixed field list.
 * @returns {{state: string, ppid: number, utime: number, stime: number, threads: number, starttime: number}|null}
 */
export function parseStat(text) {
    const close = text.lastIndexOf(')');
    if (close < 0) return null;
    const rest = text.slice(close + 1).trim().split(/\s+/);
    // rest[0] = state (field 3), [1] = ppid (4), [11] = utime (14), [12] = stime (15),
    // [17] = num_threads (20), [19] = starttime (22).
    if (rest.length < 20) return null;
    return {
        state: rest[0],
        ppid: Number(rest[1]),
        utime: Number(rest[11]),
        stime: Number(rest[12]),
        threads: Number(rest[17]),
        starttime: Number(rest[19]),
    };
}

/** VmRSS in kB from /proc/<pid>/status text, or 0. */
export function parseRssKb(statusText) {
    const m = statusText.match(/^VmRSS:\s+(\d+)\s+kB/m);
    return m ? Number(m[1]) : 0;
}

/** Pss in kB from /proc/<pid>/smaps_rollup text, or null when unavailable. */
export function parsePssKb(rollupText) {
    const m = rollupText.match(/^Pss:\s+(\d+)\s+kB/m);
    return m ? Number(m[1]) : null;
}

/** The systemd unit a cgroup line places the process in, e.g. `workspace-bar.service`. */
export function parseUnit(cgroupText) {
    const line = cgroupText.split('\n').find((l) => l.startsWith('0::')) ?? '';
    const last = line.split('/').pop() ?? '';
    return last || '?';
}

function readText(path) {
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        return ok ? new TextDecoder().decode(bytes) : null;
    } catch (e) {
        return null; // the process went away between listing and reading
    }
}

/** Enumerate shell processes right now: [{pid, ...classify, comm, argv}]. */
export function scanShellProcesses() {
    const out = [];
    let dir;
    try {
        dir = GLib.Dir.open('/proc', 0);
    } catch (e) {
        return out;
    }
    let name;
    while ((name = dir.read_name()) !== null) {
        if (!/^\d+$/.test(name)) continue;
        const pid = Number(name);
        const raw = readText(`/proc/${pid}/cmdline`);
        if (!raw) continue; // kernel thread or gone
        const argv = raw.split('\0').filter((a, i, arr) => !(i === arr.length - 1 && a === ''));
        const comm = (readText(`/proc/${pid}/comm`) ?? '').trim();
        // Cheap pre-filter: only candidates read stat/cgroup for the session check.
        const base = (argv[0] ?? '').split('/').pop() ?? '';
        const candidate = argv.some((a) => a.includes('/lib/workspace/') || a.includes('/desktop/'))
            || NATIVE.has(base) || [...NATIVE.keys()].some((k) => comm.length >= 12 && k.startsWith(comm));
        if (!candidate) continue;
        const statText = readText(`/proc/${pid}/stat`);
        const stat = statText ? parseStat(statText) : null;
        const parentComm = stat ? (readText(`/proc/${stat.ppid}/comm`) ?? '').trim() : '';
        const unit = parseUnit(readText(`/proc/${pid}/cgroup`) ?? '');
        const info = classify(argv, comm, { parentComm, unit });
        if (!info) continue;
        out.push({ pid, comm, argv, unit, ...info });
    }
    dir.close();
    return out;
}

/**
 * Whether the executable on disk has been replaced since the process started —
 * the installed shell was updated and this process still runs the old copy
 * (the kernel appends " (deleted)" to the exe link). For gjs the interpreter is
 * not what changes; the script is — compare its mtime with the process start.
 */
export function binaryStale(pid, argv, bootSecs) {
    try {
        const link = GLib.file_read_link(`/proc/${pid}/exe`);
        if (link.endsWith(' (deleted)')) return true;
    } catch (e) { /* no permission or gone */ }
    const script = argv.find((a) => a.endsWith('.js'));
    if (script && bootSecs !== null) {
        try {
            const st = readText(`/proc/${pid}/stat`);
            const parsed = st ? parseStat(st) : null;
            const f = imports.gi.Gio.File.new_for_path(script);
            const mtime = f.query_info('time::modified', 0, null).get_modification_date_time()?.to_unix() ?? 0;
            if (parsed && mtime > 0) {
                const started = bootSecs + parsed.starttime / CLK_TCK;
                return mtime > started;
            }
        } catch (e) { /* fall through */ }
    }
    return false;
}

/** Seconds since the epoch at boot (from /proc/stat `btime`), or null. */
export function bootTimeSecs() {
    const t = readText('/proc/stat') ?? '';
    const m = t.match(/^btime\s+(\d+)/m);
    return m ? Number(m[1]) : null;
}

/**
 * CPU percent of ONE core between two samples. 0 on the first sample, when no
 * time has passed, or when the tick count went backwards (a recycled pid, a
 * /proc race) — never NaN or negative.
 */
export function cpuPercent(prev, ticks, now) {
    if (!prev || !(now > prev.at)) return 0;
    const pct = ((ticks - prev.ticks) / CLK_TCK) / (now - prev.at) * 100;
    return pct < 0 ? 0 : pct;
}

/** Same pid, same process? A recycled pid shows a different starttime. */
export function sameProcess(prev, stat) {
    return !!prev && prev.starttime === stat.starttime;
}

/**
 * Sampler: call `tick()` once per interval. Keeps per-pid CPU deltas and bounded
 * history for the charts. CPU is percent of ONE core (top's convention).
 */
export class Sampler {
    constructor({ history = 120 } = {}) {
        this.history = history;
        this.prev = new Map(); // pid -> {ticks, at}
        this.series = new Map(); // pid -> {cpu: number[], rss: number[]}
        this.lastPss = new Map(); // pid -> kB (smaps_rollup is read every other tick)
        this.lastStale = new Map(); // pid -> bool (the exe link is checked every fifth tick)
        this.bootSecs = bootTimeSecs();
        this.tickCount = 0;
    }

    /** @returns {{procs: object[], totals: object}} the latest sample */
    tick() {
        this.tickCount += 1;
        const now = GLib.get_monotonic_time() / 1e6;
        const procs = [];
        const seen = new Set();
        for (const p of scanShellProcesses()) {
            const statText = readText(`/proc/${p.pid}/stat`);
            const stat = statText ? parseStat(statText) : null;
            if (!stat) continue;
            const ticks = stat.utime + stat.stime;
            let prev = this.prev.get(p.pid);
            // A recycled pid is a new process: no delta against the old occupant, no
            // inherited series, PSS or stale badge.
            if (prev && !sameProcess(prev, stat)) { this.forget(p.pid); prev = undefined; }
            const cpu = cpuPercent(prev, ticks, now);
            this.prev.set(p.pid, { ticks, at: now, starttime: stat.starttime });
            const rssKb = parseRssKb(readText(`/proc/${p.pid}/status`) ?? '');
            // PSS is the honest number for gjs processes sharing GTK; smaps_rollup
            // costs a few ms per process, so read it every other tick.
            let pssKb = this.lastPss.get(p.pid) ?? null;
            if (this.tickCount % 2 === 0 || pssKb === null) {
                pssKb = parsePssKb(readText(`/proc/${p.pid}/smaps_rollup`) ?? '');
                this.lastPss.set(p.pid, pssKb);
            }
            const unit = p.unit;
            const stale = this.tickCount % 5 === 1 ? binaryStale(p.pid, p.argv, this.bootSecs) : (this.lastStale.get(p.pid) ?? false);
            this.lastStale.set(p.pid, stale);
            let s = this.series.get(p.pid);
            if (!s) {
                s = { cpu: [], rss: [] };
                this.series.set(p.pid, s);
            }
            s.cpu.push(cpu);
            s.rss.push(rssKb);
            if (s.cpu.length > this.history) { s.cpu.shift(); s.rss.shift(); }
            seen.add(p.pid);
            procs.push({ ...p, cpu, rssKb, pssKb, threads: stat.threads, state: stat.state, unit, stale, uptimeSecs: this.uptimeOf(stat) });
        }
        for (const pid of [...this.prev.keys()]) if (!seen.has(pid)) this.forget(pid);
        const totals = { rust: { cpu: 0, rssKb: 0, n: 0 }, js: { cpu: 0, rssKb: 0, n: 0 }, x11: { cpu: 0, rssKb: 0, n: 0 }, other: { cpu: 0, rssKb: 0, n: 0 } };
        for (const p of procs) {
            const t = totals[p.kind] ?? totals.other;
            t.cpu += p.cpu; t.rssKb += p.rssKb; t.n += 1;
        }
        procs.sort((a, b) => b.cpu - a.cpu || a.name.localeCompare(b.name));
        return { procs, totals };
    }

    /** Drop everything remembered about a pid — it exited, or the number was recycled.
     *  Every per-pid map, so a crash-looping unit cannot grow them for the whole uptime. */
    forget(pid) {
        this.prev.delete(pid);
        this.series.delete(pid);
        this.lastPss.delete(pid);
        this.lastStale.delete(pid);
    }

    uptimeOf(stat) {
        if (this.bootSecs === null) return null;
        const started = this.bootSecs + stat.starttime / CLK_TCK;
        return Math.max(0, GLib.get_real_time() / 1e6 - started);
    }

    seriesFor(pid) {
        return this.series.get(pid) ?? { cpu: [], rss: [] };
    }
}

export function fmtMb(kb) {
    if (kb >= 1024 * 1024) return `${(kb / 1024 / 1024).toFixed(2)} GB`;
    return `${(kb / 1024).toFixed(1)} MB`;
}

export function fmtUptime(secs) {
    if (secs === null || secs === undefined) return '';
    const s = Math.floor(secs);
    if (s < 60) return `${s}s`;
    if (s < 3600) return `${Math.floor(s / 60)}m ${s % 60}s`;
    const h = Math.floor(s / 3600);
    return `${h}h ${Math.floor((s % 3600) / 60)}m`;
}
