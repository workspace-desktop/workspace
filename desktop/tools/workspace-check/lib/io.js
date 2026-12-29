// The real readers behind lib/checks.js. They only read: files, the names on a bus, what a
// few programs print and whether the router and three known servers answer. Nothing here starts a service or
// changes a setting. What a person tries out with a button is in lib/try.js.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import { parseSmapsRollup, scanShellProcesses } from '../../workspace-monitor/lib/procs.js';
import { resolveConfigPath } from '../../../workspace-theme/config-path.js';
import { CALL_MS, CHECKS, limitOf, untested } from './checks.js';

const TOOL = GLib.path_get_dirname(GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]));
export const ROOT = GLib.path_get_dirname(GLib.path_get_dirname(TOOL));
/** The folder for what Workspace remembers. */
export const STATE = `${GLib.get_user_state_dir()}/workspace`;
/** What runs right now, as functions that end it. */
export const running = new Set();
let stopped = false;

/** End every process of session `sid`, whatever process group it is in. Any sh can do this, pkill is not on every computer. */
function endSession(sid) {
    if (!sid) return;
    // One of them can start another in between, so look twice.
    for (let i = 0; i < 2; i++) {
        const pids = io.list('/proc').filter((n) => /^\d+$/.test(n)
            && /^ \S \d+ \d+ (\d+) /.exec(read(`/proc/${n}/stat`)?.split(')').pop() ?? '')?.[1] === sid);
        if (!pids.length) return;
        try {
            Gio.Subprocess.new(['sh', '-c', 'kill -KILL "$@"', 'sh', ...pids], Gio.SubprocessFlags.STDERR_SILENCE).wait(null);
        } catch (e) { return; /* no sh */ }
    }
}

/**
 * Run a program with a limit. Resolves to { ok, stdout, timedOut } and never rejects.
 * With `all`, the programs it started itself end with it.
 */
export const run = (argv, ms, all = false) => new Promise((resolve) => {
    if (stopped) { resolve({ ok: false, stdout: '', timedOut: false }); return; }
    let proc;
    let timer = 0;
    let pid;
    const end = () => {
        proc.force_exit();
        // They can be in process groups of their own, `timeout` makes one. The session holds them all.
        if (all) endSession(pid);
    };
    const done = (ok, stdout = '', timedOut = false) => {
        if (timer) GLib.source_remove(timer);
        timer = 0;
        running.delete(end);
        resolve({ ok, stdout, timedOut });
        // A check that crashed leaves its helpers behind.
        if (pid && (all || timedOut)) end();
    };
    try {
        const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE });
        launcher.setenv('LC_ALL', 'C', true);
        // No helper needs a screen, and a connection to :12 starts the bridge for X11 apps.
        launcher.unsetenv('DISPLAY');
        launcher.unsetenv('WAYLAND_DISPLAY');
        proc = launcher.spawnv(all ? ['setsid', ...argv] : argv);
        pid = proc.get_identifier();
        running.add(end);
        timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            timer = 0;
            done(false, '', true);
            return GLib.SOURCE_REMOVE;
        });
        proc.communicate_utf8_async(null, null, (p, res) => {
            if (!timer) return;
            try {
                const [, stdout] = p.communicate_utf8_finish(res);
                done(p.get_successful(), stdout ?? '');
            } catch (e) {
                done(false);
            }
        });
    } catch (e) {
        done(false);
    }
});

/** The window closed: end what still runs, and start no further check. */
export function stopAll() {
    stopped = true;
    for (const end of running) end();
}

const read = (path) => {
    try {
        return new TextDecoder().decode(GLib.file_get_contents(path)[1]);
    } catch (e) {
        return null;
    }
};

// The answer or null, and null after that time in any case.
const limited = (ms, start) => Promise.race([new Promise(start), io.sleep(ms).then(() => null)]);

/** Open a connection and close it again. Gives the time it took in milliseconds, or null. With `refusal` a refused one counts too. */
const reach = (address, port, ms, refusal = false) => limited(ms, (resolve) => {
    const from = GLib.get_monotonic_time();
    const time = () => (GLib.get_monotonic_time() - from) / 1000;
    new Gio.SocketClient({ timeout: 2, enable_proxy: false })
        .connect_async(new Gio.InetSocketAddress({ address: Gio.InetAddress.new_from_string(address), port }), null, (client, res) => {
            try {
                client.connect_finish(res).close(null);
                resolve(time());
            } catch (e) { resolve(refusal && e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.CONNECTION_REFUSED) ? time() : null); }
        });
});

export const io = {
    root: ROOT,
    // Where the session script notes every start and end.
    log: `${STATE}/session.log`,
    // True while the window turns a ring, so few pictures mean something.
    moving: false,
    read,
    list: (path) => {
        const names = [];
        try {
            const dir = GLib.Dir.open(path, 0);
            for (let n; (n = dir.read_name()) !== null;) names.push(n);
            dir.close();
        } catch (e) { /* not on this computer */ }
        return names.sort();
    },
    // When a file last changed, in seconds since 1970.
    changed: (path) => {
        try {
            return Gio.File.new_for_path(path).query_info('time::modified', 0, null).get_attribute_uint64('time::modified');
        } catch (e) { return null; }
    },
    link: (path) => {
        try { return GLib.file_read_link(path); } catch (e) { return null; }
    },
    has: (program) => GLib.find_program_in_path(program) !== null,
    run,
    // Microseconds, the clock systemd uses too. It stops while the computer sleeps.
    monotonic: () => GLib.get_monotonic_time(),
    sleep: (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { resolve(); return GLib.SOURCE_REMOVE; })),
    // The first value of the answer. `args` are strings.
    call: (bus, name, path, iface, method, args = []) => new Promise((resolve, reject) => {
        const params = args.length ? new GLib.Variant(`(${'s'.repeat(args.length)})`, args) : null;
        (bus === 'system' ? Gio.DBus.system : Gio.DBus.session).call(name, path, iface, method, params, null,
            Gio.DBusCallFlags.NO_AUTO_START, CALL_MS, null, (conn, res) => {
                try { resolve(conn.call_finish(res).recursiveUnpack()[0]); } catch (e) { reject(e); }
            });
    }),
    // GTK is loaded here because most checks do without it, and each one is a process of its own.
    versions: async () => {
        const { default: Gtk } = await import('gi://Gtk?version=4.0');
        return { gtk: [Gtk.get_major_version(), Gtk.get_minor_version(), Gtk.get_micro_version()].join('.'),
            gjs: [Math.floor(System.version / 10000), Math.floor(System.version / 100) % 100, System.version % 100].join('.') };
    },
    /** How long the router takes to answer in milliseconds, or null. It is asked for names and for its own page, and "no" is an answer. */
    answers: (address) => limited(1500, (resolve) => {
        const ports = [53, 80];
        let left = ports.length;
        for (const port of ports) reach(address, port, 1500, true).then((ms) => { if (ms !== null || !--left) resolve(ms); });
    }),
    /** The time a connection to each server takes in milliseconds, or null, and whether IPv6 and looking up a name work. */
    internet: async (servers) => {
        const from = GLib.get_monotonic_time();
        const look = (name) => new Promise((resolve) => Gio.Resolver.get_default().lookup_by_name_async(name, null, (r, res) => {
            try { resolve(r.lookup_by_name_finish(res).length ? (GLib.get_monotonic_time() - from) / 1000 : null); } catch (e) { resolve(null); }
        }));
        // Some filters block the names of other name servers.
        const found = limited(2500, async (resolve) => resolve(await look('dns.quad9.net') ?? await look('example.com')));
        const [times, ipv6, names_ms] = await Promise.all([Promise.all(servers.map((s) => reach(s, 443, 2500))), reach('2606:4700:4700::1111', 443, 2500), found]);
        return { times, ipv6: ipv6 !== null, names: names_ms !== null, names_ms };
    },
    // Without the windows somebody opened.
    shellMemory: () => scanShellProcesses().filter((p) => !['workspace-check', 'workspace-monitor', 'workspace-settings'].includes(p.name))
        .map((p) => parseSmapsRollup(read(`/proc/${p.pid}/smaps_rollup`) ?? '')),
    agentInstalled: () => GLib.file_test(`${ROOT}/workspace-agent`, GLib.FileTest.IS_EXECUTABLE) || GLib.find_program_in_path('workspace-agent') !== null,
    // The names that a person can have given to things.
    owner: () => ({ people: [GLib.get_user_name(), GLib.get_real_name()].filter((n) => n !== 'Unknown'), host: GLib.get_host_name() }),
    config: () => {
        try { return JSON.parse(read(resolveConfigPath())); } catch (e) { return null; }
    },
};

/**
 * Run one check in a process of its own. A driver that hangs, or a crash, then costs
 * this check alone and never the window.
 */
export async function runCheck(check, moving = false) {
    const out = await run(['gjs', '-m', `${TOOL}/check.js`, '--one', check.id, ...(moving ? ['moving'] : [])], limitOf(check), true);
    if (out.timedOut) return untested(`No answer after ${limitOf(check) / 1000} seconds`);
    try {
        return JSON.parse(out.stdout);
    } catch (e) {
        return untested('This check stopped with an error');
    }
}

/** The results by id, or null when stopAll() came first. */
export async function runAll(onResult = () => {}, moving = false) {
    const results = {};
    for (const check of CHECKS) {
        results[check.id] = await runCheck(check, moving);
        if (stopped) return null;
        onResult(check, results[check.id]);
    }
    return results;
}
