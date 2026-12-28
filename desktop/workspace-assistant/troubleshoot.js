// A problem with local files needs an assistant that can inspect this computer.
// Look it up only when there is a problem, and check the choice again at the click.
import Gio from 'gi://Gio';
import { settings, unavailable } from './magic-agent.js';
import { findAgent, toolInfo } from './registry.js';
import { handOff } from './ask.js';

export async function helper() {
    const cfg = settings();
    const tool = toolInfo(cfg.default);
    if (cfg.localOnly || !tool || (tool.kind !== 'cli' && tool.id !== 't3-code')) return null;
    const agent = await findAgent(cfg.default, { refresh: true });
    return unavailable(agent, settings()) ? null : agent;
}

// A file name or an error can contain quotes, line breaks or text direction marks.
// Keep it as one quoted value, including when pasted into a terminal.
export function quoted(value) {
    return JSON.stringify(String(value)).replace(/[\p{Cc}\p{Cf}\p{Zl}\p{Zp}]/gu,
        c => c.split('').map(unit => '\\u' + unit.charCodeAt(0).toString(16).padStart(4, '0')).join(''));
}

export async function openDraft(shown, prompt, copy, cancel) {
    const cancelled = { ok: false, text: '', error: 'Cancelled.' };
    if (cancel?.is_cancelled()) return cancelled;
    const agent = await helper();
    if (cancel?.is_cancelled()) return cancelled;
    if (!agent || agent.id !== shown?.id || agent.path !== shown.path)
        return { ok: false, text: '', error: 'Your assistant changed. Check your choice in AI assistants.' };
    // A prompt link puts the question in process arguments. Troubleshooting
    // can include private paths or details the user added. Copy it instead.
    // A clipboard timeout cancels only this attempt. Closing the window cancels it too.
    const attempt = new Gio.Cancellable();
    const handler = cancel?.connect(() => attempt.cancel());
    try {
        return await handOff({ agent: { ...agent, handOff: null }, prompt, copy, cancel: attempt });
    } finally {
        if (handler) cancel.disconnect(handler);
    }
}
