// The real readers behind lib/checks.js. They only read: files, the names on a bus and
// what a few programs print. Nothing here starts a service or changes a setting.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { parseSmapsRollup, scanShellProcesses } from '../../workspace-monitor/lib/procs.js';
import { resolveConfigPath } from '../../../workspace-theme/config-path.js';
import { CHECKS, limitOf, untested } from './checks.js';

const TOOL = GLib.path_get_dirname(GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]));
export const ROOT = GLib.path_get_dirname(GLib.path_get_dirname(TOOL));
const running = new Set();

/** Run a program with a limit. Resolves to { ok, stdout } and never rejects. */
export const run = (argv, ms) => new Promise((resolve) => {
    let proc;
    let timer = 0;
    const done = (ok, stdout = '', timedOut = false) => {
        if (timer) GLib.source_remove(timer);
        timer = 0;
        running.delete(proc);
        resolve({ ok, stdout, timedOut });
    };
    try {
        const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE });
        launcher.setenv('LC_ALL', 'C', true);
        proc = launcher.spawnv(argv);
        running.add(proc);
        timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            timer = 0;
            proc.force_exit();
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

/** The window closed: end what still runs. */
export function stopAll() {
    for (const proc of running) proc.force_exit();
}

const read = (path) => {
    try {
        return new TextDecoder().decode(GLib.file_get_contents(path)[1]);
    } catch (e) {
        return null;
    }
};

export const io = {
    root: ROOT,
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
    link: (path) => {
        try { return GLib.file_read_link(path); } catch (e) { return null; }
    },
    has: (program) => GLib.find_program_in_path(program) !== null,
    run,
    sleep: (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { resolve(); return GLib.SOURCE_REMOVE; })),
    // The first value of the answer. `args` are strings.
    call: (bus, name, path, iface, method, args = []) => new Promise((resolve, reject) => {
        const params = args.length ? new GLib.Variant(`(${'s'.repeat(args.length)})`, args) : null;
        (bus === 'system' ? Gio.DBus.system : Gio.DBus.session).call(name, path, iface, method, params, null,
            Gio.DBusCallFlags.NO_AUTO_START, 4000, null, (conn, res) => {
                try { resolve(conn.call_finish(res).recursiveUnpack()[0]); } catch (e) { reject(e); }
            });
    }),
    shellMemory: () => scanShellProcesses().filter((p) => p.name !== 'workspace-check')
        .map((p) => parseSmapsRollup(read(`/proc/${p.pid}/smaps_rollup`) ?? '')),
    agentInstalled: () => GLib.file_test(`${ROOT}/workspace-agent`, GLib.FileTest.IS_EXECUTABLE) || GLib.find_program_in_path('workspace-agent') !== null,
    config: () => {
        try { return JSON.parse(read(resolveConfigPath())); } catch (e) { return null; }
    },
};

/**
 * Run one check in a process of its own. A driver that hangs, or a crash, then costs
 * this check alone and never the window.
 */
export async function runCheck(check) {
    const out = await run(['gjs', '-m', `${TOOL}/check.js`, '--one', check.id], limitOf(check));
    if (out.timedOut) return untested(`No answer after ${limitOf(check) / 1000} seconds`);
    try {
        return JSON.parse(out.stdout);
    } catch (e) {
        return untested('This check stopped with an error');
    }
}

export async function runAll(onResult = () => {}) {
    const results = {};
    for (const check of CHECKS) {
        results[check.id] = await runCheck(check);
        onResult(check, results[check.id]);
    }
    return results;
}

/** Plays a short sound. False when nothing on this computer can. */
export async function playSound() {
    const player = ['pw-play', 'paplay'].find(io.has);
    return player !== undefined && (await run([player, `${ROOT}/workspace-theme/sounds/device-added.ogg`], 5000)).ok;
}
