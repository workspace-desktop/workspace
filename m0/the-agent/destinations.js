// Only use a site link when the service publishes a way to open a draft.
// A search URL can submit the question before the user pastes the picture.
import GLib from 'gi://GLib';

export function website(name, address, id = 'web-custom') {
    if (typeof name !== 'string' || typeof address !== 'string' || !name.trim() || name.length > 40 ||
        /[\p{C}]/u.test(name) || address.length > 2048 || /[\s\p{C}\\]/u.test(address) ||
        !/^https:\/\/[a-z0-9.-]+(?::\d+)?(?:[/?#]|$)/i.test(address)) return null;
    try {
        const uri = GLib.Uri.parse(address, GLib.UriFlags.ENCODED);
        const host = uri.get_host();
        if (!host || host.length > 253 || uri.get_userinfo() !== null || uri.get_port() === 0 ||
            !host.split('.').every(part => /^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/i.test(part))) return null;
        return { id, name: name.trim(), kind: 'web', installed: true, pictures: true, answers: true,
            sendsAway: true, path: uri.to_string(), host };
    } catch { return null; }
}

export function websites(custom) {
    return [
        website('Gemini', 'https://gemini.google.com/app', 'web-gemini'),
        website('ChatGPT', 'https://chatgpt.com/', 'web-chatgpt'),
        // Anthropic uses this URL for the Try buttons at anthropic.com/claude.
        { ...website('Claude', 'https://claude.ai/new', 'web-claude'),
            handOff: { uri: 'https://claude.ai/new?q={prompt}', max: 8000 } },
        website('Grok', 'https://grok.com/', 'web-grok'),
        website(custom?.name, custom?.address),
    ].filter(Boolean);
}

// The CLI prints Markdown links. Extract only a pair of route segments,
// never a URL supplied by a thread title or the CLI.
export function threadRoute(link) {
    if (typeof link !== 'string') return null;
    const match = /(?:^|\]\(|^<)(?:t3-thread:\/\/v2|https:\/\/app\.t3\.codes\/threads|t3code:\/\/threads)\/([\w-]{1,128})\/([\w-]{1,128})[)>]?$/.exec(link);
    return match ? match[1] + '/' + match[2] : null;
}

export function draft(agent, repo, thread) {
    if (!agent?.handOff || agent.id !== 't3-code') return agent;
    if (thread && !/^[\w-]{1,128}\/[\w-]{1,128}$/.test(thread)) return null;
    if (repo && !/^[\w-]{1,100}\/[\w-][\w.-]{0,99}$/.test(repo)) {
        const site = website('Project', repo);
        if (!site || !/^https:\/\/[a-z0-9.-]+\/[\w.-]+(?:\/[\w.-]+)+\/?$/i.test(repo) ||
            repo.split('/').some(s => s === '.' || s === '..')) return null;
    }
    const uri = thread ? 't3code://threads/' + thread + '?prompt={prompt}'
        : agent.handOff.uri + (repo ? '&repo=' + encodeURIComponent(repo) : '');
    return { ...agent, handOff: { ...agent.handOff, uri } };
}
