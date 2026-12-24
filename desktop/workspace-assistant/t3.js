// The CLI owns its session. Only list and show run before a confirmed write.
// A failed write may have arrived, so never retry it or discard its picture.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { findProgram } from './registry.js';
import { settings, writeAll } from './magic-agent.js';
import { threadRoute } from './destinations.js';
import { readJson, writeJson, savePicture } from './magic-store.js';

const home = GLib.get_home_dir();
const validId = id => typeof id === 'string' && /^[\w][\w-]{0,127}$/.test(id);
const validPath = path => typeof path === 'string' && path.startsWith('/') && path.length <= 1024 &&
    !/[\p{C}]/u.test(path) && GLib.canonicalize_filename(path, null) === path;
const executable = () => findProgram('t3', [home + '/.t3/bin', ...(GLib.getenv('PATH') ?? '').split(':').filter(d => d.startsWith('/'))]);
const cacheName = 'threads.json';
export const messageLimit = 32768;
export const offlineMessage = 'Could not reach T3 Code. Open it and try again.';
const waiting = item => !!(item.waitingForInput || item.pendingQuestionRequestIds?.length || item.pendingRequestCount > 0);

class Unreachable extends Error {}

// Core can kill this program at any moment, so the command never depends on it for
// its end. `timeout` stops it when its time is up, when we ask with TERM, and when
// this program is gone. The AppImage wrapper owns a separate mount: TERM lets its
// exit trap unmount it, and KILL follows after 2.5 seconds.
const supervised = ms => ['/usr/bin/setsid', '/usr/bin/setpriv', '--pdeathsig', 'TERM',
    '/usr/bin/timeout', '--kill-after=2.5', String(ms / 1000 + 1)];
function terminate(child) {
    if (!child.get_identifier()) return Promise.resolve();
    child.send_signal(15);
    return new Promise(resolve => child.wait_async(null, () => resolve()));
}

async function run(args, parent, input, timeout = 8000, dispatched) {
    const path = executable();
    if (!path || parent.is_cancelled() || settings().localOnly) throw Error('T3 Code unavailable');
    const flags = Gio.SubprocessFlags;
    const launcher = new Gio.SubprocessLauncher({ flags: flags.STDOUT_PIPE | flags.STDERR_MERGE |
        (input ? flags.STDIN_PIPE : 0) });
    for (const key of ['LD_PRELOAD', 'WORKSPACE_MAGIC_DIR', 'WORKSPACE_MAGIC_CORE', 'WORKSPACE_CONFIG'])
        launcher.unsetenv(key);
    launcher.set_cwd(home);
    let child, stopping;
    try { child = launcher.spawnv([...supervised(timeout), path, 'thread', ...args]); }
    catch { throw new Unreachable(); }
    const cancel = new Gio.Cancellable();
    const handler = parent.connect(() => {
        cancel.cancel();
        stopping ??= terminate(child);
    });
    let timer = GLib.timeout_add(0, timeout, () => { timer = 0; cancel.cancel(); return GLib.SOURCE_REMOVE; });
    try {
        if (input) {
            const stream = child.get_stdin_pipe();
            const setNonblocking = await import('gi://GLibUnix').then(m => m.default.set_fd_nonblocking)
                .catch(() => GLib.unix_set_fd_nonblocking);
            if (cancel.is_cancelled() || settings().localOnly) throw Error();
            setNonblocking(stream.fd, true);
            dispatched();
            await writeAll(stream, new TextEncoder().encode(input), cancel);
            stream.close(null);
        }
        const stream = child.get_stdout_pipe();
        const chunks = [];
        let length = 0;
        for (;;) {
            const bytes = await new Promise((resolve, reject) => {
                stream.read_bytes_async(65536, 0, cancel, (s, res) => {
                    try { resolve(s.read_bytes_finish(res).toArray()); } catch (e) { reject(e); }
                });
            });
            if (!bytes.length) break;
            length += bytes.length;
            if (length > 4194304) throw Error('Response too long');
            chunks.push(bytes);
        }
        await new Promise((resolve, reject) => child.wait_async(cancel, (p, res) => {
            try { resolve(p.wait_finish(res)); } catch (e) { reject(e); }
        }));
        const data = new Uint8Array(length);
        let at = 0;
        for (const chunk of chunks) { data.set(chunk, at); at += chunk.length; }
        const output = new TextDecoder('utf-8', { fatal: true }).decode(data);
        if (!child.get_successful()) {
            if (args[0] === 'list' && output.trim() === "No T3 Code project matches '" + args[3] +
                "'. Pass a project id or a path inside a project.") return null;
            throw new Unreachable();
        }
        return JSON.parse(output);
    } catch (e) {
        await (stopping ??= terminate(child));
        if (cancel.is_cancelled() && !parent.is_cancelled()) throw new Unreachable();
        throw e;
    } finally {
        parent.disconnect(handler);
        if (timer) GLib.source_remove(timer);
    }
}

function thread(item, path) {
    const route = threadRoute(item?.link);
    if (!route || route.split('/')[1] !== item.threadId || !validId(item.threadId) || item.readOnly ||
        item.archived || typeof item.title !== 'string') return null;
    const title = Array.from(item.title.slice(0, 512).replace(/[\p{C}\p{Z}]+/gu, ' ').trim()).slice(0, 160).join('');
    const known = typeof item.waitingForInput === 'boolean' || item.pendingRequestCount === 0 ||
        Array.isArray(item.pendingQuestionRequestIds) || waiting(item);
    return { kind: 'thread', id: item.threadId, projectId: item.projectId, route, path, title: title || 'Untitled', known,
        updated: Date.parse(item.updatedAt) || 0, waiting: waiting(item), busy: ['running', 'waiting'].includes(item.status) };
}

async function lookup(path, cancel, timeout) {
    if (!validPath(path)) throw Error('Invalid project');
    const items = await run(['list', '--json', '--project', path], cancel, null, timeout);
    if (items === null) return { absent: true, threads: [] };
    const id = items[0]?.projectId;
    const projectId = validId(id) && items.every(item => item?.projectId === id) ? id : null;
    return { projectId, threads: items.map(item => thread(item, path)).filter(Boolean) };
}

export async function listThreads(path, cancel, timeout) {
    return (await lookup(path, cancel, timeout)).threads;
}

// Also handle ~/Projects/Name/Name. Avoid querying every linked worktree.
export function projects() {
    const base = home + '/Projects';
    const paths = [];
    const flags = Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS;
    let files;
    try {
        files = Gio.File.new_for_path(base).enumerate_children('standard::name,standard::type', flags, null);
        for (let f; paths.length < 256 && (f = files.next_file(null));) {
            const name = f.get_name();
            if (f.get_file_type() !== Gio.FileType.DIRECTORY || name.startsWith('.')) continue;
            for (const path of [base + '/' + name, base + '/' + name + '/' + name]) {
                if (!validPath(path)) continue;
                try {
                    const git = Gio.File.new_for_path(path + '/.git').query_info('standard::type,time::modified', flags, null);
                    if (git.get_file_type() !== Gio.FileType.DIRECTORY) continue;
                    paths.push([path, git.get_attribute_uint64('time::modified')]);
                    break;
                } catch { /* No repository here. */ }
            }
        }
    } catch { /* The Projects folder is optional. */ }
    finally { files?.close(null); }
    return paths.sort((a, b) => b[1] - a[1]).map(([path]) => path);
}

const newest = (a, b) => b.updated - a.updated;
export function cachedThreads() {
    const saved = readJson(cacheName);
    if (!Array.isArray(saved)) return [];
    return saved.slice(0, 32).flatMap(t => {
        if (!validPath(t?.path) || !validId(t.projectId) || !validId(t.id) || typeof t.title !== 'string' ||
            typeof t.route !== 'string' || threadRoute('t3code://threads/' + t.route) !== t.route || t.route.split('/')[1] !== t.id) return [];
        const row = thread({ threadId: t.id, projectId: t.projectId, title: t.title, link: 't3code://threads/' + t.route,
            updatedAt: new Date(t.updated).toString(), waitingForInput: t.waiting, status: t.busy ? 'running' : '' }, t.path);
        return row ? [{ ...row, root: validPath(t.root) ? t.root : null }] : [];
    }).filter(Boolean);
}

/** The threads of these projects as they are now. Null for a project that did not answer. */
export async function freshThreads(paths, cancel, timeout) {
    const found = await Promise.all(paths.map(path => lookup(path, cancel, timeout).catch(() => null)));
    const saved = cachedThreads();
    // Only refresh() can tell whether a folder is the root of its project.
    const root = (id, path) => saved.find(t => t.projectId === id && t.root &&
        (path === t.root || path.startsWith(t.root + '/')))?.root ?? null;
    // Two folders can belong to one project.
    const items = [...new Map(found.flatMap((f, i) => f?.threads.map(t =>
        [t.id, { ...t, root: root(t.projectId, paths[i]) }]) ?? [])).values()];
    const answered = paths.filter((_, i) => found[i]);
    const rest = saved.filter(t => !answered.includes(t.path) &&
        !items.some(i => i.id === t.id || i.projectId === t.projectId));
    if (answered.length && !cancel.is_cancelled() && !settings().localOnly) {
        try { writeJson(cacheName, [...items, ...rest].sort(newest).slice(0, 32)); } catch { /* The cache is optional. */ }
    }
    return found.map((f, i) => f && items.filter(t => t.path === paths[i]).sort(newest));
}

export function t3Connection() {
    let threads = [], paths = [], queue = [], notify, offline = false;
    const loaded = new Set(), failed = new Set(), active = new Map(), verified = new Map();
    const reads = new Map();
    const cancel = new Gio.Cancellable();
    const remember = () => {
        try { writeJson(cacheName, threads.slice(0, 32)); } catch { /* The cache is optional. */ }
    };
    function read(path) {
        if (!reads.has(path)) reads.set(path, lookup(path, cancel).catch(e => { reads.delete(path); throw e; }));
        return reads.get(path);
    }

    // A folder inside a project resolves to the same ID as its parent. Walk
    // upwards until the ID changes. Empty lists provide no evidence either way.
    async function refresh(path) {
        const { projectId, threads: items } = await read(path);
        if (cancel.is_cancelled() || settings().localOnly) return;
        offline = false;
        failed.delete(path);
        let root = null;
        if (projectId) {
            const cached = threads.find(t => t.projectId === projectId && t.root &&
                (path === t.root || path.startsWith(t.root + '/')));
            root = cached?.root ?? null;
            for (let at = path; !root && (at === home || at.startsWith(home + '/'));) {
                const parent = GLib.path_get_dirname(at);
                const above = await read(parent);
                if (above.absent || (above.projectId && above.projectId !== projectId)) {
                    root = at;
                    break;
                }
                if (!above.projectId) break;
                at = parent;
            }
        }
        if (cancel.is_cancelled() || settings().localOnly) return;
        loaded.add(path);
        if (root === path) verified.set(path, projectId);
        const merged = new Map(threads.filter(t => t.path !== path && t.projectId !== projectId).map(t => [t.id, t]));
        for (const t of items) merged.set(t.id, { ...t, root });
        threads = [...merged.values()].sort(newest);
        remember();
    }
    function pump() {
        if (cancel.is_cancelled()) return;
        while (active.size < 2 && queue.length) {
            const path = queue.shift();
            const task = refresh(path).catch(e => {
                failed.add(path);
                if (e instanceof Unreachable) {
                    offline = true;
                    queue = [];
                }
            }).finally(() => {
                active.delete(path);
                pump();
            });
            active.set(path, task);
        }
        notify({ threads, paths, loaded, verified, failed, offline, loading: active.size > 0 });
    }
    function more(requested) {
        queue = [...new Set([...requested, ...queue])].filter(p => paths.includes(p) && !loaded.has(p) && !active.has(p));
        pump();
    }
    return {
        listTargets(changed) {
            notify = changed;
            if (settings().localOnly) return;
            threads = cachedThreads();
            if (!executable()) return notify({ missing: true, paths, threads, loaded, verified, failed });
            const recent = [...new Set(threads.map(t => t.path))];
            paths = [...new Set([...recent.slice(0, 2), ...projects(), ...recent])];
            more(paths.slice(0, 1));
        },
        more,
        stop() { cancel.cancel(); return Promise.allSettled([...active.values()]); },
        async sendDraft({ target, message, picture, answer = false, allowed }, signal) {
            let sent = false, file;
            const existing = target.kind === 'thread';
            const check = () => !signal.is_cancelled() && allowed() && !settings().localOnly;
            try {
                if (!check() || !validPath(target.path) || !message.trim() || message.length > messageLimit) throw Error();
                if (existing) {
                    if (!validId(target.id)) throw Error();
                    const result = await run(['show', '--json', '--messages', '0', target.id], signal);
                    const state = result.thread;
                    if (state?.threadId !== target.id || state.projectId !== target.projectId || state.readOnly || state.archived) throw Error();
                    let current = thread(state, target.path);
                    // Some CLI versions only include waitingForInput in the list.
                    if (!state.link || (current && !current.known)) {
                        const fresh = await listThreads(target.path, signal);
                        current = fresh.find(t => t.id === target.id);
                    }
                    if (!current?.known || current.projectId !== target.projectId || current.route !== target.route) throw Error();
                    if (current.waiting !== answer || current.title !== target.title) {
                        current.root = target.root;
                        return { state: 'changed', target: current };
                    }
                } else if (target.kind !== 'project' || !validId(target.projectId) ||
                    verified.get(target.path) !== target.projectId) throw Error();
                if (!check()) throw Error();
                if (picture) {
                    file = savePicture(picture);
                    message += '\n\nPicture saved on this computer: ' + file;
                }
                if (!check()) throw Error();
                const args = existing ? ['send', '--json', target.id, '-'] : ['start', '--json', target.projectId, '-'];
                const result = await run(args, signal, message, 20000, () => { sent = true; });
                if (!validId(result.threadId) || (existing && (result.threadId !== target.id ||
                    !['started', 'queued', 'answered', 'steered', 'restarted'].includes(result.delivery))) ||
                    (!existing && result.projectId !== target.projectId)) throw Error();
                let receipt = target;
                if (!existing) {
                    // Start returns an id without an environment. Only use a verified route.
                    receipt = (await listThreads(target.path, signal).catch(() => []))
                        .find(t => t.id === result.threadId && t.projectId === target.projectId);
                    if (receipt) receipt.root = target.path;
                }
                if (receipt) {
                    threads = [{ ...receipt, updated: Date.now(), waiting: false }, ...threads.filter(t => t.id !== receipt.id)];
                    remember();
                }
                return { state: 'accepted', delivery: result.delivery, route: receipt?.route, id: result.threadId };
            } catch (e) {
                if (file && !sent) GLib.unlink(file);
                return { state: sent ? 'unknown' : 'failed', offline: e instanceof Unreachable };
            }
        },
    };
}
