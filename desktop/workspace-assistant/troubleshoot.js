// A problem with local files needs an assistant that can inspect this computer.
// Look it up only when there is a problem, and check the choice again at the click.
import { settings, unavailable } from './magic-agent.js';
import { findAgent } from './registry.js';
import { handOff } from './ask.js';

export async function helper() {
    const cfg = settings();
    if (!cfg.default || cfg.localOnly || cfg.default === 'local' || cfg.default.startsWith('web-')) return null;
    const agent = await findAgent(cfg.default, { refresh: true });
    if (unavailable(agent, settings())) return null;
    return agent.kind === 'cli' || agent.id === 't3-code' ? agent : null;
}

// A file name or an error can contain quotes, line breaks or text direction marks.
// Keep it as one quoted value, including when pasted into a terminal.
export function quoted(value) {
    return JSON.stringify(String(value)).replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu,
        c => c.split('').map(unit => '\\u' + unit.charCodeAt(0).toString(16).padStart(4, '0')).join(''));
}

export async function openDraft(shown, prompt, copy, cancel) {
    const agent = await helper();
    if (!agent || agent.id !== shown.id || agent.path !== shown.path)
        return { ok: false, error: 'Your assistant changed. Check your choice in AI assistants.' };
    // A prompt link puts the question in process arguments. Troubleshooting
    // can include private paths or details the user added. Copy it instead.
    return handOff({ agent: { ...agent, handOff: null }, prompt, copy, cancel });
}
