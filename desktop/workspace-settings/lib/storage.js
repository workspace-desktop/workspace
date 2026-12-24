import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { ROOT } from './widgets.js';
import { Stop, api } from './ollama.js';
import { parseTags, validInstalled } from './models.js';
import { readVoice } from './voice.js';

const priority = GLib.PRIORITY_DEFAULT_IDLE;
const cacheLimit = 2 * 1024 * 1024;

export function command(stop, args, update = () => {}, timeout = 0, helper = null, parse = JSON.parse) {
    return new Promise((resolve, reject) => {
        if (stop.stopped) { reject(new Error('Closed')); return; }
        const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE });
        if (args[0] === 'scan') {
            for (const key of ['PICTURES', 'MUSIC', 'VIDEOS', 'DOWNLOAD', 'DOCUMENTS']) {
                const folder = GLib.get_user_special_dir(GLib.UserDirectory[`DIRECTORY_${key}`]);
                if (folder) launcher.setenv(`STORAGE_${key === 'DOWNLOAD' ? 'DOWNLOADS' : key}`, folder, true);
            }
        }
        launcher.setenv('LC_ALL', 'C', true);
        helper ??= GLib.getenv('WORKSPACE_STORAGE_BIN') || `${ROOT}/workspace-storage`;
        const proc = launcher.spawnv(['nice', '-n', '19', 'ionice', '-c3', helper, ...args]);
        const stream = new Gio.DataInputStream({ base_stream: proc.get_stdout_pipe() });
        const cancel = new Gio.Cancellable();
        let timer = 0;
        let value;
        function finish(error) {
            if (!stop.ends.delete(abort)) return;
            if (timer) GLib.source_remove(timer);
            if (error) {
                cancel.cancel();
                proc.force_exit();
                reject(error);
            } else resolve(value);
        }
        const abort = () => finish(new Error('Stopped'));
        stop.ends.add(abort);
        // Don't await an unresponsive mount, even if its process is still in the kernel.
        if (timeout) timer = GLib.timeout_add(priority, timeout, () => {
            timer = 0;
            abort();
            return GLib.SOURCE_REMOVE;
        });
        function read() {
            stream.read_line_async(priority, cancel, (input, res) => {
                if (cancel.is_cancelled()) return;
                try {
                    const [line] = input.read_line_finish_utf8(res);
                    if (line === null) {
                        finish(value && (args[0] !== 'scan' || value.done) ? null : new Error('No result'));
                        return;
                    }
                    value = parse(line);
                    update(value);
                    read();
                } catch (e) { finish(e); }
            });
        }
        read();
    });
}

// Snapper's used-space column counts only blocks exclusive to a snapshot.
// Without quota groups or read permission there is no separate snapshot size.
export async function snapshots(stop, binary = 'snapper') {
    const items = [];
    let bytes = 0;
    const collect = line => {
        const match = /^"?(\d+)"?,"?(\d+(?:\.\d+)?)\s*([KMGTPE]?i?B)?"?$/.exec(line);
        if (!match || !Number(match[1])) return;
        const unit = match[3] ?? 'B';
        const scale = unit === 'B' ? 1 : (unit.includes('i') ? 1024 : 1000) ** ('KMGTPE'.indexOf(unit[0]) + 1);
        const size = Math.round(Number(match[2]) * scale);
        if (!size || !Number.isSafeInteger(bytes + size)) return;
        bytes += size;
        items.push({ snapshot: Number(match[1]), bytes: size });
        items.sort((a, b) => b.bytes - a.bytes);
        if (items.length > 64) items.pop();
    };
    try {
        await command(stop, ['--csvout', '--no-headers', 'list', '--columns', 'number,used-space'],
            collect, 5000, binary, line => line);
    } catch { return null; }
    return bytes ? { items, bytes } : null;
}

function cacheFile(disk) {
    const id = GLib.compute_checksum_for_string(GLib.ChecksumType.SHA256,
        JSON.stringify([disk.path, disk.kind, disk.total]), -1);
    return Gio.File.new_for_path(`${GLib.get_user_cache_dir()}/workspace-storage-${id}.json`);
}

export function save(disk) {
    const payload = new TextEncoder().encode(JSON.stringify(disk.report));
    if (payload.length > cacheLimit) return;
    cacheFile(disk).replace_contents_bytes_async(new GLib.Bytes(payload), null, false,
        Gio.FileCreateFlags.PRIVATE | Gio.FileCreateFlags.REPLACE_DESTINATION, null, (file, res) => {
            try { file.replace_contents_finish(res); } catch { /* The cache is optional. */ }
        });
}

function validReport(report) {
    const bytes = n => Number.isSafeInteger(n) && n >= 0;
    const validItem = i => typeof i.path === 'string' && i.path.startsWith('/') && !i.path.includes('\0') &&
        bytes(i.bytes) && bytes(i.build) && bytes(i.included) && Number.isFinite(i.modified) &&
        typeof i.partial === 'boolean' && typeof i.unreadable === 'boolean' &&
        typeof i.branch === 'string' && typeof i.project === 'string' && typeof i.directory === 'boolean';
    return report.done && bytes(report.time) && report.categories &&
        Object.values(report.categories).every(c => bytes(c.bytes) && bytes(c.build) &&
            Array.isArray(c.denied) && c.denied.length <= 128 && c.denied.every(p => typeof p === 'string' && p.startsWith('/')) &&
            Array.isArray(c.items) && c.items.length <= 1024 && c.items.every(validItem)) &&
        (!report.snapper || (bytes(report.snapper.bytes) && Array.isArray(report.snapper.items) &&
            report.snapper.items.length <= 64 && report.snapper.items.every(i => bytes(i.snapshot) && bytes(i.bytes)))) &&
        Array.isArray(report.models) && report.models.length <= 512 &&
        report.models.every(m => validInstalled(m.name) && bytes(m.bytes));
}

export const load = disk => read(cacheFile(disk));

function read(cached) {
    return new Promise(resolve => {
        cached.read_async(priority, null, (file, result) => {
            let input;
            try { input = file.read_finish(result); } catch { resolve(null); return; }
            input.read_bytes_async(cacheLimit + 1, priority, null, (stream, res) => {
                try {
                    const bytes = stream.read_bytes_finish(res);
                    if (bytes.get_size() > cacheLimit) throw new Error();
                    const report = JSON.parse(new TextDecoder().decode(bytes.toArray()));
                    resolve(validReport(report) ? report : null);
                } catch { resolve(null); }
                finally { stream.close_async(priority, null, null); }
            });
        });
    });
}

const REPORT = /^workspace-storage-[0-9a-f]{64}\.json$/;

/** The biggest amount of build files in a saved report of the last week, or null. */
export async function lastBuilds(folder = GLib.get_user_cache_dir()) {
    const names = await new Promise(resolve => {
        Gio.File.new_for_path(folder).enumerate_children_async('standard::name,time::modified', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, priority, null, (dir, res) => {
            const found = [];
            const time = i => i.get_attribute_uint64('time::modified');
            let all;
            try { all = dir.enumerate_children_finish(res); } catch { resolve(found); return; } // Nothing measured yet.
            const more = () => all.next_files_async(256, priority, null, (_all, next) => {
                let infos = [];
                try { infos = all.next_files_finish(next); } catch { /* What was found so far counts. */ }
                found.push(...infos.filter(i => REPORT.test(i.get_name())));
                if (infos.length) { more(); return; }
                all.close_async(priority, null, null);
                resolve(found.sort((a, b) => time(b) - time(a)).slice(0, 32).map(i => i.get_name()));
            });
            more();
        });
    });
    let best = null;
    for (const name of names) {
        const report = await read(Gio.File.new_for_path(`${folder}/${name}`));
        const bytes = report?.categories.code?.build ?? 0;
        const age = Date.now() - (report?.time ?? 0);
        // Two reports can cover the same drive, so adding them up would lie.
        if (bytes >= 1e9 && age >= 0 && age < 7 * 86400000 && bytes > (best?.bytes ?? 0)) best = { bytes, time: report.time };
    }
    return best;
}

// Tags identify duplicate manifests, but distinct manifests can share weights.
// The overview marks their sum as an upper bound when the store is unreadable.
export function ollamaItems(body) {
    const seen = new Set();
    const items = [];
    for (const m of parseTags(body) ?? []) {
        if (!m.size || m.cloud || (m.digest && seen.has(m.digest))) continue;
        seen.add(m.digest);
        items.push({ name: m.name, bytes: m.size });
    }
    return items.sort((a, b) => b.bytes - a.bytes).slice(0, 512);
}

async function models(stop) {
    const origin = readVoice().config.baseUrl.slice(0, -3);
    const response = await api(origin, '/api/tags', { stop, timeoutMs: 2500 });
    return response.status === 200 ? ollamaItems(response.body) : [];
}

// The page owns all children. Only explicitly requested network scans run.
export class Session {
    stop = new Stop();
    disks = [];
    queue = [];
    active = 0;

    constructor(render, io = { command, load, save, models, snapshots }) {
        this.render = () => {
            if (this.stop.stopped || this.idle) return;
            this.idle = GLib.idle_add(priority, () => {
                this.idle = 0;
                render(this.disks);
                return GLib.SOURCE_REMOVE;
            });
        };
        this.io = io;
    }

    async start(refresh) {
        this.disks = await this.io.command(this.stop, ['list'], undefined, 3000);
        if (this.stop.stopped) return;
        this.disks.sort((a, b) => Number(a.remote) - Number(b.remote) || Number(a.path === '/boot') - Number(b.path === '/boot'));
        const pending = [...this.disks];
        this.render();
        const probe = async () => {
            while (pending.length && !this.stop.stopped) {
                const disk = pending.shift();
                try {
                    Object.assign(disk, await this.io.command(this.stop, ['space', String(disk.id)], undefined, 3000));
                    this.render();
                    if (!refresh || disk.remote) {
                        const cached = await this.io.load(disk);
                        if (!disk.busy && !disk.report) disk.report = cached;
                    }
                    if (!disk.remote && !disk.report) this.measure(disk);
                } catch { disk.error = 'Could not reach this drive.'; }
                this.render();
            }
        };
        await Promise.all(pending.slice(0, 4).map(probe));
    }

    measure(disk) {
        if (disk.busy || this.stop.stopped) return;
        disk.busy = true;
        disk.error = null;
        this.queue.push(disk);
        this.render();
        this.next();
    }

    async next() {
        if (this.active >= 2 || !this.queue.length || this.stop.stopped) return;
        this.active++;
        const disk = this.queue.shift();
        const run = disk.run = {};
        try {
            const args = ['scan', String(disk.id)];
            if (disk.remote) args.push('--network');
            const tags = disk.path === '/' ? this.io.models(this.stop).catch(() => []) : Promise.resolve([]);
            const snapper = disk.path === '/' && disk.kind === 'btrfs' ? this.io.snapshots?.(this.stop) : null;
            tags.then(names => {
                if (!names.length || this.stop.stopped || disk.run !== run) return;
                disk.report ??= { categories: {} };
                disk.report.models = names;
                this.render();
            });
            const report = await this.io.command(this.stop, args, part => {
                part.models = disk.report?.models ?? [];
                disk.report = part;
                this.render();
            });
            report.models = await tags;
            report.snapper = await snapper;
            if (this.stop.stopped) return;
            report.time = Date.now();
            disk.report = report;
            this.io.save(disk);
        } catch { disk.error = 'Could not finish measuring this drive.'; }
        finally {
            disk.busy = false;
            this.active--;
            this.render();
            this.next();
        }
    }

    close() {
        this.stop.stop();
        if (this.idle) GLib.source_remove(this.idle);
        this.idle = 0;
    }
}
