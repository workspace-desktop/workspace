// Only a transcript supplied by the user belongs here. The result is a draft,
// never permission to send. Match the address at the start, then keep the rest.
export function fold(value) {
    return value.normalize('NFKD').replace(/\p{M}/gu, '').toLowerCase().replaceAll('ß', 'ss')
        .replace(/[^\p{L}\p{N}]+/gu, ' ').trim();
}

// Only rank suggestions. A similar spelling never resolves a destination.
function ranked(query, threads) {
    const pairs = s => new Set(Array.from({ length: s.length - 1 }, (_, i) => s.slice(i, i + 2)));
    const wanted = pairs(query);
    function score(thread) {
        const name = pairs(fold(thread.title));
        let shared = 0;
        for (const pair of name) if (wanted.has(pair)) shared++;
        return shared / (name.size + wanted.size || 1);
    }
    return threads.map(t => [t, score(t)]).sort((a, b) => b[1] - a[1]);
}

const prefix = /^(?:(?:please|bitte|ask|send|sende|schick|schicke|get|give|gib|this|that|it|das|dies|es|to|an|in|im|ins|den|die|dem|mein(?:e[nmr]?)?|my|the|a|einen|einem|ein|new|neuen|thread|project|projekt|grokbot|grok bot|bot|preset|vorlage|t3 code|t 3 code)\b\s*)+/;
const suffix = /^(?:(?:thread|project|projekt|preset|vorlage|in t3 code|in t 3 code|auf t3 code|please|bitte)\b\s*)+/;
const aliases = {
    'what is this': ['was ist das'],
    'copy the text': ['kopiere den text', 'text kopieren'],
    'add to calendar': ['add this to my calendar', 'add to my calendar', 'zum kalender hinzufugen', 'trag das in meinen kalender ein'],
};

export function resolveTranscript(transcript, targets) {
    const spoken = transcript.trim();
    // The recognizer can join "dev thread". Only split after the last word
    // of a real title, and only use that reading if it finds the thread.
    const ends = new Set(targets.filter(t => t.kind === 'thread').map(t => fold(t.title).split(' ').pop()));
    const split = spoken.replace(/([\p{L}\p{N}]{2,})-?(thread)(?![\p{L}\p{N}])/giu,
        (all, word, thread) => ends.has(fold(word)) ? word + ' ' + thread : all);
    if (split !== spoken) {
        const draft = resolve(split, targets);
        if (draft.target || draft.remainder !== undefined) return draft;
    }
    return resolve(spoken, targets);
}

function resolve(raw, targets) {
    const words = [...raw.matchAll(/[\p{L}\p{M}\p{N}]+/gu)];
    const text = fold(raw);
    const intro = text.match(prefix)?.[0] ?? '';
    const addressed = text.slice(intro.length);
    const count = part => part.trim() ? part.trim().split(' ').length : 0;
    const titles = targets.filter(t => t.kind === 'thread' || t.kind === 'project');
    // "In this screenshot the main thread is stuck" also has the form of an
    // address. Only words that resemble a real title may count as one.
    const resembles = name => !!name && (ranked(name, titles)[0]?.[1] ?? 0) >= 0.3;
    // "Ask me three questions" is a message. "Ask Hal" names someone.
    const asked = targets.flatMap(t => ['', 'the ', 'my '].flatMap(a =>
        ['ask ', 'please ask '].map(ask => ask + a + fold(t.title))));
    // "Get this to work" and "Thread safety is missing" need a known name.
    const noun = '(?:thread|project|projekt|grok ?bot|bot|preset|vorlage)';
    const named = () => new RegExp(' ' + noun + ' ').test(intro) || new RegExp('^.{1,40}? ' + noun + '\\b').test(addressed) ||
        targets.some(t => (addressed + ' ').startsWith(fold(t.title) + ' ')) || resembles(addressed.split(' ').slice(0, 3).join(' '));
    const explicit = new RegExp('^(?:please |bitte )?(?:send (?:this |that |it )?to |(?:sende|schick|schicke) (?:das |es |dies )?an |gib (?:das |es )?mein|(?:in |im |an (?:meinen )?)' + noun.replace('project|projekt|', '') + ' )').test(intro) ||
        (/^(?:please |bitte )?(?:(?:get|give) (?:this |that |it )?to |(?:thread|grok ?bot|bot|preset|vorlage) )/.test(intro) && named()) ||
        asked.some(name => (' ' + text + ' ').startsWith(' ' + name + ' ')) ||
        resembles(text.match(/^(?:please )?(?:to |in )(?:my |the )?(.+?) thread\b/)?.[1]) ||
        /^(?:in (?:einem )?)?(?:new|neuen) thread\b/.test(text);
    const matches = [], mentions = [];
    const boundary = explicit && addressed.match(/^(.+?) (?:thread\b(?: in t ?3 code\b)?|projekt\b|project\b|(?=it is |i want |can you |das ist |ich will |kannst du ))/);
    const query = boundary ? boundary[1] : addressed.replace(/(?:^| )(?:in t ?3 code)$/, '').trim();
    const after = used => words[used] ? raw.slice(words[used].index) : '';
    const capitalize = s => s.replace(/\p{L}/u, c => c.toUpperCase());
    function preserve() {
        let choices = mentions;
        if (explicit && mentions.length < 2 && !/\b(?:bot|grokbot|preset|vorlage)\b/.test(intro)) {
            const threads = targets.filter(t => t.kind === 'thread');
            choices = [...new Set([...mentions.filter(t => t.kind !== 'project'), ...ranked(query, threads).slice(0, 3).map(([t]) => t)])].slice(0, 3);
        }
        // Keep the full transcript. Only remove a misheard address from the
        // editable message if we know where it ended.
        const remainder = boundary && resembles(boundary[1]) ? capitalize(after(count(intro) + count(boundary[0]))) : undefined;
        return { target: null, explicit, choices, query: query || text, message: raw, remainder };
    }
    let best = 0;
    for (const target of targets) {
        const name = fold(target.title);
        if (!name) continue;
        const preset = target.kind === 'preset';
        if (/\b(grok ?bot|bot)\b/.test(intro) && target.kind !== 'bot') continue;
        if (/\b(preset|vorlage)\b/.test(intro) && !preset) continue;
        if (/\b(new|neuen) thread\b/.test(intro) && target.kind !== 'project') continue;
        const names = [name];
        if (preset && Object.hasOwn(aliases, name)) names.push(...aliases[name]);
        const root = Object.hasOwn(target, 'root') ? target.root : target.path;
        if (target.kind === 'thread' && root) names.push(fold(root.split('/').pop()) + ' ' + name);
        if (names.some(alias => (' ' + text + ' ').includes(' ' + alias + ' '))) mentions.push(target);
        for (const alias of names) {
            const start = text === alias || (preset && text.startsWith(alias)) ? '' : intro;
            const source = start ? addressed : text;
            if (start && !explicit && /\b(this|that|it|das|es|the|die|dem|den|send|get|give|sende|schick|schicke)\b/.test(start)) continue;
            if (source !== alias && !source.startsWith(alias + ' ')) continue;
            const rest = source.slice(alias.length).trim();
            const end = rest.match(suffix)?.[0] ?? '';
            if (target.kind === 'project' && end.startsWith('thread')) continue;
            if (target.kind === 'thread' && /^(project|projekt)\b/.test(end)) continue;
            const used = count(start) + count(alias) + count(end);
            // A partial address such as "Workspace dev 2 thread" is not
            // permission to drop the remaining words from the message.
            if (used < words.length && (!explicit || /^(?:\d+|or|oder|and|und)\b/.test(rest) ||
                (!end && /^.{1,60} (?:thread|project|projekt)(?: |$)/.test(rest)))) continue;
            const score = used * 3 + (preset && alias === name && !start ? 1 : 0);
            if (score < best) continue;
            if (score > best) { matches.length = 0; best = score; }
            if (!matches.some(m => m.target === target)) matches.push({ target, used });
        }
    }
    if (!matches.length) return preserve();
    const rest = after(matches[0].used);
    if (rest && mentions.some(t => (' ' + fold(rest) + ' ').includes(' ' + fold(t.title) + ' '))) return preserve();
    if (matches.length !== 1) return { ...preserve(), choices: matches.map(m => m.target) };
    const target = matches[0].target;
    const message = !explicit && target.kind === 'thread' && text === fold(target.title) ? raw : capitalize(rest);
    return { target, explicit, choices: [], query: '', message };
}
