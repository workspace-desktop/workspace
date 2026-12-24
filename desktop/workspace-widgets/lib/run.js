// Runs a widget's code once. The code sits in the sandbox and can only ask. This
// file decides, with the permissions in widget.json, the user's yes, and whether
// there was a real click.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { childEnv } from '../../workspace-launcher/apps.js';
import { commandText, webHosts } from './manifest.js';
import { actionProblem } from './permissions.js';
import { checkRequest } from './rules.js';
import { firstToGo, startInSandbox, widgetCode } from './sandbox.js';
import { readAll, readLines, readStart, tooMuchJson } from './lines.js';
import { systemValues } from './system.js';
import { checkTree } from './tree.js';
import { KIT_DIR, STATE_BYTES } from './store.js';
import { oneLine } from './text.js';
import { RUN_MEMORY } from './budget.js';
import { inPlace } from './turns.js';
import { collectLater } from './collect.js';

const RUN_SECONDS = 30;
const COMMAND_SECONDS = 25;
const FETCHES = 10;
const COMMANDS = 5;
const ACTS = 5;
const LOG_LINES = 200;
const BYTES = 2 * 1024 * 1024;
const MEMORY = 'widget.js used more memory than a widget may have, about 30 MB';
const LINE = BYTES * 2; // JSON writes some letters as six
// Questions one run may ask: every limit above, and some room for ones that fail.
const ASKS = FETCHES + COMMANDS + ACTS + 10;

/** What a run said went wrong, as plain values, whatever the widget sent. */
export function failure(f) {
    const text = (v, n) => (typeof v === 'string' ? oneLine(v, n).trim() : '');
    const file = text(f?.file, 200);
    return {
        message: text(f?.message, 500) || 'widget.js failed without saying why',
        ...(/^[\w./-]+$/.test(file) && Number.isSafeInteger(f?.line) && f.line > 0 ? { file, line: f.line } : {}),
        bug: f?.bug === true,
    };
}

// Subprocess pipes block. GIO's async write then still writes a long message in
// one call on the main thread, and if the other side stops reading, the host
// stops with it: every card and every timer. Without blocking, GIO waits for
// room in the pipe instead.
const GLibUnix = (await import('gi://GLibUnix').catch(() => null))?.default;
const noBlocking = (stream) => (GLibUnix?.set_fd_nonblocking ?? GLib.unix_set_fd_nonblocking)(stream.fd, true);

// A pipe takes 64 KB at a time, so a long message needs several writes, in order.
function writer(stream) {
    noBlocking(stream);
    let last = Promise.resolve();
    const all = async (bytes) => {
        for (let at = 0; at < bytes.length;) {
            at += await new Promise((resolve, reject) => {
                // One pipe's worth at a time: GLib.Bytes copies what it gets.
                stream.write_bytes_async(new GLib.Bytes(bytes.subarray(at, at + 65536)), GLib.PRIORITY_DEFAULT, null, (s, res) => {
                    try { resolve(s.write_bytes_finish(res)); } catch (e) { reject(e); }
                });
            });
        }
    };
    return (message) => (last = last.then(async () => {
        const bytes = new TextEncoder().encode(`${JSON.stringify(message)}\n`);
        await all(bytes);
        // A long answer leaves several copies behind (lib/collect.js).
        if (bytes.length > 262144) collectLater();
    }));
}

/**
 * The web requests of one run or one set of pictures, through one web.js process.
 * `close()` ends it. `request(r)` resolves to { status, type, text }. `test` is for
 * check and preview: no request and no redirect then reaches the local network.
 */
export function webProcess(widget, settings, test = false) {
    const web = webHosts(widget.manifest, settings);
    const reach = test ? web.filter((w) => !w.local) : web;
    let proc = null;
    let write = null;
    let calls = 0;
    const waiting = new Map();
    const start = () => {
        const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE });
        launcher.unsetenv('LD_PRELOAD');
        // When memory runs out it goes before the host. web.js fetches two answers
        // at a time, which keeps it small (lib/budget.js).
        proc = launcher.spawnv([...firstToGo(), GLib.find_program_in_path('gjs'), '-m', GLib.build_filenamev([KIT_DIR, 'web.js'])]);
        write = writer(proc.get_stdin_pipe());
        readLines(proc.get_stdout_pipe(), LINE, (line) => {
            const a = JSON.parse(line);
            const w = waiting.get(a.call);
            waiting.delete(a.call);
            if (a.error) w?.reject(Object.assign(new Error(a.error), { key: a.key, offline: a.offline }));
            else w?.resolve(a);
        }).catch(() => proc.force_exit()).finally(() => {
            for (const w of waiting.values()) w.reject(new Error('The web request stopped early'));
            waiting.clear();
        });
    };
    return {
        web,
        request(r) {
            if (!proc) start();
            const call = ++calls;
            return new Promise((resolve, reject) => {
                waiting.set(call, { resolve, reject });
                write({ ...r, call, web: reach, keys: widget.manifest.permissions.keys, widget: widget.id }).catch(reject);
            });
        },
        close() { proc?.get_stdin_pipe().close(null); },
        /** Resolves once web.js has ended, after close() or stop(). */
        gone: () => (proc ? ended(proc) : Promise.resolve()),
        stop() { proc?.force_exit(); },
    };
}

/** Run a declared command. Nothing but the list in widget.json decides what starts. */
export async function runCommand(argv) {
    const program = argv[0].startsWith('/') ? argv[0] : GLib.find_program_in_path(argv[0]);
    if (!program || !GLib.file_test(program, GLib.FileTest.IS_EXECUTABLE)) throw new Error(`"${argv[0]}" is not installed`);
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE });
    launcher.set_environ(childEnv());
    for (const [k, v] of [['NO_COLOR', '1'], ['GH_PROMPT_DISABLED', '1'], ['GIT_TERMINAL_PROMPT', '0'], ['PAGER', 'cat']]) launcher.setenv(k, v, true);
    launcher.set_cwd(GLib.get_home_dir());
    // "timeout" puts the command in a group of its own and ends the whole group.
    // A command is the user's own program, so it has no memory limit here. When
    // memory runs out it goes before the host, like the sandboxes.
    const proc = launcher.spawnv([...firstToGo(), 'timeout', '--kill-after=2', String(COMMAND_SECONDS), program, ...argv.slice(1)]);
    const errors = readStart(proc.get_stderr_pipe(), 65536);
    let text;
    try {
        text = await readAll(proc.get_stdout_pipe(), BYTES);
    } catch (e) {
        proc.send_signal(15);
        throw new Error(`"${argv[0]}" wrote more than 2 MB`);
    }
    await ended(proc);
    const code = proc.get_if_exited() ? proc.get_exit_status() : 128 + proc.get_term_sig();
    if (code === 124 || code === 137) throw new Error(`"${argv[0]}" did not finish in ${COMMAND_SECONDS} seconds`);
    return { code, text, errors: await errors };
}

const ended = (proc) => new Promise((resolve) => proc.wait_async(null, (p, res) => { try { p.wait_finish(res); } catch (e) { /* it is gone */ } resolve(); }));

/**
 * One run. Always resolves, to
 *   { tree, state, error: null | { message, file, line, offline, key, bug, own }, problems, log, web, ms }
 * `own` is true when the message is the widget's own words, from an error it
 * threw, and not a refusal of Workspace that it passed on.
 * `web` lists each request: { method, url, status, ok, first }. `first` is the first
 * line of an answer other than 200, such as a failure or a 202 "not ready yet".
 * web.js has already hidden the keys in it.
 *
 * `event` is { name, value }. `byUser` is true only for a click or key press that
 * GTK delivered. `perform(action)` does an action for the user. `samples`, for
 * check and preview, takes the place of commands, keys, the local network and the
 * system values, so that nothing of the user's is read before the user said yes.
 * `refreshCommands` false refuses every command, for a run a countdown started
 * sooner than a refresh would.
 */
export function runWidget(widget, options) {
    // lib/turns.js decides when it starts. A click has a place of its own.
    return inPlace(options.byUser === true ? 'click' : 'refresh', () => runOne(widget, options));
}

async function runOne(widget, { event = { name: 'refresh' }, byUser = false, settings, state = {}, size = [3, 2], perform = null, samples = null, refreshCommands = true }) {
    const { manifest } = widget;
    const p = manifest.permissions;
    const log = [];
    const heard = [];
    const note = (line) => { if (log.length < LOG_LINES) log.push(oneLine(line, 1000)); };
    const began = GLib.get_monotonic_time();
    const done = (o) => ({ tree: null, state, error: null, problems: [], log, web: heard, ms: Math.round((GLib.get_monotonic_time() - began) / 1000), ...o });
    let proc;
    let code;
    try {
        code = (await widgetCode(widget.dir)).map(([path, bytes]) => [`/widget/${path}`, bytes]);
    } catch (e) {
        return done({ error: { message: e instanceof GLib.Error ? `The widget folder cannot be read. ${e.message}` : e.message } });
    }
    try {
        proc = startInSandbox('boot.js', { data: code, memory: RUN_MEMORY });
    } catch (e) {
        return done({ error: { message: `The closed-off space for widgets did not start. ${e.message}` } });
    }
    const write = writer(proc.get_stdin_pipe());
    const web = webProcess(widget, settings, samples !== null);
    const used = { fetch: 0, command: 0, open: 0 };
    let last = null;
    let hostError = null;
    // Workspace's own answers that refused a question. A widget that does not catch
    // one fails with Workspace's words, not its own.
    const told = new Set();
    let asked = 0;
    let stopped = null;
    let late = false;
    const timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, RUN_SECONDS, () => {
        late = true;
        proc.force_exit();
        web.stop();
        return GLib.SOURCE_REMOVE;
    });

    const answer = {
        async fetch({ url, method, headers, body }) {
            if (++used.fetch > FETCHES) throw new Error(`A run can make at most ${FETCHES} requests`);
            const { entry, url: at, error } = checkRequest(url, method, web.web, byUser);
            if (error) throw new Error(error);
            if (samples) {
                const sample = samples.web?.[url] ?? Object.entries(samples.web ?? {}).find(([k]) => k.endsWith('*') && url.startsWith(k.slice(0, -1)))?.[1];
                if (sample !== undefined) return { status: 200, type: 'application/json', text: typeof sample === 'string' ? sample : JSON.stringify(sample) };
                // With a key, every host the widget may reach is the host of a key.
                if (entry.local || method !== 'GET' || Object.keys(p.keys).length > 0) {
                    throw new Error(`A test run does not reach ${at.host}. Put an answer for ${url} in samples.json under "web"`);
                }
            }
            note(`${method} ${at.host}`);
            const short = String(url).slice(0, 200);
            try {
                const r = await web.request({ url, method, headers, body, byUser });
                const ok = r.status >= 200 && r.status < 300;
                const first = r.status === 200 ? '' : String(r.text ?? '').split('\n').map((l) => oneLine(l, 200).trim()).find(Boolean) ?? '';
                if (heard.length < FETCHES) heard.push({ method, url: short, status: r.status, ok, first });
                if (r.status !== 200) note(`${method} ${at.host} answered ${r.status}${first ? `: ${first}` : ''}`);
                return r;
            } catch (e) {
                hostError = { text: e.message, offline: e.offline, key: e.key };
                if (heard.length < FETCHES) heard.push({ method, url: short, status: 0, ok: false, first: oneLine(e.message, 200) });
                throw e;
            }
        },
        async command({ name }) {
            const c = Object.hasOwn(p.commands, name) ? p.commands[name] : null;
            if (!c) throw new Error(`The command "${String(name).slice(0, 60)}" is not in permissions.commands`);
            if (c.when === 'click' && !byUser) throw new Error(`The command "${name}" is only allowed after a click, not in a refresh`);
            if (!refreshCommands) throw new Error(`The command "${name}" runs once a refresh. This run came from a countdown, so it waits for the next refresh`);
            if (++used.command > COMMANDS) throw new Error(`A run can start at most ${COMMANDS} commands`);
            if (samples) {
                const sample = samples.commands?.[name];
                if (sample === undefined) throw new Error(`A test run does not start commands. Put what "${name}" prints in samples.json under "commands"`);
                return { code: 0, text: typeof sample === 'string' ? sample : JSON.stringify(sample) };
            }
            const { code, text, errors } = await runCommand(c.run);
            if (code !== 0) note(`${commandText(c.run)} ended with ${code}: ${errors.trim().slice(0, 500)}`);
            return { code, text };
        },
        async open(action) {
            const problem = actionProblem(manifest, action);
            if (problem) throw new Error(`${problem[0].toUpperCase()}${problem.slice(1)}`);
            if (!byUser) throw new Error('Opening, copying and playback are only allowed after a click, not in a refresh');
            if (++used.open > ACTS) throw new Error(`A click can do at most ${ACTS} things`);
            await perform?.(action);
            return null;
        },
    };

    const errors = [];
    // console.log() comes out as "Gjs-Console-Message: 03:52:49.692: text". The log
    // has its own time, so only the text stays.
    const stderr = readLines(proc.get_stderr_pipe(), 65536, (l) => {
        const line = l.replace(/^(\(gjs:\d+\): )?Gjs-Console-[A-Za-z]+( \*\*)?: [\d:.]+: /, '');
        if (line.trim() && errors.length < 50) errors.push(line.slice(0, 500));
    }).catch(() => readStart(proc.get_stderr_pipe(), 0));
    const stdout = readLines(proc.get_stdout_pipe(), LINE, (line) => {
        if (!line.startsWith('\x1e')) { note(line); return; }
        // Code that asks without end would fill the host's memory with answers.
        if (stopped) return;
        if (++asked > ASKS) {
            stopped = `widget.js asked more than ${ASKS} questions in one run`;
            proc.force_exit();
            return;
        }
        const json = line.slice(1);
        const refused = tooMuchJson(json);
        if (refused) {
            stopped = `widget.js sent data ${refused}`;
            proc.force_exit();
            return;
        }
        const m = JSON.parse(json);
        if (m?.call === undefined) { last = m; return; }
        if (!Object.hasOwn(answer, m.what)) {
            stopped = 'widget.js sent a question Workspace does not know';
            proc.force_exit();
            return;
        }
        Promise.resolve().then(() => {
            if (stopped) throw new Error('The run is over');
            return answer[m.what](m.args ?? {});
        }).then((value) => write({ reply: m.call, value }), (e) => {
            told.add(e.message);
            return write({ reply: m.call, error: e.message });
        }).catch(() => {});
    }).catch(() => { proc.force_exit(); });
    try {
        const system = samples?.system ?? await systemValues(p.system);
        const now = { ...event, byUser };
        await write({ event: now, settings, state, system: Object.fromEntries(p.system.map((s) => [s, system[s] ?? null])), size: { columns: size[0], rows: size[1] }, locale: (GLib.getenv('LC_ALL') || GLib.getenv('LC_TIME') || GLib.getenv('LANG') || 'en').split('.')[0].replace('_', '-').replace(/^(C|POSIX)$/, 'en') });
    } catch (e) { /* it ended before it read the event, so the exit below tells why */ }
    await Promise.all([stdout, stderr, ended(proc)]);
    if (!late) GLib.source_remove(timer);
    // The widget's code has ended, so no answer can reach it any more. web.js goes
    // now, before the place is free for the next run.
    web.stop();
    await web.gone();
    for (const l of errors) note(l);

    if (late) return done({ error: { message: `widget.js did not finish in ${RUN_SECONDS} seconds` } });
    if (stopped) {
        note(stopped);
        return done({ error: { message: stopped } });
    }
    if (last?.failed) {
        const { file, line, bug, message: said } = failure(last.failed);
        const message = said === 'out of memory' ? MEMORY : said;
        const known = hostError?.text === message ? { offline: hostError.offline, key: hostError.key } : {};
        const place = file && !known.offline && !known.key ? `${file} line ${line}: ` : '';
        note(`${place}${message}`);
        return done({ error: { message, ...(file ? { file, line } : {}), bug, ...known, own: message !== MEMORY && !told.has(said) } });
    }
    if (!last) {
        const memory = errors.some((l) => /out of memory|memory allocation|failed to allocate/i.test(l));
        const signal = proc.get_if_exited() ? proc.get_exit_status() - 128 : proc.get_term_sig();
        const blocked = errors.find((l) => /^bwrap: /.test(l));
        const message = blocked ? `The closed-off space for widgets did not start. ${blocked}`
            : memory ? MEMORY
                // The processor limit sends SIGXCPU and only a second later SIGKILL.
                // A SIGKILL alone came from outside, mostly the kernel when the
                // widgets ran out of memory together.
                : signal === 24 ? 'widget.js used more than 5 seconds of processor time'
                    : signal === 9 ? 'widget.js was stopped from outside, most likely because the widgets ran out of memory'
                        : 'widget.js stopped without an answer';
        note(message);
        return done({ error: { message } });
    }
    const { tree, problems, nodes } = checkTree(last.tree, { allowed: (a) => actionProblem(manifest, a) });
    if (!tree) {
        note(`The tree is wrong. ${problems.join('. ')}`);
        return done({ error: { message: `The content has a mistake. ${problems[0]}` }, problems });
    }
    const next = last.state !== null && typeof last.state === 'object' && !Array.isArray(last.state) ? last.state : state;
    if (JSON.stringify(next).length > STATE_BYTES) return done({ error: { message: 'ctx.state is larger than 64 KB' } });
    return done({ tree, state: next, nodes });
}
