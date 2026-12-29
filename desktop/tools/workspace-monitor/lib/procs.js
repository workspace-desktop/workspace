// workspace-monitor/lib/procs: discover shell processes, classify them by
// component and language, and compute CPU and memory (Private, Shared, PSS, RSS).
// Pure /proc reading with no GTK dependency so tests/procs.test.js can run headlessly.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

/** This program. It is a tool, not part of the desktop, so totals leave it out. */
export const MONITOR_NAME = 'workspace-monitor';

/** Linux USER_HZ for /proc/<pid>/stat tick counts. */
export const CLK_TCK = 100;

/** Smaller amounts would show as "0.0 MB", so labels leave them out. */
export const MIN_SHOWN_KB = 102.4;

/** Interpreters whose first non-flag argument is the launched script. */
const INTERPRETERS = new Set(['sh', 'bash', 'dash', 'zsh', 'fish', 'python3', 'python', 'node']);

const NATIVE = new Map([
    ['workspace-core', { name: 'workspace-core', kind: 'rust', role: 'compositor' }],
    ['workspace-resolver', { name: 'workspace-resolver', kind: 'rust', role: 'DNS forwarder' }],
    ['workspace-scratch', { name: 'workspace-scratch', kind: 'rust', role: 'scratch cleaner' }],
    ['workspace-xsettings', { name: 'workspace-xsettings', kind: 'rust', role: 'XSettings' }],
    ['workspace-lock', { name: 'workspace-lock', kind: 'rust', role: 'lock screen' }],
    ['workspace-voice', { name: 'workspace-voice', kind: 'rust', role: 'voice' }],
    ['workspace-storage', { name: 'workspace-storage', kind: 'rust', role: 'storage' }],
    ['workspace-usage', { name: 'workspace-usage', kind: 'rust', role: 'usage' }],
    ['workspace-agent', { name: 'workspace-agent', kind: 'rust', role: 'agent bridge' }],
    ['xwayland-satellite', { name: 'xwayland-satellite', kind: 'x11', role: 'X11 bridge' }],
    ['Xwayland', { name: 'Xwayland', kind: 'x11', role: 'X server' }],
]);

/**
 * First arguments that make the Core's program something other than the compositor
 * (workspace-core main.rs). It starts itself as /proc/self/exe or /proc/<pid>/exe,
 * so neither the path nor comm names it. null: belongs to an AI workspace or a
 * Magic Cursor request, not to the desktop.
 */
const CORE_HELPERS = new Map([
    ['--workspace-icon-decode', { name: 'icon helper', kind: 'rust', role: 'decodes one icon', helper: true }],
    ['--workspace-run-file', { name: 'file starter', kind: 'rust', role: 'starts one file', helper: true }],
    ['--agent-worker', null],
    ['--magic-request', null],
]);

/** The native program a comm names. comm is cut to 15 bytes, for example 'xwayland-satell'. */
const nativeByComm = (comm) => {
    if (comm.length < 12) return null;
    for (const [key, info] of NATIVE) if (key.startsWith(comm)) return info;
    return null;
};

const coreHelperFlag = (argv) => {
    const flag = argv[1]?.split('=')[0];
    return CORE_HELPERS.has(flag) ? flag : null;
};

// Expected CPU profile per component so an unexpectedly hot process (such as a
// runaway extension inside workspace-bar) stands out immediately.
const EXPECTED_BY_NAME = new Map([
    ['workspace-core', { level: 'medium', warnCpu: 60 }],
    ['workspace-bar', { level: 'low', warnCpu: 15 }],
    ['workspace-notifications', { level: 'low', warnCpu: 15 }],
    ['workspace-portal', { level: 'low', warnCpu: 15 }],
    ['workspace-widgets', { level: 'low', warnCpu: 15 }],
    ['workspace-xsettings', { level: 'low', warnCpu: 15 }],
    ['workspace-resolver', { level: 'low', warnCpu: 15 }],
    ['workspace-lock', { level: 'low', warnCpu: 15 }],
    ['workspace-prompt', { level: 'low', warnCpu: 15 }],
    ['workspace-placeholder', { level: 'low', warnCpu: 15 }],
    ['workspace-agent', { level: 'low', warnCpu: 15 }],
    ['xwayland-satellite', { level: 'low', warnCpu: 15 }],
    ['workspace-wallpaper', { level: 'medium', warnCpu: 35 }],
    ['workspace-settings', { level: 'medium', warnCpu: 40 }],
    ['workspace-launcher', { level: 'medium', warnCpu: 40 }],
    ['workspace-search', { level: 'medium', warnCpu: 40 }],
    ['workspace-grid', { level: 'medium', warnCpu: 40 }],
    ['workspace-monitor', { level: 'low', warnCpu: 20 }],
    ['workspace-intro', { level: 'medium', warnCpu: 50 }],
    ['workspace-setup', { level: 'medium', warnCpu: 40 }],
    ['workspace-tour', { level: 'medium', warnCpu: 40 }],
    ['workspace-assistant', { level: 'medium', warnCpu: 40 }],
    ['workspace-chatgpt', { level: 'medium', warnCpu: 40 }],
    ['Xwayland', { level: 'medium', warnCpu: 50 }],
    ['workspace-shot', { level: 'burst', warnCpu: 120 }],
    ['workspace-scratch', { level: 'burst', warnCpu: 120 }],
    ['workspace-storage', { level: 'burst', warnCpu: 120 }],
    ['workspace-voice', { level: 'burst', warnCpu: 120 }],
    ['workspace-usage', { level: 'burst', warnCpu: 120 }],
    ['icon helper', { level: 'burst', warnCpu: 120 }],
    ['file starter', { level: 'burst', warnCpu: 120 }],
]);

/**
 * Expected CPU profile for a shell component: `{ level: 'low'|'medium'|'burst', warnCpu }`.
 * Launch argv (such as `--prewarm`) does not change when a hidden process opens,
 * so the threshold follows the component itself rather than its launch flag.
 */
export function expectedUsage(name) {
    return EXPECTED_BY_NAME.get(name) ?? { level: 'low', warnCpu: 25 };
}

const isAgentWorkerArgv = (args) => Array.isArray(args)
    && args.some((a) => a === '--agent-worker' || a.startsWith('--agent-worker='));

const isAgentProxyArgv = (args) => Array.isArray(args) && args.some((a) =>
    a === '--agent-web' || a.startsWith('--agent-web=')
    || a === '--agent-app' || a.startsWith('--agent-app='));

// Agent workspace X11 bridges bind displays :40..:103 (agent/x11.rs NUMBERS = 40..104);
// the desktop session bridge always uses :12 under workspace-xwayland.service.
const isAgentX11DisplayArgv = (args) => Array.isArray(args) && args.some((a) => {
    const m = /^:(\d+)$/.exec(a);
    if (!m) return false;
    const n = Number(m[1]);
    return n >= 40 && n <= 103;
});

const AGENT_SLICE_RE = /^workspaceagent[0-9a-f]{32}\.slice$/;

/** Whether a /proc/<pid>/cgroup text places the process inside an agent workspace slice. */
export function isAgentCgroup(cgroupText) {
    if (typeof cgroupText !== 'string' || !cgroupText) return false;
    for (const line of cgroupText.split('\n')) {
        if (!line.startsWith('0::')) continue;
        const segments = line.slice(3).trim().split('/');
        if (segments.some((seg) => AGENT_SLICE_RE.test(seg))) return true;
    }
    return false;
}

/**
 * Classify a process from its argv and comm. Returns null when it is not part of
 * the shell.
 * @param {string[]} argv  command line, NUL-split
 * @param {string} comm    /proc/<pid>/comm (15 chars max, kernel-truncated), or ''
 *                         when the command line already says which program it is
 * @returns {{name: string, kind: 'rust'|'js'|'x11'|'other', role: string, helper?: boolean}|null}
 */
export function classify(argv, comm, ctx = {}) {
    // Anything running inside a Workspace agent slice (including --agent-web
    // proxies and shell components opened on a hidden agent screen) is excluded
    // from desktop shell accounting.
    if (ctx.inAgentSlice || isAgentCgroup(ctx.cgroup)) return null;

    const exe = argv[0] ?? '';
    const base = exe.split('/').pop() ?? '';
    const native = NATIVE.get(base) ?? nativeByComm(comm);
    if (base === 'exe' || native?.name === 'workspace-core') {
        const flag = coreHelperFlag(argv);
        if (flag) return CORE_HELPERS.get(flag);
        // A child of the compositor with the compositor's own command line has only
        // just forked and is about to become another program.
        if (ctx.parentComm === 'workspace-core') return null;
    }
    if (native) {
        if (native.name === 'workspace-agent' && isAgentProxyArgv(argv)) {
            return null;
        }
        // Count the X11 bridge only when it belongs to workspace-xwayland.service
        // (desktop display :12). Agent bridges are spawned directly by workspace-core
        // in workspace-compositor.service on displays :40..:103 and are excluded.
        if (native.kind === 'x11') {
            const parent = ctx.parentComm ?? '';
            const unit = ctx.unit ?? '';
            if (native.name === 'Xwayland') {
                if (!parent.startsWith('xwayland-satell')) return null;
                if (isAgentX11DisplayArgv(argv) || isAgentX11DisplayArgv(ctx.parentArgv)) return null;
                if (isAgentWorkerArgv(ctx.grandparentArgv)) return null;
                if (ctx.parentUnit !== undefined || ctx.unit !== undefined || ctx.grandparentComm !== undefined) {
                    const desktopUnit = ctx.parentUnit === 'workspace-xwayland.service'
                        || unit === 'workspace-xwayland.service';
                    if (!desktopUnit) return null;
                }
            } else {
                if (isAgentX11DisplayArgv(argv)) return null;
                if (isAgentWorkerArgv(ctx.parentArgv)) return null;
                if (unit !== 'workspace-xwayland.service') return null;
            }
        }
        return native;
    }
    // gjs -m /.../lib/workspace/<component>/<script>.js [args]
    if (base === 'gjs' || base.startsWith('gjs-')) {
        const script = argv.find((a) => a.endsWith('.js')) ?? '';
        const m = script.match(/\/lib\/workspace\/(?:tools\/)?([^/]+)\/[^/]+\.js$/)
            ?? script.match(/\/desktop\/(?:tools\/)?(workspace-[^/]+)\/[^/]+\.js$/);
        if (m) {
            const hidden = argv.includes('--start-hidden') || argv.includes('--prewarm');
            const role = m[1] === MONITOR_NAME ? 'monitor' : (hidden ? 'pre-warmed' : 'component');
            return { name: m[1], kind: 'js', role };
        }
        return null;
    }
    // Any other executable or script launched from the installed payload.
    const launched = INTERPRETERS.has(base) ? (argv.slice(1).find((a) => !a.startsWith('-')) ?? '') : exe;
    const m = launched.match(/^\/[^\s"']*\/lib\/workspace\/([^/]+)/);
    if (m) return { name: m[1], kind: 'other', role: 'helper' };
    return null;
}

/**
 * Parse /proc/<pid>/stat. Splits at the last ')' because comm may contain spaces
 * and parentheses.
 * @returns {{state: string, ppid: number, utime: number, stime: number, threads: number, starttime: number}|null}
 */
export function parseStat(text) {
    const close = text.lastIndexOf(')');
    if (close < 0) return null;
    const rest = text.slice(close + 1).trim().split(/\s+/);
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

/** VmRSS in kB from /proc/<pid>/status text, or null when absent or unreadable. */
export function parseRssKbOrNull(statusText) {
    if (typeof statusText !== 'string' || !statusText) return null;
    const m = statusText.match(/^VmRSS:\s+(\d+)\s+kB/m);
    return m ? Number(m[1]) : null;
}

/** VmRSS in kB from /proc/<pid>/status text, or 0. */
export function parseRssKb(statusText) {
    return parseRssKbOrNull(statusText) ?? 0;
}

/**
 * Parse /proc/<pid>/smaps_rollup into Private (USS), Shared slice, PSS, and RSS
 * in kB. Returns null when Pss is unavailable.
 */
export function parseSmapsRollup(rollupText) {
    if (!rollupText) return null;
    const readField = (name) => {
        const m = rollupText.match(new RegExp(`^${name}:\\s+(\\d+)\\s+kB`, 'm'));
        return m ? Number(m[1]) : null;
    };
    const pssKb = readField('Pss');
    if (pssKb === null) return null;
    const rssKb = readField('Rss') ?? pssKb;
    const privClean = readField('Private_Clean') ?? 0;
    const privDirty = readField('Private_Dirty') ?? 0;
    const sharedClean = readField('Shared_Clean') ?? 0;
    const sharedDirty = readField('Shared_Dirty') ?? 0;
    // Clamp privateKb to pssKb so rounding jitter never breaks Private + Shared = PSS.
    const privateKb = Math.min(pssKb, privClean + privDirty);
    const sharedSliceKb = Math.max(0, pssKb - privateKb);
    return {
        rssKb,
        pssKb,
        privateKb,
        sharedSliceKb,
        sharedMappedKb: sharedClean + sharedDirty,
        pssAnonKb: readField('Pss_Anon') ?? 0,
        pssFileKb: readField('Pss_File') ?? 0,
        pssShmemKb: readField('Pss_Shmem') ?? 0,
        swapPssKb: readField('SwapPss') ?? 0,
    };
}

/** Pss in kB from /proc/<pid>/smaps_rollup text, or null when unavailable. */
export function parsePssKb(rollupText) {
    return parseSmapsRollup(rollupText)?.pssKb ?? null;
}

/**
 * Graphics memory held by one open GPU file, from /proc/<pid>/fdinfo/<fd> text.
 * `sharedKb` is the part another program can also use, such as window contents.
 * Returns null for any other file, or a driver that does not report it.
 * @returns {{client: string, totalKb: number, sharedKb: number}|null}
 */
export function parseGraphicsFdinfo(text) {
    if (!text || !text.includes('drm-client-id:')) return null;
    const client = `${text.match(/^drm-pdev:\s*(\S+)/m)?.[1] ?? ''} ${text.match(/^drm-client-id:\s*(\d+)/m)?.[1]}`;
    const sum = (key) => {
        let kb = null;
        for (const m of text.matchAll(new RegExp(`^drm-${key}-(?:vram|local)\\d*:\\s*(\\d+) ?(KiB|MiB)?`, 'gm'))) {
            kb = (kb ?? 0) + Number(m[1]) * (m[2] === 'MiB' ? 1024 : (m[2] === 'KiB' ? 1 : 1 / 1024));
        }
        return kb;
    };
    const totalKb = sum('total') ?? sum('memory');
    return totalKb === null ? null : { client, totalKb, sharedKb: sum('shared') ?? 0 };
}

/**
 * Reads one process's graphics memory. The compositor has some 250 open files and
 * only a few belong to the GPU, so `read()` keeps to those and goes through the
 * whole list only every twelfth time, or when one of them is gone.
 */
export class GraphicsMemory {
    constructor(root = '/proc') {
        this.root = root;
        this.pid = 0;
        this.fds = [];
        this.reads = 0;
    }

    /** @returns {{totalKb: number, sharedKb: number}|null} */
    read(pid) {
        const all = pid !== this.pid || this.reads % 12 === 0;
        this.pid = pid;
        this.reads += 1;
        if (all) this.fds = this._list();
        let found = this._sum();
        if (!found && !all) {
            this.fds = this._list();
            found = this._sum();
        }
        return found;
    }

    _list() {
        const fds = [];
        try {
            const dir = GLib.Dir.open(`${this.root}/${this.pid}/fdinfo`, 0);
            for (let fd = dir.read_name(); fd !== null; fd = dir.read_name()) fds.push(fd);
            dir.close();
        } catch (e) { /* gone, or another user's */ }
        return fds;
    }

    _sum() {
        // Several files can be one client, and each reports that client's whole memory.
        const clients = new Map();
        const gpu = [];
        for (const fd of this.fds) {
            const info = parseGraphicsFdinfo(readText(`${this.root}/${this.pid}/fdinfo/${fd}`));
            if (!info || clients.has(info.client)) continue;
            clients.set(info.client, info);
            gpu.push(fd);
        }
        this.fds = gpu;
        if (!gpu.length) return null;
        const values = [...clients.values()];
        return {
            totalKb: values.reduce((s, c) => s + c.totalKb, 0),
            sharedKb: values.reduce((s, c) => s + c.sharedKb, 0),
        };
    }
}

/** The compositor of this session among the sampled processes, or null. */
export function findCompositor(procs) {
    const cores = procs.filter((p) => p.name === 'workspace-core');
    return cores.find((p) => p.unit === 'workspace-compositor.service') ?? cores[0] ?? null;
}

/** The systemd unit a cgroup line places the process in, e.g. `workspace-bar.service`. */
export function parseUnit(cgroupText) {
    const line = cgroupText.split('\n').find((l) => l.startsWith('0::')) ?? '';
    const last = line.split('/').pop() ?? '';
    return last || '?';
}

const utf8 = new TextDecoder();

function readText(path) {
    try {
        const [ok, bytes] = GLib.file_get_contents(path);
        return ok ? utf8.decode(bytes) : null;
    } catch (e) {
        return null;
    }
}

const splitArgv = (raw) => (raw.endsWith('\0') ? raw.slice(0, -1) : raw).split('\0');

function readArgv(root, pid) {
    const raw = Number.isInteger(pid) && pid > 0 ? readText(`${root}/${pid}/cmdline`) : null;
    return raw ? splitArgv(raw) : [];
}

/**
 * Enumerate shell processes right now: [{pid, ...classify, argv, unit, stat}].
 *
 * This looks at every process of the computer once a second, so it reads one file
 * for most of them. A command line that starts with a path names the program. comm
 * is only for the others, which may have given themselves another title.
 */
export function scanShellProcesses(root = '/proc') {
    const out = [];
    let dir;
    try {
        dir = GLib.Dir.open(root, 0);
    } catch (e) {
        return out;
    }
    try {
        let name;
        while ((name = dir.read_name()) !== null) {
            if (!/^\d+$/.test(name)) continue;
            const pid = Number(name);
            const raw = readText(`${root}/${pid}/cmdline`);
            if (!raw) continue;
            const argv = splitArgv(raw);
            const base = argv[0].split('/').pop();
            let comm = '';
            if (!raw.includes('/lib/workspace/') && !raw.includes('/desktop/') && !NATIVE.has(base)
                && !(base === 'exe' && coreHelperFlag(argv))) {
                if (raw.startsWith('/')) continue;
                comm = (readText(`${root}/${pid}/comm`) ?? '').trim();
                if (!nativeByComm(comm)) continue;
            }
            const statText = readText(`${root}/${pid}/stat`);
            const stat = statText ? parseStat(statText) : null;
            if (!stat) continue;
            const parentComm = (readText(`${root}/${stat.ppid}/comm`) ?? '').trim();
            const cgroupText = readText(`${root}/${pid}/cgroup`) ?? '';
            const unit = parseUnit(cgroupText);
            const ctx = { parentComm, unit, cgroup: cgroupText };
            const isX11Candidate = base === 'xwayland-satellite' || base === 'Xwayland'
                || comm.startsWith('xwayland-satell') || comm === 'Xwayland';
            if (isX11Candidate) {
                ctx.parentArgv = readArgv(root, stat.ppid);
                if (base === 'Xwayland' || comm === 'Xwayland') {
                    const parentStatText = readText(`${root}/${stat.ppid}/stat`);
                    const parentStat = parentStatText ? parseStat(parentStatText) : null;
                    ctx.parentUnit = parseUnit(readText(`${root}/${stat.ppid}/cgroup`) ?? '');
                    if (parentStat && parentStat.ppid > 0) {
                        ctx.grandparentComm = (readText(`${root}/${parentStat.ppid}/comm`) ?? '').trim();
                        ctx.grandparentArgv = readArgv(root, parentStat.ppid);
                    } else {
                        ctx.grandparentComm = '';
                        ctx.grandparentArgv = [];
                    }
                }
            }
            const info = classify(argv, comm, ctx);
            if (!info) continue;
            out.push({ pid, argv, unit, stat, ...info });
        }
    } finally {
        dir.close();
    }
    return out;
}

/**
 * Whether the executable or script on disk changed since the process started.
 */
export function binaryStale(pid, argv, bootSecs, parsedStat = null) {
    try {
        const link = GLib.file_read_link(`/proc/${pid}/exe`);
        if (link.endsWith(' (deleted)')) return true;
    } catch (e) { /* no permission or gone */ }
    const script = argv.find((a) => a.endsWith('.js'));
    if (script && bootSecs !== null) {
        try {
            const parsed = parsedStat ?? (() => {
                const st = readText(`/proc/${pid}/stat`);
                return st ? parseStat(st) : null;
            })();
            const f = Gio.File.new_for_path(script);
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

/** Kernel monotonic uptime in seconds from /proc/uptime text, or null. */
export function parseKernelUptimeSecs(uptimeText) {
    if (typeof uptimeText !== 'string' || !uptimeText) return null;
    const first = uptimeText.trim().split(/\s+/)[0];
    const n = Number(first);
    return Number.isFinite(n) && n >= 0 ? n : null;
}

/**
 * Estimate initial CPU usage for a short-lived process first observed during
 * active sampling (after tick 1). Returns:
 * - `peakCpu`: lifetime burst rate over `max(0.1, ageSecs)` for peak and exit attribution.
 * - `intervalCpu`: share of one core over `max(sampleIntervalSecs, ageSecs)` for shell totals.
 * - `measured`: false when no valid interval exists so exits never fabricate `peak 0% CPU`.
 */
export function initialCpuSample(ticks, starttime, kernelUptimeSecs, sampleIntervalSecs) {
    if (kernelUptimeSecs === null || !Number.isFinite(starttime) || !Number.isFinite(ticks) || ticks < 0) {
        return { intervalCpu: 0, peakCpu: 0, measured: false };
    }
    const ageSecs = kernelUptimeSecs - starttime / CLK_TCK;
    const interval = Number.isFinite(sampleIntervalSecs) && sampleIntervalSecs > 0 ? sampleIntervalSecs : 1;
    const maxBornAge = Math.max(interval, 1) * 2;
    // Allow tiny jiffy-rounding jitter (-0.05s) on freshly spawned processes.
    if (!Number.isFinite(ageSecs) || ageSecs < -0.05 || ageSecs > maxBornAge) {
        return { intervalCpu: 0, peakCpu: 0, measured: false };
    }
    if (ticks === 0) return { intervalCpu: 0, peakCpu: 0, measured: true };
    const lifetimeSecs = Math.max(0.1, ageSecs);
    const aggSecs = Math.max(interval, lifetimeSecs);
    const cpuSecs = ticks / CLK_TCK;
    return {
        intervalCpu: (cpuSecs / aggSecs) * 100,
        peakCpu: (cpuSecs / lifetimeSecs) * 100,
        measured: true,
    };
}

/** Format one recent-exit summary without fabricating a 0% peak or mixing RSS into PSS. */
export function formatRecentExit(entry) {
    const cpuPart = entry.peakCpu !== null && entry.peakCpu !== undefined
        ? `peak ${entry.peakCpu.toFixed(0)}% CPU`
        : 'CPU n/a';
    let memPart = 'mem n/a';
    if (entry.peakPssKb !== null && entry.peakPssKb !== undefined) {
        memPart = `${fmtMb(entry.peakPssKb)} PSS`;
    } else if (entry.peakRssKb !== null && entry.peakRssKb !== undefined) {
        memPart = `${fmtMb(entry.peakRssKb)} RSS`;
    }
    return `${entry.name} (${cpuPart}, ${memPart}, ${entry.ageSecs}s ago)`;
}

/**
 * CPU percent of ONE core between two samples. Returns 0 on the first sample,
 * when no time passed, or when ticks moved backward.
 */
export function cpuPercent(prev, ticks, now) {
    if (!prev || !(now > prev.at)) return 0;
    const pct = ((ticks - prev.ticks) / CLK_TCK) / (now - prev.at) * 100;
    return pct < 0 ? 0 : pct;
}

/** Same pid, same process? A recycled pid has a different starttime. */
export function sameProcess(prev, stat) {
    return !!prev && prev.starttime === stat.starttime;
}

/**
 * Aggregate memory totals across shell processes so Private rows plus Shared
 * add up cleanly to total PSS. Processes whose smaps_rollup cannot be read
 * (for example a different UID) are tracked separately in `unreadableCount` and
 * `unreadableRssKb` instead of mixing RSS into PSS or Private totals.
 *
 * PSS counts the pages in RAM only. `totalSwapKb` is the same processes' share of
 * the pages in swap (SwapPss). What the shell needs is the two together.
 *
 * The monitor's own process is left out: watching must not change the figures.
 */
export function summarizeMemory(procs) {
    const kinds = ['rust', 'js', 'x11', 'other'];
    const totals = Object.fromEntries(
        kinds.map((k) => [k, { cpu: 0, rssKb: 0, pssKb: 0, privateKb: 0, sharedKb: 0, swapKb: 0, n: 0, unreadableCount: 0 }])
    );
    let totalCpu = 0;
    let totalRssKb = 0;
    let totalPssKb = 0;
    let totalPrivateKb = 0;
    let totalSharedKb = 0;
    let totalSwapKb = 0;
    let readableCount = 0;
    let unreadableCount = 0;
    let unreadableRssKb = 0;

    for (const p of procs) {
        if (p.name === MONITOR_NAME) continue;
        const t = totals[p.kind] ?? totals.other;
        const hasPss = p.pssKb !== null && p.pssKb !== undefined;

        t.cpu += p.cpu;
        t.rssKb += p.rssKb;
        t.n += 1;
        totalCpu += p.cpu;
        totalRssKb += p.rssKb;

        if (hasPss) {
            const pss = p.pssKb;
            const priv = p.privateKb !== null && p.privateKb !== undefined ? p.privateKb : pss;
            const sh = p.sharedSliceKb !== null && p.sharedSliceKb !== undefined
                ? p.sharedSliceKb
                : Math.max(0, pss - priv);
            t.pssKb += pss;
            t.privateKb += priv;
            t.sharedKb += sh;
            t.swapKb += p.swapPssKb ?? 0;
            totalPssKb += pss;
            totalPrivateKb += priv;
            totalSharedKb += sh;
            totalSwapKb += p.swapPssKb ?? 0;
            readableCount += 1;
        } else {
            t.unreadableCount += 1;
            unreadableCount += 1;
            unreadableRssKb += p.rssKb;
        }
    }

    return {
        totals,
        totalCpu,
        totalRssKb,
        totalPssKb,
        totalPrivateKb,
        totalSharedKb,
        totalSwapKb,
        readableCount,
        unreadableCount,
        unreadableRssKb,
    };
}

/**
 * Build the synthetic "Shared runtimes and libraries" table row from a memory
 * summary. Placing Private in each readable process row and totalSharedKb here
 * makes the RAM column sum to totalPssKb without double-counting.
 */
export function buildSharedRow(procs, summary) {
    const parts = [];
    for (const [k, label] of [['js', 'JS'], ['rust', 'Rust'], ['x11', 'X11'], ['other', 'Helper']]) {
        const kb = summary.totals[k]?.sharedKb ?? 0;
        if (kb >= MIN_SHOWN_KB) parts.push(`${label} ${fmtMb(kb)}`);
    }
    const n = summary.readableCount ?? procs.length;
    return {
        pid: -1,
        isShared: true,
        name: 'Shared runtimes & libraries',
        kind: 'shared',
        cpu: 0,
        privateKb: summary.totalSharedKb,
        pssKb: null,
        rssKb: null,
        swapPssKb: null,
        sharedSliceKb: summary.totalSharedKb,
        threads: 0,
        uptimeSecs: null,
        role: parts.length ? parts.join(', ') : 'shared memory',
        unit: `split across ${n} process${n === 1 ? '' : 'es'}`,
        expected: 'shared',
        aboveExpected: false,
        warnCpu: Infinity,
        stale: false,
    };
}

/** Stable process identity key so recycled PIDs never alias exited processes. */
export function processKey(pid, starttime) {
    return `${pid}:${starttime}`;
}

/**
 * Pick the highest CPU event in the window and compute peak age separately
 * from exit age, verifying liveness by both PID and starttime.
 */
export function summarizeRecentPeak(cpuEvents, seenStarttimes, exitTimes, now) {
    let recentPeak = null;
    for (const ev of cpuEvents) {
        if (!recentPeak || ev.cpu > recentPeak.cpu) recentPeak = ev;
    }
    if (!recentPeak) return null;
    const alive = seenStarttimes.get(recentPeak.pid) === recentPeak.starttime;
    const exitedAt = alive ? null : (exitTimes.get(processKey(recentPeak.pid, recentPeak.starttime)) ?? null);
    return {
        ...recentPeak,
        ageSecs: Math.max(0, Math.round(now - recentPeak.at)),
        alive,
        exitedAt,
        exitAgeSecs: exitedAt !== null ? Math.max(0, Math.round(now - exitedAt)) : null,
    };
}

/**
 * Sampler: call `tick()` once per interval. Keeps per-pid CPU deltas, bounded
 * per-pid history, and recent CPU spikes (including short-lived exited processes).
 */
export class Sampler {
    constructor({
        history = 120,
        scan = null,
        readStatus = null,
        readRollup = null,
        readUptime = null,
        readGraphics = null,
        nowFn = null,
    } = {}) {
        this.history = history;
        this._scan = scan ?? scanShellProcesses;
        this._readStatus = readStatus ?? ((pid) => readText(`/proc/${pid}/status`) ?? '');
        this._readRollup = readRollup ?? ((pid) => readText(`/proc/${pid}/smaps_rollup`) ?? '');
        this._readUptime = readUptime ?? (() => readText('/proc/uptime') ?? '');
        const graphics = new GraphicsMemory();
        this._readGraphics = readGraphics ?? ((pid) => graphics.read(pid));
        this.lastGraphics = null; // {totalKb, sharedKb} of the compositor
        this._nowFn = nowFn ?? (() => GLib.get_monotonic_time() / 1e6);
        this.prev = new Map(); // pid -> {ticks, at, starttime, name, kind, peakCpu, peakPssKb, peakRssKb}
        this.series = new Map(); // pid -> {cpu: number[], pss: number[], priv: number[], rss: number[]}
        this.lastRollup = new Map(); // pid -> {rollup, rssKb, tick}
        this.lastStale = new Map(); // pid -> bool
        this.sharedSeries = []; // totalSharedKb history aligned with tickCount
        this.recentExits = []; // [{pid, starttime, name, kind, peakCpu, peakPssKb, peakRssKb, exitedAt}]
        this.exitTimes = new Map(); // `${pid}:${starttime}` -> exitedAt
        this.cpuEvents = []; // [{at, pid, starttime, name, kind, cpu}] for 2-minute peak attribution
        this.bootSecs = bootTimeSecs();
        this.tickCount = 0;
        this.lastTickAt = null;
        this.rrCursor = 0;
    }

    _recordExit(pid, info, now) {
        if (info.name === MONITOR_NAME) return;
        this.exitTimes.set(processKey(pid, info.starttime), now);
        const notableCpu = info.peakCpu !== null && info.peakCpu !== undefined && info.peakCpu >= 5.0;
        const memPeakKb = info.peakPssKb !== null && info.peakPssKb !== undefined
            ? info.peakPssKb
            : (info.peakRssKb ?? 0);
        if (notableCpu || memPeakKb >= 2048) {
            this.recentExits.unshift({
                pid,
                starttime: info.starttime,
                name: info.name,
                kind: info.kind,
                peakCpu: info.peakCpu,
                peakPssKb: info.peakPssKb,
                peakRssKb: info.peakRssKb ?? null,
                exitedAt: now,
            });
        }
    }

    /** @returns {{procs: object[], totals: object, summary: object, sharedRow: object, compositor: object|null, graphics: object|null, recentPeak: object|null, recentExits: object[]}} */
    tick() {
        this.tickCount += 1;
        const now = this._nowFn();
        const sampleIntervalSecs = this.lastTickAt !== null ? Math.max(0, now - this.lastTickAt) : 0;
        const procs = [];
        const seenStarttimes = new Map();
        const scanned = this._scan();
        // Read /proc/uptime after scanning /proc so starttime never leads kernelUptimeSecs.
        const kernelUptimeSecs = this.lastTickAt !== null ? parseKernelUptimeSecs(this._readUptime()) : null;
        // Refresh at most 2 steady processes per tick in round-robin order so
        // smaps_rollup never stalls the GTK main loop for 25+ ms at once.
        const rrPids = new Set();
        if (scanned.length > 0) {
            const batch = Math.min(2, scanned.length);
            for (let i = 0; i < batch; i++) {
                rrPids.add(scanned[(this.rrCursor + i) % scanned.length].pid);
            }
            this.rrCursor = (this.rrCursor + batch) % scanned.length;
        }

        for (const p of scanned) {
            const stat = p.stat;
            if (!stat) continue;
            const ticks = stat.utime + stat.stime;
            let prev = this.prev.get(p.pid);
            if (prev && !sameProcess(prev, stat)) {
                this._recordExit(p.pid, prev, now);
                this.forget(p.pid);
                prev = undefined;
            }
            let cpu = 0;
            let eventCpu = 0;
            let measured = false;
            if (prev) {
                measured = now > prev.at;
                cpu = cpuPercent(prev, ticks, now);
                eventCpu = cpu;
            } else if (this.lastTickAt !== null) {
                const init = initialCpuSample(ticks, stat.starttime, kernelUptimeSecs, sampleIntervalSecs);
                cpu = init.intervalCpu;
                eventCpu = init.peakCpu;
                measured = init.measured;
            }
            const measuredRssKb = parseRssKbOrNull(this._readStatus(p.pid));
            const rssKb = measuredRssKb ?? 0;

            // Read smaps_rollup for new processes, when VmRSS moved by >1% (>= 16 kB),
            // or when this pid's round-robin slot comes up.
            const cached = this.lastRollup.get(p.pid);
            const rssDelta = cached ? Math.abs(rssKb - cached.rssKb) : Infinity;
            const rssMoved = cached && rssDelta >= 16 && rssDelta > cached.rssKb * 0.01;
            let rollup = cached ? cached.rollup : undefined;
            if (cached === undefined || rssMoved || rrPids.has(p.pid)) {
                rollup = parseSmapsRollup(this._readRollup(p.pid));
                this.lastRollup.set(p.pid, { rollup, rssKb, tick: this.tickCount });
            }
            const pssKb = rollup ? rollup.pssKb : null;
            const privateKb = rollup ? rollup.privateKb : null;
            const sharedSliceKb = rollup ? rollup.sharedSliceKb : null;

            let peakCpu = prev?.peakCpu ?? null;
            if (measured) {
                peakCpu = peakCpu === null ? eventCpu : Math.max(peakCpu, eventCpu);
            }
            const peakPssKb = pssKb !== null
                ? (prev?.peakPssKb !== null && prev?.peakPssKb !== undefined ? Math.max(prev.peakPssKb, pssKb) : pssKb)
                : (prev?.peakPssKb ?? null);
            const peakRssKb = measuredRssKb !== null
                ? (prev?.peakRssKb !== null && prev?.peakRssKb !== undefined ? Math.max(prev.peakRssKb, measuredRssKb) : measuredRssKb)
                : (prev?.peakRssKb ?? null);
            this.prev.set(p.pid, {
                ticks,
                at: now,
                starttime: stat.starttime,
                name: p.name,
                kind: p.kind,
                peakCpu,
                peakPssKb,
                peakRssKb,
            });

            if (measured && eventCpu >= 1.0 && p.name !== MONITOR_NAME) {
                this.cpuEvents.push({ at: now, pid: p.pid, starttime: stat.starttime, name: p.name, kind: p.kind, cpu: eventCpu });
            }

            const stale = this.tickCount % 5 === 1
                ? binaryStale(p.pid, p.argv, this.bootSecs, stat)
                : (this.lastStale.get(p.pid) ?? false);
            this.lastStale.set(p.pid, stale);

            let s = this.series.get(p.pid);
            if (!s) {
                s = { cpu: [], pss: [], priv: [], rss: [] };
                this.series.set(p.pid, s);
            }
            s.cpu.push(cpu);
            s.pss.push(pssKb);
            s.priv.push(privateKb);
            s.rss.push(rssKb);
            if (s.cpu.length > this.history) {
                s.cpu.shift();
                s.pss.shift();
                s.priv.shift();
                s.rss.shift();
            }

            seenStarttimes.set(p.pid, stat.starttime);
            const exp = expectedUsage(p.name);
            procs.push({
                ...p,
                isShared: false,
                cpu,
                rssKb,
                pssKb,
                privateKb,
                sharedSliceKb,
                pssAnonKb: rollup?.pssAnonKb ?? 0,
                pssFileKb: rollup?.pssFileKb ?? 0,
                pssShmemKb: rollup?.pssShmemKb ?? 0,
                swapPssKb: rollup ? rollup.swapPssKb : null,
                threads: stat.threads,
                state: stat.state,
                stale,
                expected: exp.level,
                warnCpu: exp.warnCpu,
                aboveExpected: cpu >= exp.warnCpu,
                uptimeSecs: this.uptimeOf(stat),
            });
        }

        // Record notable exited processes before forgetting them so spikes remain explainable.
        for (const [pid, info] of [...this.prev.entries()]) {
            if (!seenStarttimes.has(pid)) {
                this._recordExit(pid, info, now);
                this.forget(pid);
            }
        }
        const windowCutoff = now - this.history;
        this.recentExits = this.recentExits.filter((e) => e.exitedAt >= windowCutoff).slice(0, 6);
        this.cpuEvents = this.cpuEvents.filter((e) => e.at >= windowCutoff);
        for (const [k, t] of this.exitTimes.entries()) {
            if (t < windowCutoff) this.exitTimes.delete(k);
        }

        const summary = summarizeMemory(procs);
        this.sharedSeries.push(summary.totalSharedKb);
        if (this.sharedSeries.length > this.history) this.sharedSeries.shift();

        procs.sort((a, b) => b.cpu - a.cpu || (b.privateKb ?? b.rssKb) - (a.privateKb ?? a.rssKb) || a.name.localeCompare(b.name));
        const sharedRow = buildSharedRow(procs, summary);

        const compositor = findCompositor(procs);
        if (!compositor) this.lastGraphics = null;
        else if (this.tickCount % 5 === 1 || compositor.pid !== this.graphicsPid) this.lastGraphics = this._readGraphics(compositor.pid);
        this.graphicsPid = compositor?.pid ?? 0;

        const recentPeak = summarizeRecentPeak(this.cpuEvents, seenStarttimes, this.exitTimes, now);

        const recentExits = this.recentExits.map((e) => ({
            ...e,
            ageSecs: Math.max(0, Math.round(now - e.exitedAt)),
        }));

        this.lastTickAt = now;
        return {
            procs,
            totals: summary.totals,
            summary,
            sharedRow,
            compositor,
            graphics: this.lastGraphics,
            recentPeak,
            recentExits,
        };
    }

    /** Drop per-pid state when a process exits or its pid is recycled. */
    forget(pid) {
        this.prev.delete(pid);
        this.series.delete(pid);
        this.lastRollup.delete(pid);
        this.lastStale.delete(pid);
    }

    uptimeOf(stat) {
        if (this.bootSecs === null) return null;
        const started = this.bootSecs + stat.starttime / CLK_TCK;
        return Math.max(0, GLib.get_real_time() / 1e6 - started);
    }

    seriesFor(pid) {
        if (pid === -1) return { cpu: [], pss: this.sharedSeries, priv: this.sharedSeries, rss: [] };
        return this.series.get(pid) ?? { cpu: [], pss: [], priv: [], rss: [] };
    }
}

export function fmtMb(kb) {
    if (kb === null || kb === undefined || !Number.isFinite(kb)) return '-';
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
