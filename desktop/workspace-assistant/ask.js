// One request per confirmation. The caller owns the attachment and removes
// it as soon as the promise settles.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { settings, needsApp, writeAll } from './magic-agent.js';
import { handOffUri, programDirs } from './registry.js';
import { website } from './destinations.js';
import { validModel } from './config.js';

const MAX_IMAGE = 12 * 1024 * 1024;
const MAX_RESPONSE = 1024 * 1024;
const encoder = new TextEncoder();
const failed = error => ({ ok: false, text: '', error });
const success = text => ({ ok: true, text, error: '' });

function blocked(agent) {
    return settings().localOnly && (agent.kind !== 'local' || agent.sendsAway !== false);
}

function permitted(agent, picture, prompt) {
    if (!agent?.installed || blocked(agent))
        return 'Choose an available assistant in AI assistants.';
    if (!prompt?.trim() || encoder.encode(prompt).length > 32768) return 'Enter a shorter question.';
    if (picture && !agent.pictures) return 'This assistant cannot see pictures.';
    if (picture) {
        const info = Gio.File.new_for_path(picture).query_info('standard::size,standard::type',
            Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_size() > MAX_IMAGE)
            return 'Choose a smaller area.';
    }
    return '';
}

export function privateFolder() {
    const sheet = GLib.getenv('WORKSPACE_MAGIC_DIR');
    const dir = GLib.build_filenamev([sheet ? sheet + '/requests' : GLib.get_user_runtime_dir(),
        'magic-' + GLib.uuid_string_random()]);
    if (GLib.mkdir_with_parents(dir, 0o700) !== 0) throw Error('Private folder unavailable');
    return dir;
}

function remove(file) {
    const flags = Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS;
    if (file.query_file_type(flags, null) === Gio.FileType.DIRECTORY) {
        const files = file.enumerate_children('standard::name', flags, null);
        try {
            for (let f; (f = files.next_file(null));) remove(file.get_child(f.get_name()));
        } finally { files.close(null); }
    }
    file.delete(null);
}

function read(stream, cancel) {
    return new Promise((resolve, reject) => {
        stream.read_bytes_async(16384, 0, cancel, (s, res) => {
            try { resolve(s.read_bytes_finish(res).toArray()); } catch (e) { reject(e); }
        });
    });
}

// Split on bytes so that a multibyte character split across reads survives.
async function lines(stream, cancel, emit) {
    const decoder = new TextDecoder('utf-8', { fatal: true });
    const data = new Uint8Array(MAX_RESPONSE);
    let used = 0, start = 0;
    for (;;) {
        const bytes = await read(stream, cancel);
        if (!bytes.length) break;
        if (used + bytes.length > data.length) throw Error('Answer too long');
        data.set(bytes, used);
        for (const byte of bytes) {
            used++;
            if (byte !== 10) continue;
            emit(decoder.decode(data.subarray(start, used)));
            start = used;
        }
    }
    if (used > start) emit(decoder.decode(data.subarray(start, used)));
}

async function local({ model, prompt, picture }, cancel, emit) {
    if (!validModel(model) || !model || /cloud/i.test(model)) throw Error('Choose a local model');
    const Soup = (await import('gi://Soup?version=3.0')).default;
    const session = new Soup.Session({ timeout: 90, proxy_resolver: Gio.SimpleProxyResolver.new(null, []) });
    async function post(api, data) {
        const msg = Soup.Message.new('POST', 'http://127.0.0.1:11434/api/' + api);
        msg.add_flags(Soup.MessageFlags.NO_REDIRECT);
        msg.set_request_body_from_bytes('application/json', new GLib.Bytes(encoder.encode(JSON.stringify(data))));
        const input = await new Promise((resolve, reject) => {
            session.send_async(msg, 0, cancel, (s, res) => {
                try { resolve(s.send_finish(res)); } catch (e) { reject(e); }
            });
        });
        if (msg.get_status() !== 200) throw Error('Ollama error');
        return input;
    }
    try {
        // Ollama can route a locally named alias to a cloud model.
        let raw = '';
        await lines(await post('show', { model }), cancel, part => { raw += part; });
        const info = JSON.parse(raw);
        if (info.remote_model || info.remote_host || !info.details || (picture && !info.capabilities?.includes('vision')))
            throw Error('Local model unavailable');
        const message = { role: 'user', content: prompt };
        if (picture) message.images = [GLib.base64_encode(GLib.file_get_contents(picture)[1])];
        const stream = await post('chat', { model, messages: [message], stream: true, think: false,
            keep_alive: 0, options: { num_predict: 1024 } });
        let done = false;
        await lines(stream, cancel, line => {
            const item = JSON.parse(line);
            if (item.error || done) throw Error('Invalid response');
            if (item.message?.content) emit(item.message.content);
            done = item.done === true;
        });
        if (!done) throw Error('Incomplete response');
    } finally { session.abort(); }
}

// Keep the prompt off the process command line, including for image input.
function command({ agent, prompt, picture }, launcher, dir) {
    // Core owns the sheet's process group. Standalone callers need their own.
    const core = GLib.getenv('WORKSPACE_MAGIC_CORE');
    const argv = core ? [core, '--magic-request', agent.path] : ['/usr/bin/setsid', agent.path];
    const image = picture ? ['--image', picture] : [];
    switch (agent.id) {
    case 'claude-code': {
        argv.push('-p', '--safe-mode', '--restricted', '--tools', '', '--strict-mcp-config',
            '--no-session-persistence', '--input-format', 'stream-json', '--output-format', 'stream-json',
            '--verbose', '--include-partial-messages');
        const content = [{ type: 'text', text: prompt }];
        if (picture) content.push({ type: 'image', source: { type: 'base64', media_type: 'image/png',
            data: GLib.base64_encode(GLib.file_get_contents(picture)[1]) } });
        return { argv, input: JSON.stringify({ type: 'user', message: { role: 'user', content } }) + '\n',
            parse(line) {
                const event = JSON.parse(line);
                if (event.is_error) throw Error('Request failed');
                return event.type === 'stream_event' && event.event?.delta?.type === 'text_delta'
                    ? event.event.delta.text : '';
            } };
    }
    case 'codex':
        argv.push('exec', ...image, '--ignore-user-config', '--ignore-rules', '--ephemeral', '--skip-git-repo-check',
            '--sandbox', 'read-only', '--color', 'never', '-c', 'approval_policy="never"',
            '-c', 'project_doc_max_bytes=0', '-c', 'web_search="disabled"', '-c', 'mcp_servers={}',
            '-c', 'skills.include_instructions=false');
        for (const key of ['shell_tool', 'unified_exec', 'view_image', 'image_generation', 'multi_agent',
            'multi_agent_v2', 'plugins', 'hooks', 'js_repl', 'apps', 'memory_tool']) argv.push('-c', 'features.' + key + '=false');
        argv.push('-');
        return { argv, input: prompt };
    case 'opencode':
        launcher.setenv('XDG_CONFIG_HOME', dir, true);
        launcher.setenv('XDG_DATA_HOME', dir + '/data', true);
        launcher.setenv('OPENCODE_DISABLE_PROJECT_CONFIG', '1', true);
        launcher.setenv('OPENCODE_DISABLE_CLAUDE_CODE', '1', true);
        launcher.setenv('OPENCODE_DISABLE_AUTOUPDATE', '1', true);
        launcher.setenv('OPENCODE_CONFIG_CONTENT', JSON.stringify({
            permissions: [{ action: '*', resource: '*', effect: 'deny' }], mcp: {}, plugin: [],
        }), true);
        argv.push('run', '--standalone', '--archived', '--format', 'json');
        if (picture) argv.push('--file', picture);
        return { argv, input: prompt, parse(line) {
            const item = JSON.parse(line);
            if (item.type === 'error') throw Error('Request failed');
            return item.type === 'text' ? item.part?.text : '';
        } };
    default:
        return null;
    }
}

async function cli(options, cancel, emit) {
    // Before GLib 2.80 this function was in GLib.
    const setNonblocking = await import('gi://GLibUnix').then(m => m.default.set_fd_nonblocking)
        .catch(() => GLib.unix_set_fd_nonblocking);
    const dir = privateFolder();
    const flags = Gio.SubprocessFlags;
    const launcher = new Gio.SubprocessLauncher({ flags: flags.STDIN_PIPE | flags.STDOUT_PIPE | flags.STDERR_SILENCE });
    launcher.set_cwd(dir);
    // An assistant from npm starts with `env node`, and that can be in a
    // folder of nvm or fnm that only a terminal has in its PATH.
    launcher.setenv('PATH', [...new Set([GLib.path_get_dirname(options.agent.path),
        ...(GLib.getenv('PATH') ?? '').split(':').filter(d => d.startsWith('/')), ...programDirs()])].join(':'), true);
    for (const key of ['LD_PRELOAD', 'OPENCODE_CONFIG', 'OPENCODE_CONFIG_DIR', 'OPENCODE_DB', 'WAYLAND_DISPLAY', 'DISPLAY',
        'DBUS_SESSION_BUS_ADDRESS', 'CORE_WAYLAND_DISPLAY', 'WORKSPACE_CONFIG',
        'GSK_RENDERER', 'GDK_DISABLE', 'GJS_DISABLE_JIT', 'WORKSPACE_MAGIC_DIR', 'WORKSPACE_MAGIC_CORE']) launcher.unsetenv(key);
    try {
        const spec = command(options, launcher, dir);
        if (!spec || cancel.is_cancelled()) throw Error('Unavailable');
        const child = launcher.spawnv(spec.argv);
        const pid = child.get_identifier();
        const stop = () => {
            if (child.get_identifier() !== pid || !/^[1-9]\d+$/.test(pid)) return;
            if (GLib.getenv('WORKSPACE_MAGIC_CORE')) {
                child.send_signal(15);
                return;
            }
            Gio.Subprocess.new(['/usr/bin/kill', '-KILL', '--', '-' + pid], flags.STDERR_SILENCE);
            child.force_exit();
        };
        const handler = cancel.connect(stop);
        try {
            const output = lines(child.get_stdout_pipe(), cancel, line => {
                const text = spec.parse ? spec.parse(line) : line;
                if (text) emit(text);
            });
            // A picture does not fit in the pipe. Without this the sheet would stand
            // still until the assistant has read it.
            const stdin = child.get_stdin_pipe();
            setNonblocking(stdin.fd, true);
            const written = writeAll(stdin, encoder.encode(spec.input), cancel).then(() => stdin.close(null));
            const exited = new Promise((resolve, reject) => {
                child.wait_check_async(cancel, (p, res) => {
                    try { resolve(p.wait_check_finish(res)); } catch (e) { reject(e); }
                });
            });
            await Promise.all([output, written, exited]);
        } catch (e) {
            stop();
            await new Promise(resolve => child.wait_async(null, resolve));
            throw e;
        } finally { cancel.disconnect(handler); }
    } finally {
        // OpenCode writes the question and the picture into its own files here.
        try { remove(Gio.File.new_for_path(dir)); } catch (e) { logError(e, 'workspace-assistant: could not delete a request'); }
    }
}

export async function ask(options) {
    const { agent, prompt, picture, onText, cancel = new Gio.Cancellable() } = options;
    let timer, text = '';
    try {
        const error = permitted(agent, picture, prompt);
        if (error || cancel.is_cancelled()) return failed(error || 'Cancelled.');
        if (needsApp(agent)) return await handOff(options);
        timer = GLib.timeout_add_seconds(0, 90, () => { timer = 0; cancel.cancel(); return GLib.SOURCE_REMOVE; });
        function emit(chunk) {
            if (typeof chunk !== 'string' || text.length + chunk.length > 65536) throw Error('Invalid answer');
            chunk = chunk.replaceAll('\0', '');
            if (!cancel.is_cancelled()) { text += chunk; onText?.(chunk); }
        }
        if (agent.kind === 'local') await local(options, cancel, emit);
        else if (agent.kind === 'cli') await cli(options, cancel, emit);
        if (!text.trim() || cancel.is_cancelled()) throw Error('No answer');
        return success(text);
    } catch {
        return failed(cancel.is_cancelled() ? 'Request cancelled or timed out.'
            : 'Could not get an answer. Check the assistant and its picture support in AI assistants.');
    } finally {
        if (timer) GLib.source_remove(timer);
    }
}

// A launched app must survive the end of the sheet's process group.
export async function launch(kind, path, name = '') {
    const script = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]) + '/launch.js';
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.NONE });
    for (const key of ['LD_PRELOAD', 'GSK_RENDERER', 'GDK_DISABLE', 'GJS_DISABLE_JIT', 'WORKSPACE_MAGIC_DIR', 'WORKSPACE_MAGIC_CORE'])
        launcher.unsetenv(key);
    const child = launcher.spawnv(['/usr/bin/setsid', 'gjs', '-m', script, kind, path, name]);
    return new Promise((resolve, reject) => {
        child.wait_check_async(null, (p, res) => {
            try { resolve(p.wait_check_finish(res)); } catch (e) { reject(e); }
        });
    });
}

export async function handOff({ agent, prompt, picture, answer, copy, cancel = new Gio.Cancellable() }) {
    try {
        const error = permitted(agent, picture, prompt);
        if (error) return failed(error);
        if (answer !== undefined) {
            if (typeof answer !== 'string' || answer.length > 65536) return failed('The answer is too long.');
            prompt += '\n\n' + answer;
        }
        if (cancel.is_cancelled()) return failed('Cancelled.');
        if (agent.kind === 'web' && !website(agent.name, agent.path)) return failed('Enter an HTTPS address.');
        const uri = handOffUri(agent, prompt);
        const png = picture ? GLib.file_get_contents(picture)[1] : undefined;
        async function clipboard(text) {
            let handler;
            const stopped = new Promise((_, reject) => { handler = cancel.connect(() => reject(Error('Cancelled'))); });
            let timer = GLib.timeout_add(0, 5000, () => { timer = 0; cancel.cancel(); return GLib.SOURCE_REMOVE; });
            try { await Promise.race([copy(text, png), stopped]); }
            finally {
                cancel.disconnect(handler);
                if (timer) GLib.source_remove(timer);
            }
        }
        if (uri) {
            if (picture) await clipboard('');
            if (cancel.is_cancelled() || blocked(agent)) return failed('Cancelled.');
            try {
                if (agent.kind === 'web') {
                    if (!uri.startsWith(agent.path + '?')) throw Error('Invalid link');
                    await launch('web', uri);
                } else await launch('link', agent.handOff.handler, uri);
                return success(picture ? 'Press Ctrl+V to add the picture.' : 'Draft opened.');
            } catch {
                if (cancel.is_cancelled() || blocked(agent)) return failed('Cancelled.');
            }
        }
        await clipboard(prompt);
        if (cancel.is_cancelled() || blocked(agent)) return failed('Cancelled.');
        await launch(agent.kind, agent.path, agent.name);
        return success('Paste the question into ' + agent.name + '.');
    } catch { return failed('Could not copy the question or open the assistant.'); }
}
