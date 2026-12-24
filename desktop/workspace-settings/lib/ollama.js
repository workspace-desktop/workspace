// Talks to Ollama on this computer, huggingface.co and ollama.com for the Local
// models page, and runs its downloads. Local Ollama requests use direct
// loopback sockets; external HTTPS requests use curl with a size and time
// limit. Nothing here runs until the page asks.

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { readFile, runCmd, READ_TIMEOUT_MS } from './widgets.js';
import { bytesPart } from '../../workspace-theme/bytes.js';
import { configCandidates, watchPaths } from '../../workspace-theme/config-path.js';
import { DISK_RESERVE, bytes, clean, newPull, parseManifest, parseName, parseTags, manifestPath, pullError, pullLine, title } from './models.js';

const ENCODER = new TextEncoder();
const DECODER = new TextDecoder();
const MAX_HEADERS = 32 * 1024;

/** The only two hosts this page asks. Tests pass their own. */
export const HOSTS = Object.freeze({ huggingface: 'https://huggingface.co', ollama: 'https://ollama.com' });

/** Stops requests: each running one adds its own way to end. */
export class Stop {
    stopped = false;
    ends = new Set();

    stop() {
        this.stopped = true;
        for (const end of [...this.ends]) end();
    }
}

/**
 * Run curl and hand its output to `onData` as Uint8Array chunks. Resolves with
 * the exit code, or -1 when it was stopped, ran too long or sent more than
 * `limit` bytes. Never rejects.
 */
function curl(args, { onData, limit = Infinity, timeoutMs = 0, stop = null }) {
    return new Promise((resolve) => {
        let proc;
        if (stop?.stopped) {
            resolve(-1);
            return;
        }
        try {
            // -q comes first so a ~/.curlrc cannot add a proxy, a header or redirects.
            proc = Gio.Subprocess.new(['curl', '-q', '-sS', '-g', '-N', '--connect-timeout', '8', ...args],
                Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE);
        } catch (e) {
            resolve(-1);
            return;
        }
        let ended = false;
        const end = () => {
            ended = true;
            proc.force_exit();
        };
        stop?.ends.add(end);
        const timer = timeoutMs ? GLib.timeout_add(GLib.PRIORITY_DEFAULT, timeoutMs, () => {
            end();
            return GLib.SOURCE_CONTINUE; // removed below
        }) : 0;
        const pipe = proc.get_stdout_pipe();
        let seen = 0;
        const read = () => pipe.read_bytes_async(32768, GLib.PRIORITY_DEFAULT_IDLE, null, (p, res) => {
            let chunk = null;
            try { chunk = p.read_bytes_finish(res).toArray(); } catch (e) { end(); }
            if (chunk?.length && !ended) {
                seen += chunk.length;
                if (seen > limit || onData(chunk) === false) end();
            }
            if (chunk?.length && !ended) {
                read();
                return;
            }
            proc.wait_async(null, (done, result) => {
                try { done.wait_finish(result); } catch (e) { /* the exit code says it */ }
                if (timer) GLib.source_remove(timer);
                stop?.ends.delete(end);
                resolve(ended || !done.get_if_exited() ? -1 : done.get_exit_status());
            });
        });
        read();
    });
}

/** One whole answer as { status, body }. Status 0 means there was none. */
async function fetch(args, { limit, timeoutMs, stop }) {
    const chunks = [];
    const code = await curl(['--max-filesize', `${limit}`, '-w', '\n%{http_code}', ...args],
        { onData: (c) => { chunks.push(c); }, limit: limit + 16, timeoutMs, stop });
    if (code !== 0) return { status: 0, body: '' };
    const all = new Uint8Array(chunks.reduce((n, c) => n + c.length, 0));
    let at = 0;
    for (const c of chunks) {
        all.set(c, at);
        at += c.length;
    }
    const text = DECODER.decode(all);
    const cut = text.lastIndexOf('\n');
    return { status: Number(text.slice(cut + 1)) || 0, body: text.slice(0, cut) };
}

function parseLoopback(origin) {
    const m = /^http:\/\/(?:(\d+\.\d+\.\d+\.\d+)|\[([a-fA-F0-9:.]+)\]):(\d{1,5})$/.exec(origin);
    if (!m) return null;
    const port = Number(m[3]);
    if (port < 1 || port > 65535) return null;
    const host = m[1] || m[2];
    const ip = Gio.InetAddress.new_from_string(host);
    if (!ip || !ip.get_is_loopback() || (ip.get_family() === Gio.SocketFamily.IPV4) !== !!m[1]) return null;
    return { host, hostHeader: m[2] ? `[${host}]:${port}` : `${host}:${port}`, port };
}

function concatBytes(parts, total) {
    if (parts.length === 1) return parts[0];
    const out = new Uint8Array(total);
    let at = 0;
    for (const p of parts) {
        out.set(p, at);
        at += p.length;
    }
    return out;
}

function findHeaderEnd(buf) {
    for (let i = 0; i <= buf.length - 4; i++) {
        if (buf[i] === 13 && buf[i + 1] === 10 && buf[i + 2] === 13 && buf[i + 3] === 10) return i;
    }
    return -1;
}

/**
 * HTTP/1.1 request to a loopback address over Gio.SocketClient, bypassing
 * proxies, curl startup and redirects. Resolves with { status, connected, ok }.
 */
function localHttp(origin, path, { method = null, body = null, onData, limit = Infinity, timeoutMs = 0, stop = null } = {}) {
    return new Promise((resolve) => {
        const target = parseLoopback(origin);
        if (!target || typeof path !== 'string' || !path.startsWith('/') || /[\r\n\s]/.test(path) || stop?.stopped) {
            resolve({ status: 0, connected: false, ok: false });
            return;
        }
        const cancel = new Gio.Cancellable();
        let conn = null;
        let ended = false;
        let finished = false;
        let connected = false;
        const end = () => {
            ended = true;
            cancel.cancel();
            try { conn?.close(null); } catch { /* already closed */ }
        };
        stop?.ends.add(end);
        let timer = timeoutMs ? GLib.timeout_add(GLib.PRIORITY_DEFAULT, timeoutMs, () => {
            timer = 0;
            end();
            return GLib.SOURCE_REMOVE;
        }) : 0;
        const done = (status, ok) => {
            if (finished) return;
            finished = true;
            if (timer) {
                GLib.source_remove(timer);
                timer = 0;
            }
            stop?.ends.delete(end);
            try { conn?.close(null); } catch { /* already closed */ }
            resolve({ status: ended || !ok ? 0 : status, connected, ok: !ended && ok });
        };

        const client = new Gio.SocketClient({ enable_proxy: false, timeout: 8 });
        const addr = Gio.InetSocketAddress.new_from_string(target.host, target.port);
        client.connect_async(addr, cancel, (cl, res) => {
            try { conn = cl.connect_finish(res); } catch { done(0, false); return; }
            connected = true;
            // The 8 seconds are for connecting. Ollama sends nothing for longer
            // than that while it checks a large download.
            conn.get_socket().set_timeout(0);
            if (ended) { done(0, false); return; }
            const verb = method ?? (body !== null ? 'POST' : 'GET');
            const payload = body !== null ? ENCODER.encode(JSON.stringify(body)) : null;
            const head = `${verb} ${path} HTTP/1.1\r\nHost: ${target.hostHeader}\r\nConnection: close\r\n`
                + (payload ? `Content-Type: application/json\r\nContent-Length: ${payload.length}\r\n` : '')
                + '\r\n';
            const headBytes = ENCODER.encode(head);
            const reqBytes = payload ? concatBytes([headBytes, payload], headBytes.length + payload.length) : headBytes;

            const output = conn.get_output_stream();
            const input = conn.get_input_stream();
            const write = (bytes) => output.write_bytes_async(bytes, GLib.PRIORITY_DEFAULT, cancel, (o, wres) => {
                let sent;
                try { sent = o.write_bytes_finish(wres); } catch { done(0, false); return; }
                if (!sent) { done(0, false); return; }
                if (sent < bytes.get_size()) {
                    write(bytesPart(bytes, sent, bytes.get_size() - sent));
                    return;
                }

                let headBuf = new Uint8Array(0);
                let status = 0;
                let parsedHead = false;
                let chunked = false;
                let contentLength = -1;
                let seen = 0;
                // A zero chunk ends with an empty line.
                let cState = 'size';
                let cLeft = 0;
                let cBuf = new Uint8Array(0);

                const emit = (slice) => {
                    if (!slice.length) return true;
                    seen += slice.length;
                    if (seen > limit || onData(slice) === false) {
                        end();
                        return false;
                    }
                    return true;
                };

                const feedChunked = (data) => {
                    if (cBuf.length) {
                        const merged = new Uint8Array(cBuf.length + data.length);
                        merged.set(cBuf, 0);
                        merged.set(data, cBuf.length);
                        data = merged;
                        cBuf = new Uint8Array(0);
                    }
                    let pos = 0;
                    while (pos < data.length) {
                        if (cState === 'done') return false;
                        if (cState === 'size') {
                            let crlf = -1;
                            for (let i = pos; i < data.length - 1; i++) {
                                if (data[i] === 13 && data[i + 1] === 10) { crlf = i; break; }
                            }
                            if (crlf < 0) {
                                if (data.length - pos > 128) return false;
                                cBuf = data.slice(pos);
                                return true;
                            }
                            const line = DECODER.decode(data.subarray(pos, crlf)).split(';', 1)[0].trim();
                            if (!/^[0-9a-fA-F]{1,12}$/.test(line)) return false;
                            cLeft = Number.parseInt(line, 16);
                            pos = crlf + 2;
                            cState = cLeft ? 'data' : 'end';
                        } else if (cState === 'data') {
                            const take = Math.min(cLeft, data.length - pos);
                            if (!emit(data.subarray(pos, pos + take))) return false;
                            pos += take;
                            cLeft -= take;
                            if (cLeft === 0) cState = 'crlf';
                        } else {
                            if (data.length - pos < 2) {
                                cBuf = data.slice(pos);
                                return true;
                            }
                            if (data[pos] !== 13 || data[pos + 1] !== 10) return false;
                            pos += 2;
                            cState = cState === 'end' ? 'done' : 'size';
                        }
                    }
                    return true;
                };

                const feedBody = (data) => {
                    if (chunked) return feedChunked(data);
                    if (contentLength >= 0 && data.length > contentLength - seen) return false;
                    return emit(data);
                };

                const readNext = () => {
                    if (ended) { done(0, false); return; }
                    if (parsedHead && ((chunked && cState === 'done') || (contentLength >= 0 && seen >= contentLength))) {
                        done(status, true);
                        return;
                    }
                    input.read_bytes_async(32768, GLib.PRIORITY_DEFAULT, cancel, (inp, rres) => {
                        let chunk = null;
                        try { chunk = inp.read_bytes_finish(rres).toArray(); } catch { done(0, false); return; }
                        if (!chunk.length) {
                            if (!parsedHead) { done(0, false); return; }
                            if (chunked) { done(status, cState === 'done'); return; }
                            if (contentLength >= 0) { done(status, seen >= contentLength); return; }
                            done(status, true);
                            return;
                        }
                        if (!parsedHead) {
                            const next = new Uint8Array(headBuf.length + chunk.length);
                            next.set(headBuf, 0);
                            next.set(chunk, headBuf.length);
                            const cut = findHeaderEnd(next);
                            if (cut < 0) {
                                if (next.length > MAX_HEADERS) { done(0, false); return; }
                                headBuf = next;
                                readNext();
                                return;
                            }
                            if (cut + 4 > MAX_HEADERS) { done(0, false); return; }
                            const headerText = DECODER.decode(next.subarray(0, cut));
                            const lines = headerText.split('\r\n');
                            const sm = /^HTTP\/1\.[01] (\d{3})(?:\s|$)/.exec(lines[0] ?? '');
                            if (!sm) { done(0, false); return; }
                            status = Number(sm[1]);
                            for (let i = 1; i < lines.length; i++) {
                                const col = lines[i].indexOf(':');
                                if (col <= 0) continue;
                                const k = lines[i].slice(0, col).trim().toLowerCase();
                                const v = lines[i].slice(col + 1).trim();
                                if (k === 'transfer-encoding') {
                                    if (chunked || v.toLowerCase() !== 'chunked') { done(0, false); return; }
                                    chunked = true;
                                } else if (k === 'content-length') {
                                    if (contentLength >= 0 || !/^\d+$/.test(v)) { done(0, false); return; }
                                    contentLength = Number(v);
                                    if (!Number.isSafeInteger(contentLength)) { done(0, false); return; }
                                }
                            }
                            if (chunked && contentLength >= 0) { done(0, false); return; }
                            if (contentLength > limit) { done(0, false); return; }
                            parsedHead = true;
                            headBuf = null;
                            if (status === 204 || status === 304) { done(status, true); return; }
                            const bodyPart = next.subarray(cut + 4);
                            if (bodyPart.length && !feedBody(bodyPart)) { done(0, false); return; }
                        } else if (!feedBody(chunk)) {
                            done(0, false);
                            return;
                        }
                        readNext();
                    });
                };
                readNext();
            });
            write(new GLib.Bytes(reqBytes));
        });
    });
}

/**
 * Ask Ollama. `origin` is http on a loopback address: the page takes it from
 * readVoice(), which refuses anything else.
 */
export async function api(origin, path, { method = null, body = null, timeoutMs = 6000, stop = null } = {}) {
    const chunks = [];
    let total = 0;
    const { status, ok } = await localHttp(origin, path, {
        method,
        body,
        limit: 8 * 1024 * 1024,
        timeoutMs,
        stop,
        onData: (c) => {
            chunks.push(c.slice());
            total += c.length;
        },
    });
    if (!ok) return { status: 0, body: '' };
    return { status, body: total ? DECODER.decode(concatBytes(chunks, total)) : '' };
}

export function versionOf({ status, body }) {
    if (status !== 200) return '';
    try { return clean(JSON.parse(body).version, 24); } catch { return ''; }
}

/** Ask one of the two public hosts, without a user agent, cookies or redirects. */
export function ask(hosts, host, path, { stop = null } = {}) {
    const url = `${hosts[host]}${path}`;
    return fetch(['-A', '', '--proto', url.startsWith('https:') ? '=https' : '=http', url],
        { limit: 4 * 1024 * 1024, timeoutMs: 15000, stop });
}

/** What a download would weigh: { size }, or { error } in plain words. */
export async function lookUp(hosts, name, stop) {
    const { status, body } = await ask(hosts, ...manifestPath(parseName(name)), { stop });
    const found = status === 200 ? parseManifest(body) : null;
    if (found?.cloud) return { error: 'This model runs on ollama.com, not on this computer.' };
    if (found?.size) return { size: found.size };
    if (status === 0) return { error: 'No answer. Check the network and try again.' };
    if (status === 429 || status >= 500) return { error: 'The site is busy. Try again in a few minutes.' };
    if (status === 401 || status === 403) return { error: 'This model does not exist, or its author wants you to sign in first.' };
    return { error: name.includes(':') ? 'No model has this name.'
        : 'No model has this name. Some need a size after it, such as :8b. The website lists them.' };
}

// --- this computer ----------------------------------------------------------

const systemctl = async (args) => {
    const res = await runCmd(['systemctl', ...args], { timeoutMs: READ_TIMEOUT_MS });
    const out = {};
    if (res.ok) {
        for (const line of res.stdout.split('\n')) {
            const at = line.indexOf('=');
            if (at > 0) out[line.slice(0, at)] = line.slice(at + 1);
        }
    }
    return out;
};

const homeOf = (user) => readFile('/etc/passwd')?.split('\n')
    .map((l) => l.split(':')).find((f) => f[0] === user)?.[5] ?? null;

/** OLLAMA_MODELS from a unit's Environment property, where systemd may quote it. */
export function modelsFolder(environment) {
    const m = /(?:^| )(?:"OLLAMA_MODELS=([^"]+)"|OLLAMA_MODELS=([^ "]+))/.exec(environment ?? '');
    const path = m?.[1] ?? m?.[2] ?? null;
    return path?.startsWith('/') ? path : null;
}

/**
 * How Ollama is installed: { program, user, system, folder }. `user` and
 * `system` say whether a service of that kind exists. `folder` is where its
 * models go, or null when only Ollama itself knows.
 */
export async function findOllama() {
    const ask = ['show', 'ollama.service', '-p', 'LoadState', '-p', 'ActiveState', '-p', 'User', '-p', 'Environment'];
    const [user, system] = await Promise.all([systemctl(['--user', ...ask]), systemctl(ask)]);
    const program = GLib.find_program_in_path('ollama')
        ?? ['/usr/local/bin/ollama', '/usr/bin/ollama'].find((p) => GLib.file_test(p, GLib.FileTest.IS_EXECUTABLE)) ?? null;
    const home = `${GLib.get_home_dir()}/.ollama/models`;
    let folder = GLib.file_test(home, GLib.FileTest.IS_DIR) ? home : null;
    if (user.ActiveState === 'active') folder = modelsFolder(user.Environment) ?? home;
    else if (system.ActiveState === 'active') {
        const base = homeOf(system.User || 'root');
        folder = modelsFolder(system.Environment) ?? (base ? `${base}/.ollama/models` : null);
    }
    return { program, user: user.LoadState === 'loaded', system: system.LoadState === 'loaded', folder };
}

export const startUserService = () => runCmd(['systemctl', '--user', 'start', 'ollama.service'], { timeoutMs: 20000 });

/**
 * Free space where `folder` is, or null. The folder can belong to a system
 * user, so this asks the closest parent that answers.
 */
export async function freeSpace(folder) {
    for (let path = folder; path; path = path === '/' ? null : GLib.path_get_dirname(path)) {
        const free = await new Promise((resolve) => {
            Gio.File.new_for_path(path).query_filesystem_info_async('filesystem::free', GLib.PRIORITY_DEFAULT, null, (f, res) => {
                try {
                    const info = f.query_filesystem_info_finish(res);
                    resolve(info.has_attribute('filesystem::free') ? info.get_attribute_uint64('filesystem::free') : null);
                } catch (e) { resolve(null); }
            });
        });
        if (free !== null) return free;
    }
    return null;
}

/** { ram, vram, brand } in bytes. The largest graphics card counts. */
export async function thisComputer() {
    const ram = Number(/^MemTotal:\s+(\d+) kB/m.exec(readFile('/proc/meminfo') ?? '')?.[1] ?? 0) * 1024;
    let vram = 0;
    let brand = '';
    for (let i = 0; i < 8; i++) {
        const device = `/sys/class/drm/card${i}/device`;
        const size = Number(readFile(`${device}/mem_info_vram_total`) ?? 0);
        if (size > vram) {
            vram = size;
            brand = 'amd';
        }
    }
    // A laptop can sleep its NVIDIA card; only ask the driver when it is loaded.
    if (GLib.file_test('/proc/driver/nvidia/gpus', GLib.FileTest.IS_DIR)) {
        const res = await runCmd(['nvidia-smi', '--query-gpu=memory.total', '--format=csv,noheader,nounits'],
            { timeoutMs: READ_TIMEOUT_MS });
        const size = res.ok ? Math.max(0, ...res.stdout.split('\n').map(Number).filter(Number.isFinite)) * 2 ** 20 : 0;
        if (size > vram) {
            vram = size;
            brand = 'nvidia';
        }
    }
    return { ram, vram, brand };
}

/** The command that installs Ollama here and starts it, or null when we know none. */
export function installCommand(osRelease, brand) {
    const value = (key) => new RegExp(`^${key}="?([^"\n]*)"?$`, 'm').exec(osRelease ?? '')?.[1] ?? '';
    const ids = `${value('ID')} ${value('ID_LIKE')}`.split(/\s+/);
    const start = ' && sudo systemctl enable --now ollama';
    if (ids.includes('arch')) {
        const extra = { amd: ' ollama-rocm', nvidia: ' ollama-cuda' }[brand] ?? '';
        return `sudo pacman -S ollama${extra}${start}`;
    }
    if (ids.includes('fedora')) return `sudo dnf install ollama${start}`;
    if (ids.includes('opensuse-tumbleweed')) return `sudo zypper install ollama${start}`;
    return null;
}

// --- downloads --------------------------------------------------------------

const MAX_LINE = 64 * 1024;
const STALL_US = 20 * 1e6;
const DOWN = 'Ollama is not running. Start it, then continue.';
const NO_LIST = 'Could not check the Ollama model list. Try again.';

/**
 * The download queue. One model at a time, in order. Each item is
 * { name, title, state, total, done, speed, phase, stalled, error } with state
 * 'waiting', 'running', 'paused', 'failed' or 'done'.
 *
 * Settings saves unfinished downloads. Ollama can discard partial files,
 * so continuing a download may start it over.
 *
 * `onList` runs when an item is added, removed or changes state, `onProgress`
 * at most twice a second while one runs.
 */
export class Downloads {
    constructor({ origin, configuredOrigin, free, path, onList, onProgress }) {
        Object.assign(this, { origin, configuredOrigin, free, path, onList, onProgress });
        this.items = this._load();
        this._stop = null;
        this._closed = false;
    }

    _load() {
        let saved = [];
        try { saved = JSON.parse(readFile(this.path) ?? '[]'); } catch (e) { /* start empty */ }
        const number = (v) => (Number.isFinite(v) && v > 0 && v < 1e14 ? v : 0);
        const seen = new Set();
        return (Array.isArray(saved) ? saved : [])
            .filter((i) => parseName(i?.name) && !seen.has(i.name) && seen.add(i.name))
            .map((i) => this._item(i.name, number(i.total), { state: 'paused', done: Math.min(number(i.done), number(i.total)) }));
    }

    _item(name, total, more = {}) {
        return { name, title: title(name), total, done: 0, speed: 0, phase: 'start', stalled: false, error: '', state: 'waiting', ...more };
    }

    _changed() {
        const open = this.items.filter((i) => i.state !== 'done').map(({ name, total, done }) => ({ name, total, done }));
        try {
            if (open.length || GLib.file_test(this.path, GLib.FileTest.EXISTS)) {
                GLib.mkdir_with_parents(GLib.path_get_dirname(this.path), 0o700);
                GLib.file_set_contents_full(this.path, `${JSON.stringify(open)}\n`, GLib.FileSetContentsFlags.CONSISTENT, 0o600);
            }
        } catch (e) {
            logError(e, 'workspace-settings: could not save the list of model downloads');
        }
        if (!this._closed) this.onList();
    }

    find(name) {
        return this.items.find((i) => i.name === name && i.state !== 'done') ?? null;
    }

    setOrigin(origin) {
        if (origin === this.origin) return;
        this.origin = origin;
        let changed = false;
        for (const item of this.items) {
            if (item.state !== 'running' && item.state !== 'waiting') continue;
            item.state = 'paused';
            changed = true;
        }
        this._stop?.stop();
        if (changed) this._changed();
        else if (!origin) this.onList();
    }

    _checkOrigin() {
        if (this.configuredOrigin && this.configuredOrigin() !== this.origin) this.setOrigin(null);
        return !!this.origin;
    }

    add(name, total = 0) {
        if (!this.origin || this._closed || !parseName(name) || this.find(name)) return;
        this.items = this.items.filter((i) => i.name !== name);
        this.items.push(this._item(name, total));
        this._changed();
        this._next();
    }

    pause(item) {
        if (item.state === 'waiting') {
            item.state = 'paused';
            this._changed();
        } else if (item.state === 'running') {
            item.state = 'paused';
            this._stop.stop();
        }
    }

    resume(item) {
        if (!this.origin || this._closed || !['paused', 'failed'].includes(item.state)) return;
        Object.assign(item, { state: 'waiting', error: '', stalled: false });
        this._changed();
        this._next();
    }

    remove(item) {
        this.items = this.items.filter((i) => i !== item);
        if (item.state === 'running') {
            item.state = 'paused';
            this._stop.stop();
        }
        this._changed();
    }

    /** Settings closes: stop the running download and keep it in the saved list. */
    close() {
        this._closed = true;
        const running = this.items.find((i) => i.state === 'running');
        if (running) {
            running.state = 'paused';
            this._stop.stop();
        }
        this._changed();
    }

    async _next() {
        // Wait for the previous request to end before starting another.
        if (this._closed || this._stop) return;
        const item = this.items.find((i) => i.state === 'waiting');
        if (!item) return;
        const stop = new Stop();
        this._stop = stop;
        Object.assign(item, { state: 'running', phase: 'start', speed: 0, stalled: false, error: '' });
        this._changed();
        let error = '';
        const watch = this.configuredOrigin && watchPaths(configCandidates, () => {
            if (!stop.stopped) this._checkOrigin();
        });
        try { error = await this._pull(item, stop); } catch (e) {
            logError(e, 'workspace-settings: a model download failed');
            error = 'Ollama could not download this model.';
        }
        watch?.cancel();
        this._stop = null;
        if (item.state === 'running') {
            item.state = error ? 'failed' : 'done';
            item.error = error;
        }
        // The rest of the queue would fail the same way.
        if (error === DOWN || error === NO_LIST) for (const i of this.items) if (i.state === 'waiting') i.state = 'paused';
        if (this._closed) return;
        this._changed();
        this._next();
    }

    async _space(needed) {
        let free;
        try { free = await this.free(); } catch { return 'Could not check the free disk space. Try again.'; }
        const more = needed + DISK_RESERVE;
        if (free === null || !needed || free >= more) return '';
        return `This needs ${bytes(more)} of free space, and the disk has ${bytes(free)}. Delete a model, then continue.`;
    }

    /** Pull one item. Resolves with an error text, or '' when it is installed. */
    async _pull(item, stop) {
        const origin = this.origin;
        let remaining = item.total - item.done;
        const full = await this._space(remaining);
        if (stop.stopped || !this._checkOrigin() || full) return full;
        const [version, tags] = await Promise.all([api(origin, '/api/version', { stop }), api(origin, '/api/tags', { stop })]);
        if (stop.stopped || !this._checkOrigin()) return '';
        if (!versionOf(version)) return DOWN;
        if (tags.status !== 200 || !parseTags(tags.body)) return NO_LIST;
        const state = newPull(item.total);
        // Saved bytes can only belong to files Ollama has not mentioned yet.
        const saved = item.done;
        const progress = () => Math.max(state.done, Math.min(saved, state.done + state.expected - state.filesTotal));
        let line = []; // the unfinished line: chunks and their length
        let length = 0;
        let broken = false;
        let moved = GLib.get_monotonic_time(); // the last time bytes arrived
        let shown = 0;
        let checking = null;
        let needed = 0;
        let noSpace = '';
        let samples = [];

        const show = (force = false) => {
            const now = GLib.get_monotonic_time();
            if (!force && now - shown < 500000) return;
            shown = now;
            if (state.files.size) item.done = progress();
            item.total = state.total || item.total;
            item.phase = state.phase;
            item.stalled = ['start', 'files'].includes(state.phase) && now - moved > STALL_US;
            samples.push([now, state.done - state.had]);
            while (samples.length > 1 && now - samples[0][0] >= 8e6) samples.shift();
            const [t0, d0] = samples[0];
            item.speed = now - t0 > 1e6 ? Math.max(0, (state.done - state.had - d0) / ((now - t0) / 1e6)) : 0;
            if (!stop.stopped) this.onProgress(item);
        };
        // A later file or a lost partial download can increase the space needed.
        // Check the largest increase while the previous disk query finishes.
        const checkSpace = async () => {
            while (needed && !stop.stopped) {
                const amount = needed;
                needed = 0;
                noSpace = await this._space(amount);
                if (noSpace) stop.stop();
            }
            checking = null;
        };
        const accept = (text) => {
            if (!pullLine(state, text)) return false;
            if (state.files.size) {
                // Saved bytes that no reported file has claimed. New bytes are not among them.
                const kept = Math.max(0, Math.min(saved - state.had, state.expected - state.filesTotal));
                const left = state.total - state.done - kept;
                if (left > remaining) needed = Math.max(needed, left);
                remaining = left;
            }
            return true;
        };
        const take = (chunk) => {
            const before = state.done;
            let from = 0;
            // Finish any line carried over from the previous chunk first.
            if (length > 0) {
                const at = chunk.indexOf(10);
                if (at < 0) {
                    length += chunk.length;
                    if (length > MAX_LINE) {
                        broken = true;
                        return false;
                    }
                    line.push(chunk.slice());
                    return true;
                }
                length += at;
                if (length > MAX_LINE) {
                    broken = true;
                    return false;
                }
                line.push(chunk.subarray(0, at));
                const whole = concatBytes(line, length);
                line = [];
                length = 0;
                from = at + 1;
                if (whole.length && !accept(DECODER.decode(whole))) broken = true;
                if (state.error || broken) return false;
            }
            // Fast path: decode all complete lines in this chunk with one FFI call.
            const lastNl = chunk.lastIndexOf(10);
            if (lastNl >= from) {
                // Ensure no single line inside the slice exceeds MAX_LINE.
                if (lastNl - from > MAX_LINE) {
                    for (let at = chunk.indexOf(10, from); at >= 0; at = chunk.indexOf(10, from)) {
                        if (at - from > MAX_LINE) {
                            broken = true;
                            return false;
                        }
                        if (at > from && !accept(DECODER.decode(chunk.subarray(from, at)))) broken = true;
                        from = at + 1;
                        if (state.error || broken) return false;
                    }
                } else {
                    const block = DECODER.decode(chunk.subarray(from, lastNl));
                    let pos = 0;
                    while (pos <= block.length) {
                        const nl = block.indexOf('\n', pos);
                        const endAt = nl < 0 ? block.length : nl;
                        if (endAt > pos && !accept(block.slice(pos, endAt))) broken = true;
                        if (state.error || broken) return false;
                        if (nl < 0) break;
                        pos = nl + 1;
                    }
                    from = lastNl + 1;
                }
            }
            const rem = chunk.length - from;
            if (rem > 0) {
                if (rem > MAX_LINE) {
                    broken = true;
                    return false;
                }
                // Copy only the small tail so the 32 KB chunk buffer is freed immediately.
                line.push(chunk.slice(from));
                length = rem;
            }
            if (state.done !== before) moved = GLib.get_monotonic_time();
            if (needed && !checking) checking = checkSpace();
            show();
            return true;
        };

        // A server that stops talking sends no lines, so a slow timer notices.
        const timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 5, () => {
            show(true);
            return GLib.SOURCE_CONTINUE;
        });
        const { connected, ok, status } = await localHttp(origin, '/api/pull',
            { method: 'POST', body: { model: item.name }, onData: take, stop });
        GLib.source_remove(timer);
        // A last line can come without its newline.
        if (!state.error && !broken && length && !stop.stopped) {
            broken = !accept(DECODER.decode(concatBytes(line, length)));
            if (needed && !checking) checking = checkSpace();
        }
        if (checking) await checking;
        if (state.files.size) {
            item.done = progress();
            item.total = state.total;
        }
        item.speed = 0;
        if (noSpace) return noSpace;
        if (state.error) return pullError(state.error);
        if (broken) return 'Ollama sent an answer Workspace does not understand. Try again.';
        if (stop.stopped) return '';
        if (ok && status === 200 && state.success) return '';
        return !connected ? DOWN
            : 'Ollama stopped during the download. Start it, then continue.';
    }
}

// The Core has verified the system service owns memory. Never take its
// address or a model name from an app, a window title or the shell config.
export async function unload(origin = 'http://127.0.0.1:11434') {
    const end = GLib.get_monotonic_time() + 5000000;
    const list = await api(origin, '/api/ps', { timeoutMs: 2000 });
    if (list.status !== 200) return false;
    let models;
    try { models = JSON.parse(list.body).models; } catch { return false; }
    if (!Array.isArray(models) || models.length > 32) return false;
    for (const entry of models) {
        const model = entry?.name ?? entry?.model;
        const timeoutMs = Math.floor((end - GLib.get_monotonic_time()) / 1000);
        if (typeof model !== 'string' || !model || model.length > 256 || timeoutMs <= 0) return false;
        const response = await api(origin, '/api/generate', {
            method: 'POST', body: { model, keep_alive: 0, stream: false }, timeoutMs,
        });
        if (response.status !== 200) return false;
    }
    return true;
}
