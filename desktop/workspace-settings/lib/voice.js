// Keep these checks in sync with voice-protocol/src/config.rs.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { ROOT, activeConfig, mutateConfig, readFile, runCmd } from './widgets.js';

import { fit } from './models.js';
export const keys = ['F6', 'F7', 'F8', 'F9', 'F10'];
export const packs = ['moonshine-small', 'moonshine-tiny', 'parakeet'];
/** Minutes without a request before a conversation ends. */
export const quiet = [1, 2, 5, 10, 30];
export const formats = ['text', 'tools', 'bufferedTools'];
export const defaults = Object.freeze({
    microphone: null, enabled: false, key: 'F8', speech: 'moonshine-small', language: 'en', source: 'local',
    profileId: null, chatgptModel: '',
    baseUrl: 'http://127.0.0.1:11434/v1', model: '', format: 'text', warmSeconds: 0,
    quietMinutes: 5,
});

/** Who gets the words when this kind of model answers. Null is this computer. */
const receivers = Object.freeze({ local: null, chatgpt: 'OpenAI', claude: 'Anthropic' });

function localUrl(url) {
    if (typeof url !== 'string') return false;
    const match = /^http:\/\/(?:(\d+\.\d+\.\d+\.\d+)|\[([a-fA-F0-9:.]+)\]):(\d{1,5})\/v1$/.exec(url);
    if (!match || Number(match[3]) < 1 || Number(match[3]) > 65535) return false;
    const ip = Gio.InetAddress.new_from_string(match[1] || match[2]);
    return !!ip && ip.get_is_loopback() && (ip.get_family() === Gio.SocketFamily.IPV4) === !!match[1];
}

function deviceText(value, limit) {
    return typeof value === 'string' && value.length <= limit && /\P{White_Space}/u.test(value)
        && !/[\p{Cc}\p{Cs}\u061c\u200e\u200f\u2028-\u202e\u2066-\u2069]/u.test(value)
        && new TextEncoder().encode(value).length <= limit;
}

function validMicrophone(v) {
    return object(v) && Object.keys(v).length === 2 && deviceText(v.name, 256)
        && !v.name.startsWith('monitor.') && !v.name.endsWith('.monitor')
        && deviceText(v.description, 128);
}

const valid = {
    microphone: v => v === null || validMicrophone(v),
    enabled: v => typeof v === 'boolean',
    key: v => keys.includes(v),
    speech: v => packs.includes(v),
    language: v => v === 'en',
    source: v => ['local', 'chatgpt', 'claude'].includes(v),
    profileId: v => v === null || (typeof v === 'string' && /^[a-f0-9]{32}$/.test(v)),
    chatgptModel: v => valid.model(v),
    baseUrl: localUrl,
    model: v => typeof v === 'string' && /^[a-zA-Z0-9._:/-]{0,128}$/.test(v),
    format: v => formats.includes(v),
    warmSeconds: v => Number.isInteger(v) && v >= 0 && v <= 60,
    quietMinutes: v => Number.isInteger(v) && v >= 1 && v <= 60,
};
const object = value => value !== null && typeof value === 'object' && !Array.isArray(value);

/** Older versions of Workspace read past this part of the file. */
function readClaude(doc) {
    const own = object(doc.agent) && object(doc.agent.claude) ? doc.agent.claude : {};
    const model = v => valid.model(v) && v ? v : null;
    return { answers: model(own.answersModel), screen: model(own.screenModel), screenTasks: own.screenTasks === true };
}

export function readVoice(doc = activeConfig(), previous = null) {
    const old = previous || defaults;
    if (!object(doc) || ('voice' in doc && !object(doc.voice))) return { config: old, claude: readClaude({}), valid: false };
    const fields = doc.voice || {};
    const config = { ...defaults };
    let ok = true;
    for (const [k, value] of Object.entries(fields)) {
        // An older Workspace wrote this. A tap does its job now.
        if (k === 'keepListening') continue;
        if (!Object.hasOwn(valid, k)) ok = false;
        else if (valid[k](value)) config[k] = value;
        else {
            ok = false;
            config[k] = old[k];
        }
    }
    if (config.source === 'chatgpt' && (!config.profileId || !config.chatgptModel)) {
        ok = false;
        for (const k of ['source', 'profileId', 'chatgptModel']) config[k] = old[k];
    }
    const claude = readClaude(doc);
    if (config.source === 'claude' && !claude.answers) {
        ok = false;
        config.source = old.source;
    }
    if (config.source === 'local' && config.enabled && !config.model) {
        ok = false;
        if ('model' in fields) config.model = old.model;
        config.enabled = old.enabled && !!config.model;
    }
    const localOnly = doc.agent?.localOnly === true;
    if (localOnly ? config.source !== 'local' : claude.screenTasks && !claude.screen) ok = false;
    // Beside `voice`, because older versions refuse a field in there that they
    // do not know. Anything else is the careful rule.
    return { valid: ok, config, claude, localOnly, everything: doc.voiceAnswers === 'everything' };
}

/** While Voice stays on, answer every sentence or only those for Workspace. */
export function saveAnswers(everything) {
    return mutateConfig(doc => {
        if (everything) doc.voiceAnswers = 'everything';
        else delete doc.voiceAnswers;
        return true;
    });
}

/** The line below that choice. It has to be true for the model that answers. */
export function roomTalk({ config, everything }) {
    if (!everything)
        return 'Voice drops other talk in the room on this computer. It answers a sentence that starts with "Workspace", what you say right after the key or a click, and what you say in the 30 seconds after an answer. If somebody else talks then, Voice can take that for a request.';
    const receiver = receivers[config.source];
    const all = 'What anyone says in the room while Voice is on goes to';
    if (receiver) return `${all} ${receiver}.`;
    return config.baseUrl === defaults.baseUrl ? `${all} the model on this computer and stays here.`
        : `${all} your own model server, which can forward it.`;
}

export function helperPath() {
    const path = GLib.getenv('WORKSPACE_VOICE_BIN') ?? GLib.build_filenamev([ROOT, 'workspace-voice']);
    return GLib.path_is_absolute(path) && GLib.file_test(path, GLib.FileTest.IS_REGULAR)
        && GLib.file_test(path, GLib.FileTest.IS_EXECUTABLE) ? path : null;
}

function assets(id) {
    // Read every time: an update can replace the manifest while Settings is open.
    const manifest = JSON.parse(readFile(`${ROOT}/config/voice-packs.json`));
    const model = [...manifest.packs[id]];
    if (manifest.preview?.[id]) model.push(...manifest.packs[manifest.preview[id]]);
    const files = [...manifest.shared.map(a => ({ ...a, path: a.name })),
        ...model.map(a => ({ ...a, path: `${id}/${a.name}` }))];
    if (!files.length || files.some(a => !/^[\w.-]+$/.test(a.name) || a.name.startsWith('.')))
        throw new Error('Invalid pack');
    return files;
}

export const packMegabytes = id => {
    try { return Math.round(assets(id).reduce((sum, a) => sum + (a.wheel?.bytes ?? a.bytes), 0) / 1e6); } catch { return 0; }
};

// The models that did best in our voice test, best first. The large one is
// only worth it when it fits in the graphics memory.
const LARGE = 'granite4.1:8b', SMALL = 'granite4.1:3b';
export const recommended = machine => fit(5347933017, machine) === 'fast' ? [LARGE, SMALL] : [SMALL];

// Parse Ollama's /api/tags, or /v1/models from other servers. `tools` and
// `pictures` are null when the server does not say. Cloud models are left out
// because they would send the transcript to another computer.
export function parseModels(text, includeUnsupported = false) {
    let doc;
    try { doc = JSON.parse(text); } catch { return null; }
    const list = Array.isArray(doc?.models) ? doc.models : Array.isArray(doc?.data) ? doc.data : null;
    if (!list) return null;
    const models = new Map();
    for (const item of list.slice(0, 2000)) {
        const name = item?.name ?? item?.id;
        if (typeof name !== 'string' || !name || !valid.model(name)) continue;
        if (item.remote_host || item.remote_model || /[:-]cloud$/.test(name)) continue;
        const can = Array.isArray(item.capabilities) ? item.capabilities : null;
        if (can && !can.includes('completion') && !includeUnsupported) continue;
        models.set(name, { name, size: Number.isFinite(item.size) && item.size > 0 && item.size < 1e14 ? item.size : 0,
            capabilities: can, tools: can ? can.includes('tools') : null, pictures: can ? can.includes('vision') : null });
    }
    const rank = m => [LARGE, SMALL].includes(m.name) ? 0 : m.tools ? 1 : 2;
    return [...models.values()].sort((a, b) => rank(a) - rank(b) || (a.name < b.name ? -1 : 1));
}

// Ask the local server which models it has. Null means it did not answer.
export async function listModels(baseUrl, cancel = null, includeUnsupported = false) {
    if (!localUrl(baseUrl)) return null;
    const run = cancel ? (await import('./ai-tools.js')).runProbe : runCmd;
    const origin = baseUrl.slice(0, -'/v1'.length);
    for (const url of [`${origin}/api/tags`, `${baseUrl}/models`]) {
        // -q comes first so a ~/.curlrc cannot add a proxy or follow redirects.
        if (cancel?.is_cancelled()) return null;
        const res = await run(['curl', '-q', '-fsS', '-g', '--noproxy', '*', '--proto', '=http',
            '--max-time', '4', '--max-filesize', '2097152', url], { timeoutMs: 6000, limit: 2097152, cancel });
        const models = res.ok ? parseModels(res.stdout, includeUnsupported) : null;
        if (models) return models;
    }
    return null;
}

/** The model that "Best for this PC" uses now. Voice answers with another one while it may use a screen. */
export async function bestLiveModel(baseUrl, cancel) {
    if (baseUrl !== defaults.baseUrl) return undefined;
    const helper = helperPath();
    if (!helper) return null;
    const { runProbe } = await import('./ai-tools.js');
    const result = await runProbe([helper, '--best-live-model'], { limit: 256, timeoutMs: 5000, cancel });
    const names = (result.stdout ?? '').split('\n');
    const name = names[activeConfig()?.agent?.live?.enabled === true ? 1 : 0];
    return result.ok && name && valid.model(name) ? name : null;
}

const directory = () => `${GLib.get_user_data_dir()}/workspace/voice`;

// The page checks the file list only. The helper verifies every digest
// before loading even if these files change after Settings closes.
export function installed(id) {
    try {
        return !!helperPath() && packs.includes(id) && assets(id).every(a => {
            const file = Gio.File.new_for_path(`${directory()}/${a.path}`);
            const info = file.query_info('standard::size,standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
            return info.get_file_type() === Gio.FileType.REGULAR && info.get_size() === a.bytes;
        });
    } catch { return false; }
}

/** `claude` in the patch has the models and the switch, which older versions skip. */
export function saveVoice(patch, available = installed) {
    return mutateConfig(doc => {
        if (patch === null) {
            delete doc.voice;
            delete doc.voiceAnswers;
            if (object(doc.agent)) delete doc.agent.claude;
            return true;
        }
        const before = readVoice(doc);
        const { claude, ...fields } = patch;
        // Somebody who starts with Voice today starts without its memory.
        if (fields.enabled && !doc.labs && doc.voice?.enabled !== true) doc.labs = { voice: true };
        const voice = { ...doc.voice, ...fields };
        const agent = claude ? { ...doc.agent, claude: { ...doc.agent?.claude, ...claude } } : doc.agent;
        // Another model may not support tools. Callers that know pass a format.
        if (!('format' in patch) && ['baseUrl', 'model'].some(k => k in patch && patch[k] !== before.config[k]))
            voice.format = 'text';
        const next = readVoice({ voice, agent });
        if (!next.valid || (next.config.enabled && !available(next.config.speech))) return false;
        doc.voice = voice;
        if (claude) doc.agent = agent;
        return true;
    });
}

// Pass only the destination, never the microphone, other settings or user text.
export function tryModel({ source, model, baseUrl, format, profileId, chatgptModel, claude }, cancel) {
    const current = readVoice();
    const binary = helperPath();
    if (!binary || !current.valid || source !== current.config.source ||
        (source === 'chatgpt' && (profileId !== current.config.profileId || chatgptModel !== current.config.chatgptModel)) ||
        (source === 'claude' && claude?.answers !== current.claude.answers))
        return Promise.resolve({ error: 'invalidConfig' });
    const launcher = new Gio.SubprocessLauncher({
        flags: Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE,
    });
    launcher.set_environ([]);
    for (const key of ['HOME', 'XDG_DATA_HOME', 'XDG_RUNTIME_DIR', 'DBUS_SESSION_BUS_ADDRESS']) {
        const value = GLib.getenv(key);
        if (value) launcher.setenv(key, value, true);
    }
    const proc = launcher.spawnv([binary, '--try-model']);
    const voice = source === 'local' ? { source, model, baseUrl, format }
        : source === 'claude' ? { source, format } : { source, profileId, chatgptModel, format };
    const agent = { localOnly: current.localOnly };
    if (source === 'claude') agent.claude = { answersModel: claude.answers };
    const input = JSON.stringify({ voice, agent });
    return new Promise(resolve => {
        proc.communicate_utf8_async(input, cancel, (p, result) => {
            try {
                const [, output] = p.communicate_utf8_finish(result);
                resolve(JSON.parse(output));
            } catch {
                if (cancel.is_cancelled()) p.force_exit();
                resolve({ error: 'internal' });
            }
        });
    });
}

function runPack(id, action, cancel, dataHome, source) {
    const helper = helperPath();
    if (!helper || !packs.includes(id)) return Promise.resolve(false);
    const launcher = new Gio.SubprocessLauncher({
        flags: Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE,
    });
    if (dataHome) launcher.setenv('XDG_DATA_HOME', dataHome, true);
    const proc = launcher.spawnv(source ? [helper, action, id, source] : [helper, action, id]);
    return new Promise(resolve => {
        // The downloader times out stalled reads. A slow connection can take hours.
        const timeout = action === '--pack-download' ? 0 : GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 600, () => {
            proc.force_exit();
            return GLib.SOURCE_REMOVE;
        });
        proc.communicate_utf8_async(null, cancel, (p, result) => {
            if (timeout && GLib.MainContext.default().find_source_by_id(timeout)) GLib.source_remove(timeout);
            try {
                const [, output] = p.communicate_utf8_finish(result);
                const status = JSON.parse(output.trim());
                resolve(p.get_successful() && status.id === id && status.status === 'ready' && status.ok === true);
            } catch {
                if (cancel.is_cancelled()) p.force_exit();
                resolve(false);
            }
        });
    });
}

function fileOperation(file, operation, ...args) {
    return new Promise((resolve, reject) => {
        file[`${operation}_async`](...args, (source, result) => {
            try { resolve(source[`${operation}_finish`](result)); } catch (error) { reject(error); }
        });
    });
}

export async function installPack(id, folder, cancel) {
    if (!packs.includes(id) || cancel.is_cancelled()) return false;
    if (!folder) return runPack(id, '--pack-download', cancel);
    // Import a local copy of the voice folder. Verify a private staging
    // copy so a bad selection leaves an installed pack alone.
    if (!folder.is_native()) return false;
    GLib.mkdir_with_parents(directory(), 0o700);
    const temp = `${directory()}/.import-${GLib.uuid_string_random()}`;
    Gio.File.new_for_path(temp).make_directory(null);
    const root = `${temp}/workspace/voice`;
    const files = [];
    try {
        GLib.mkdir_with_parents(`${root}/${id}`, 0o700);
        for (const asset of assets(id)) {
            files.push([Gio.File.new_for_path(`${root}/${asset.path}`), asset.path]);
        }
        if (!await runPack(id, '--pack-import', cancel, temp, folder.get_path())) return false;
        GLib.mkdir_with_parents(`${directory()}/${id}`, 0o700);
        for (const [file, name] of files) {
            const dest = Gio.File.new_for_path(`${directory()}/${name}`);
            await fileOperation(file, 'move', dest, Gio.FileCopyFlags.OVERWRITE | Gio.FileCopyFlags.NOFOLLOW_SYMLINKS,
                GLib.PRIORITY_DEFAULT, cancel, null);
        }
        return true;
    } finally {
        for (const [file] of files) GLib.unlink(file.get_path());
        for (const dir of [`${root}/${id}`, root, `${temp}/workspace`, temp]) GLib.rmdir(dir);
    }
}

// wpctl status gives Sound temporary IDs. Voice needs the same node names,
// descriptions and monitor filter that the helper will use at capture time.
export function microphoneChoices(snapshot, saved) {
    if (!snapshot || snapshot.failed) {
        const hint = snapshot ? 'Could not read the microphone list.' : 'Looking for microphones...';
        return { devices: [], labels: [saved?.description ?? 'Same as system'], selected: 0, hint, disabled: true };
    }
    // The helper refuses a name that two inputs share.
    const devices = snapshot.sources.filter(validMicrophone)
        .filter((d, _i, all) => all.filter(other => other.name === d.name).length === 1)
        .sort((a, b) => a.description.localeCompare(b.description) || a.name.localeCompare(b.name));
    const system = devices.find(d => d.name === snapshot.default);
    const labels = [system ? `Same as system (${system.description})` : 'Same as system'];
    for (const d of devices) {
        const duplicate = devices.some(other => other !== d && other.description === d.description);
        labels.push(duplicate ? `${d.description} (${d.name})` : d.description);
    }
    let selected = 0;
    let hint = '';
    if (saved) {
        const matches = devices.filter(d => d.name === saved.name);
        if (matches.length === 1) selected = devices.indexOf(matches[0]) + 1;
        else {
            selected = labels.length;
            labels.push(`${saved.description} (unavailable)`);
            const renamed = !matches.length && devices.filter(d => d.description === saved.description).length === 1;
            hint = renamed ? 'Your microphone may have a new name. Choose it again.'
                : 'Connect this microphone or choose another.';
        }
    } else if (system && devices.length > 1) {
        hint = `The system input is ${system.description}. Choose another microphone if needed.`;
    } else if (!system) {
        hint = devices.length ? "Voice can't use the system input. Choose a microphone here."
            : 'Connect a microphone to use voice.';
    }
    return { devices, labels, selected, hint };
}

export function watchMicrophones(update) {
    let stop;
    let timer = 0;
    function start(retry) {
        function failed() {
            stop?.();
            stop = null;
            update({ failed: true });
            if (retry) timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1000, () => {
                timer = 0;
                start(false);
                return GLib.SOURCE_REMOVE;
            });
        }
        stop = watchOnce(update, failed);
        if (!stop) failed();
    }
    start(true);
    return () => {
        if (timer) GLib.source_remove(timer);
        stop?.();
    };
}

function watchOnce(update, failed) {
    const helper = helperPath();
    if (!helper) return null;
    let proc;
    try {
        proc = Gio.Subprocess.new([helper, '--watch-microphones'],
            Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE);
    } catch { return null; }
    const cancel = new Gio.Cancellable();
    const input = new Gio.DataInputStream({ base_stream: proc.get_stdout_pipe() });
    function read() {
        input.read_line_async(GLib.PRIORITY_DEFAULT, cancel, (_stream, result) => {
            if (cancel.is_cancelled()) return;
            let snapshot;
            try {
                const [line] = input.read_line_finish_utf8(result);
                snapshot = JSON.parse(line);
                if (!Array.isArray(snapshot?.sources)) throw new Error();
            } catch {
                failed();
                return;
            }
            update(snapshot);
            read();
        });
    }
    read();
    return () => {
        cancel.cancel();
        proc.force_exit();
    };
}
