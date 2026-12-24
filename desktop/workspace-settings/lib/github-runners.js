import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { watchUnits } from './security/units.js';

const unix = await import('gi://GLibUnix').then(m => m.default).catch(() => ({
    fd_add_full: GLib.unix_fd_add_full,
}));

const settings = Gio.File.new_for_uri(import.meta.url).get_parent().get_parent().get_path();
const helper = settings + '/tools/github_runners.py';
const flags = Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE;
const path = '/org/workspacedesktop/Runners';
const iface = 'org.workspacedesktop.Runners';
const failure = 'Could not run the GitHub runner helper. Check that Python 3 is installed.';

// JSON goes through a private pipe, including the pasted command. Do not copy
// helper stderr or a failed JSON response into the desktop log.
export function request(data, progress = null, cancel = null) {
    return new Promise((resolve, reject) => {
        const launcher = new Gio.SubprocessLauncher({ flags });
        launcher.unsetenv('LD_PRELOAD');
        const proc = launcher.spawnv(['/usr/bin/python3', '-I', '-B', helper]);
        const pid = Number(proc.get_identifier());
        const input = proc.get_stdin_pipe();
        const output = new Gio.DataInputStream({ base_stream: proc.get_stdout_pipe() });
        let done = false;
        const stop = () => { if (!done && proc.get_identifier()) proc.send_signal(15); };
        const id = cancel?.connect(stop);
        const finish = (result) => {
            if (done) return;
            done = true;
            if (id) cancel.disconnect(id);
            if (!result || result.error) reject(new Error(result?.error || failure));
            else resolve({ ...result, pid });
        };
        const read = () => output.read_line_async(0, null, (stream, res) => {
            try {
                const [line] = stream.read_line_finish_utf8(res);
                const result = JSON.parse(line);
                if (result?.progress) {
                    progress?.(result.progress);
                    read();
                } else finish(result);
            } catch { finish(null); }
        });
        input.write_all_async(new TextEncoder().encode(JSON.stringify(data) + '\n'), 0, null, (stream, res) => {
            try {
                stream.write_all_finish(res);
                stream.close(null);
                read();
            } catch { finish(null); }
        });
    });
}

export function changed() {
    Gio.DBus.session.emit_signal(null, path, iface, 'Changed', null);
}

export const description = r => [
    r.state, r.job, r.since && 'since\u00a0' + r.since, r.draining && 'Stopping after this job',
    r.system && 'The system manages this runner.',
].filter(Boolean).join(' · ');

export function canControl(r) {
    return !r.system && (!r.missing || (r.managed && r.on));
}

export function targets(rows, start) {
    return rows.filter(r => canControl(r) && r.on !== start && !r.draining);
}

export async function act(rows, action, enabled) {
    const errors = [];
    for (const { id, identity, listener, worker, repo } of rows) {
        try {
            await request({ action, id, identity, listener, worker, enabled, repo });
        } catch (e) { errors.push(repo + ' · ' + e.message); }
    }
    changed();
    if (errors.length) throw new Error(errors.join('\n'));
}

// Each refresh gets fresh pidfds from the short-lived child. No timer, resident
// helper or read of /proc is needed while the same job keeps running.
function exits(server, pid, rows, refresh) {
    const handles = new Map();
    const counts = rows.reduce((n, r) => n + Number(!!r.listener) + Number(!!r.worker), 0);
    const close = () => {
        for (const [fd, source] of handles) {
            GLib.source_remove(source);
            GLib.close(fd);
        }
        handles.clear();
    };
    if (!counts) return close;
    const peer = server.accept(null);
    peer.set_blocking(false);
    try {
        if (peer.get_credentials().get_unix_pid() !== pid) return close;
        const connection = peer.connection_factory_create_connection();
        for (let i = 0; i < counts; i++) {
            const fd = connection.receive_fd(null);
            handles.set(fd, unix.fd_add_full(0, fd, GLib.IOCondition.IN | GLib.IOCondition.HUP, () => {
                handles.delete(fd);
                GLib.close(fd);
                refresh();
                return GLib.SOURCE_REMOVE;
            }));
        }
    } catch (e) {
        close();
        throw e;
    } finally { peer.close(); }
    return close;
}

export function observe(update, error) {
    const bus = Gio.DBus.session;
    let disposed = false, busy = false, pending = false, timer = 0;
    let watches = [], stopExits = null, watchKey = '', previous = '';
    function refresh() {
        if (timer || disposed) return;
        timer = GLib.timeout_add(0, 180, () => {
            timer = 0;
            load();
            return GLib.SOURCE_REMOVE;
        });
    }
    function monitor(folder, relevant) {
        try {
            const m = Gio.File.new_for_path(folder).monitor_directory(Gio.FileMonitorFlags.NONE, null);
            m.connect('changed', (_, file, other, event) => {
                if (relevant(file.get_basename(), event)) refresh();
            });
            watches.push(() => m.cancel());
        } catch { /* The folder may be gone. A manual refresh will discover it again. */ }
    }
    function watch(rows) {
        const key = JSON.stringify(rows.map(r => [r.path, r.system, r.missing, r.diag]));
        if (key === watchKey) return;
        watchKey = key;
        for (const stop of watches.splice(0)) stop();
        const units = [], systems = [];
        for (const r of rows) {
            if (r.system) systems.push(r.system);
            else units.push('workspace-runner-' + r.id + '.service', 'workspace-runner-drain-' + r.id + '.service');
            if (r.missing) continue;
            monitor(r.path, name => ['.runner', '.service', '_diag', 'config.sh'].includes(name)
                || name === r.path.split('/').pop());
            if (r.diag) monitor(r.path + '/_diag', (name, event) =>
                name.startsWith('Runner_') || (name.startsWith('Worker_') && event === Gio.FileMonitorEvent.CREATED));
        }
        if (units.length) watches.push(watchUnits(bus, units, refresh));
        if (systems.length) {
            try { watches.push(watchUnits(Gio.DBus.system, systems, refresh)); }
            catch { /* The system bus may be unavailable. */ }
        }
    }
    async function load() {
        if (disposed) return;
        if (busy) { pending = true; return; }
        busy = true;
        let server;
        try {
            const notify = 'workspace-runners-' + GLib.uuid_string_random();
            server = Gio.Socket.new(Gio.SocketFamily.UNIX, Gio.SocketType.STREAM, 0);
            server.set_blocking(false);
            server.bind(Gio.UnixSocketAddress.new_with_type(notify, Gio.UnixSocketAddressType.ABSTRACT), false);
            server.listen();
            const { rows, pid, retry } = await request({ action: 'list', notify });
            if (disposed) return;
            if (retry) { pending = true; return; }
            stopExits?.();
            stopExits = exits(server, pid, rows, refresh);
            watch(rows);
            const next = JSON.stringify(rows);
            if (previous !== next) update(rows);
            previous = next;
        } catch (e) {
            if (!disposed) error(e.message);
        } finally {
            server?.close();
            busy = false;
            if (pending) { pending = false; refresh(); }
        }
    }
    const sub = bus.signal_subscribe(null, iface, 'Changed', path, null, 0, refresh);
    load();
    return {
        refresh,
        close() {
            disposed = true;
            if (timer) GLib.source_remove(timer);
            bus.signal_unsubscribe(sub);
            stopExits?.();
            for (const stop of watches.splice(0)) stop();
        },
    };
}

export function confirmation(rows, action, enabled) {
    if (action === 'stop' && rows.some(r => r.worker)) {
        const jobs = rows.filter(r => r.worker).map(r => r.repo).join(', ');
        return {
            title: 'Stop running jobs?',
            detail: jobs + '\nStopping now will cancel the current job on each busy runner. Idle runners stop immediately.',
            choices: [['Stop after this job', 'after'], ['Stop now', 'now']],
        };
    }
    const unknown = rows.filter(r => !r.known);
    if ((action === 'start' || (action === 'boot' && enabled)) && unknown.length) {
        return {
            title: 'Trust these runner folders?',
            detail: 'These scripts and their jobs run as you and can read your files.\n' +
                unknown.map(r => r.path + '/run.sh').join('\n'),
            choices: [[action === 'start' ? 'Start' : 'Allow startup', action]],
        };
    }
    if (action === 'forget') {
        return {
            title: 'Remove from this computer?',
            detail: 'Workspace will forget ' + rows[0].repo + ' and remove its startup service. Your files will stay in ' +
                rows[0].path + '. Remove the runner on GitHub under Settings, Actions, Runners.',
            choices: [['Forget runner', action]],
        };
    }
    return null;
}
