// JSON.parse with line numbers, for error messages a widget author can act on.
// Pure: node and gjs both load this file.

/**
 * Parse `text`. Returns `{ value, lines }`, where `lines` maps a path such as
 * "permissions.web[0]" to its line. Throws an Error with a `line` on bad JSON.
 */
export function parseWithLines(text) {
    let i = 0;
    let line = 1;
    let depth = 0;
    const lines = new Map();
    const fail = (message) => { throw Object.assign(new Error(message), { line }); };
    const space = () => {
        for (; i < text.length && /\s/.test(text[i]); i++) if (text[i] === '\n') line++;
    };
    const string = () => {
        const start = i++;
        while (i < text.length && text[i] !== '"') {
            if (text[i] === '\n') fail('A text is missing its closing quote');
            i += text[i] === '\\' ? 2 : 1;
        }
        if (i >= text.length) fail('A text is missing its closing quote');
        i++;
        try {
            return JSON.parse(text.slice(start, i));
        } catch (e) {
            return fail('A text has a character that JSON does not allow');
        }
    };
    const value = (path) => {
        space();
        lines.set(path, line);
        const c = text[i];
        if (c === '"') return string();
        if (c === '{' || c === '[') {
            if (++depth > 32) fail('Too many levels');
            const list = c === '[';
            const out = list ? [] : {};
            i++;
            space();
            for (let n = 0; text[i] !== (list ? ']' : '}'); n++) {
                if (n > 0) {
                    if (text[i] !== ',') fail(`Expected a comma or a closing ${list ? 'bracket' : 'brace'}`);
                    i++;
                    space();
                    if (text[i] === (list ? ']' : '}')) fail('There is a comma after the last entry');
                }
                if (i >= text.length) fail('The file ends too early');
                if (list) {
                    out.push(value(`${path}[${n}]`));
                } else {
                    if (text[i] !== '"') fail('Expected a name in double quotes');
                    const at = line;
                    const key = string();
                    space();
                    if (text[i] !== ':') fail(`Expected a colon after "${key}"`);
                    i++;
                    const child = path ? `${path}.${key}` : key;
                    const v = value(child);
                    lines.set(child, at);
                    Object.defineProperty(out, key, { value: v, enumerable: true, configurable: true, writable: true });
                }
                space();
            }
            i++;
            depth--;
            return out;
        }
        const word = /^(?:true|false|null|-?\d+(?:\.\d+)?(?:[eE][-+]?\d+)?)/.exec(text.slice(i, i + 64))?.[0];
        if (!word) fail(i >= text.length ? 'The file ends too early' : `"${text[i]}" is not valid here`);
        i += word.length;
        return JSON.parse(word);
    };
    const out = value('');
    space();
    if (i < text.length) fail('There is text after the end');
    return { value: out, lines };
}

/** The line of `path`, or of the nearest parent that has one. */
export function lineOf(lines, path) {
    for (let p = path; ; p = p.replace(/(?:\.[^.[\]]+|\[\d+\])$/, '')) {
        if (lines.has(p)) return lines.get(p);
        if (!/[.[]/.test(p)) return lines.get('') ?? 1;
    }
}
