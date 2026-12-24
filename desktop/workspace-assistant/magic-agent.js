import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { agentConfig } from './config.js';
import { resolveConfigPath } from '../workspace-theme/config-path.js';

export function readConfig() {
    const file = resolveConfigPath();
    if (!file) return {};
    try {
        const [ok, bytes] = GLib.file_get_contents(file);
        const doc = ok ? JSON.parse(new TextDecoder().decode(bytes)) : null;
        return doc && typeof doc === 'object' && !Array.isArray(doc) ? doc : {};
    } catch {
        return {};
    }
}

// Write all of a Uint8Array. Not with write_all_async: GJS frees its copy of the
// array when that call returns, so a write that has to wait sends freed memory.
export async function writeAll(stream, data, cancel = null) {
    for (let rest = data; rest.length > 0;) {
        const bytes = new GLib.Bytes(rest.subarray(0, 262144));
        const n = await new Promise((resolve, reject) => {
            stream.write_bytes_async(bytes, GLib.PRIORITY_DEFAULT, cancel, (s, res) => {
                try { resolve(s.write_bytes_finish(res)); } catch (e) { reject(e); }
            });
        });
        if (n <= 0) throw Error('Nothing was written');
        rest = rest.subarray(n);
    }
}

/** Save the text of a message in the usage history, if the user switched that on. */
export function keepPrompt(text) {
    const usage = readConfig().usage;
    if (usage?.enabled !== true || usage.prompts !== true) return;
    const own = GLib.filename_from_uri(import.meta.url)[0];
    const program = GLib.getenv('WORKSPACE_USAGE_BIN') || GLib.build_filenamev([GLib.path_get_dirname(own), '..', 'workspace-usage']);
    try {
        // Through a pipe: other programs could read an argument.
        const child = Gio.Subprocess.new([program, 'add'], Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDERR_SILENCE);
        child.communicate_utf8_async(JSON.stringify({ prompt: { source: 'magic-cursor', text } }), null, (c, res) => {
            try { c.communicate_utf8_finish(res); } catch { /* the message matters more than its record */ }
        });
    } catch { /* the program is not installed */ }
}

export function settings() {
    return agentConfig(readConfig());
}

// The standalone cursor branch also works before the assistant registry lands.
export async function lookup(id) {
    if (!id) return null;
    if (id.startsWith('web-')) {
        const { websites } = await import('./destinations.js');
        return websites(readConfig().agent?.website).find(a => a.id === id) ?? null;
    }
    const path = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]) + '/registry.js';
    if (GLib.file_test(path, GLib.FileTest.EXISTS)) return (await import('./registry.js')).findAgent(id);
    if (id === 'local') return { id, kind: 'local', name: 'Ollama', pictures: true, installed: true, sendsAway: false };
    const cli = { 'claude-code': ['claude', 'Claude Code'], codex: ['codex', 'Codex'] }[id];
    if (!Array.isArray(cli)) return null;
    const exe = GLib.find_program_in_path(cli[0]);
    return { id, kind: 'cli', name: cli[1], path: exe, installed: !!exe, sendsAway: true, pictures: true };
}

export function needsApp(agent) {
    return agent?.kind === 'web' || agent?.kind === 'app' || (agent?.kind === 'cli' &&
        (agent.answers === false || !['claude-code', 'codex', 'opencode'].includes(agent.id)));
}

export function recipient(agent) {
    if (agent.kind === 'web') return 'Opens ' + agent.host;
    if (agent.kind === 'local') return 'Stays on this computer';
    // The sheet starts it in an empty folder, without its login and settings.
    if (agent.id === 'opencode') return 'Goes to a model OpenCode picks, not your default';
    const name = { 'claude-code': 'Anthropic', codex: 'OpenAI', 'gemini-cli': 'Google', antigravity: 'Google' }[agent.id] ?? agent.name;
    return 'Goes to ' + name;
}

export function unavailable(agent, cfg, picture) {
    if (!cfg.default) return 'Choose an assistant in AI assistants.';
    if (!agent?.installed || cfg.default !== agent.id) return 'Choose an installed assistant in AI assistants.';
    if (cfg.localOnly && (agent.kind !== 'local' || agent.sendsAway !== false)) return 'Only local assistants are allowed.';
    if (agent.kind === 'local' && !cfg.localModel) return 'Choose a local model in AI assistants.';
    if (picture && !agent.pictures) return agent.name + ' cannot see pictures.';
    return '';
}
