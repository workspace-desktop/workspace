// The theme contract: what a theme.css may contain, and the translation from
// that into the CSS the current toolkit reads. No GTK here. Node and gjs both
// load this file, so it must not import gi:// modules.
//
// A theme is written against THEMING.md: the documented classes, the
// `--workspace-*` tokens, a short list of widget names, states, properties and
// color functions. Nothing in that list names a GTK widget node. theme.js runs
// every theme through translateTheme() before GTK sees it, so the same file
// can be read by another loader later.
//
// Translation touches only what the contract defines. Everything else passes
// through byte for byte, so a theme written for GTK before the contract existed
// loads as it always did. It gets a warning per construct outside the contract.

/** Color tokens a theme may set in `:root` and read with `var()`. */
export const TOKENS = Object.freeze([
    'workspace-surface-tint',
    'workspace-panel-tint',
    'workspace-panel-fg',
    'workspace-backdrop-tint',
    'workspace-surface-bg',
    'workspace-panel-bg',
    'workspace-backdrop-bg',
    'workspace-surface-glass',
    'workspace-panel-glass',
    'workspace-arrow-bg',
    'workspace-accent',
    'workspace-accent-fg',
    'workspace-accent-text',
]);

/**
 * Classes that name a popover. A rule whose subject is one of these styles the
 * popover's visible body, which in GTK is the `contents` node under it.
 */
export const POPOVER_CLASSES = Object.freeze([
    'workspace-menu', 'bar-editor', 'tiling-menu', 'quick-settings', 'shot-audio-menu',
    'start-tiles', 'start-centered', 'start-kickoff', 'start-columns', 'start-on-bottom', 'start-on-top',
    'window-title-menu',
]);

/** Widget names a selector may use. Every toolkit has these widgets. */
export const WIDGETS = Object.freeze([
    'button', 'label', 'entry', 'image', 'separator', 'switch', 'check', 'radio', 'scale', 'list', 'row',
]);

/** States a selector may use, written as pseudo-classes. */
export const STATES = Object.freeze([
    'hover', 'active', 'focus', 'focus-visible', 'focus-within', 'checked', 'disabled', 'selected', 'not',
]);

/** Functions a value may call. `shade`, `alpha` and `mix` are defined in THEMING.md. */
export const FUNCTIONS = Object.freeze([
    'var', 'rgb', 'rgba', 'hsl', 'hsla', 'shade', 'alpha', 'mix', 'calc',
    'linear-gradient', 'radial-gradient', 'repeating-linear-gradient', 'repeating-radial-gradient',
    'cubic-bezier', 'steps', 'translatey',
]);

const PROPERTIES = new Set([
    'color', 'opacity', 'box-shadow', 'text-shadow', 'text-decoration', 'letter-spacing',
    'background', 'background-color', 'background-image', 'background-size', 'background-position',
    'background-repeat', 'background-clip',
    'border-radius', 'border-top-left-radius', 'border-top-right-radius',
    'border-bottom-left-radius', 'border-bottom-right-radius',
    'min-width', 'min-height',
    'font', 'font-family', 'font-size', 'font-weight', 'font-style',
    'transform', 'transition', 'transition-property', 'transition-duration', 'transition-timing-function', 'transition-delay',
    'outline', 'outline-color', 'outline-width', 'outline-style', 'outline-offset',
]);
const SIDED = /^(border|padding|margin)(-(top|right|bottom|left))?$/;
const BORDER_PART = /^border(-(top|right|bottom|left))?-(color|width|style)$/;

/** True when a theme may set `name` under the contract. */
export function propertyAllowed(name) {
    return PROPERTIES.has(name) || SIDED.test(name) || BORDER_PART.test(name) || name.startsWith('--');
}

const MAX_WARNINGS = 20;

// --- scanning ------------------------------------------------------------------

// A backslash takes the next character with it, a line break included.
const ESCAPE = '\\\\(?:\\r\\n|[^])';
const STRING = `"(?:${ESCAPE}|[^"\\\\\\n])*"|'(?:${ESCAPE}|[^'\\\\\\n])*'`;
const OPAQUE = new RegExp(`${STRING}|${ESCAPE}`, 'g');
const escapeEnd = (text, i) => i + (text.startsWith('\r\n', i + 1) ? 3 : 2);

// Index just past the comment, string or escape that starts at `i`, or `i` when
// none starts there. An unterminated one runs to the end of the text.
function skipOpaque(text, i) {
    const c = text[i];
    if (c === '/' && text[i + 1] === '*') {
        const end = text.indexOf('*/', i + 2);
        return end < 0 ? text.length : end + 2;
    }
    if (c === '"' || c === "'") {
        let j = i + 1;
        // Only an escaped line break continues a string. Any other one ends the damage here.
        while (j < text.length && text[j] !== c && text[j] !== '\n') j = text[j] === '\\' ? escapeEnd(text, j) : j + 1;
        return Math.min(text.length, j + 1);
    }
    if (c === '\\') return Math.min(text.length, escapeEnd(text, i));
    return i;
}

// First index at or after `i` holding one of `stops`, outside comments, strings,
// parentheses and brackets. text.length when there is none.
function findOutside(text, i, stops) {
    let depth = 0;
    while (i < text.length) {
        const next = skipOpaque(text, i);
        if (next !== i) {
            i = next;
            continue;
        }
        const c = text[i];
        if (c === '(' || c === '[') depth++;
        else if ((c === ')' || c === ']') && depth > 0) depth--;
        else if (depth === 0 && stops.includes(c)) return i;
        i++;
    }
    return text.length;
}

// Index of the `}` that closes the `{` at `open`. text.length when unclosed.
function blockEnd(text, open) {
    let depth = 0;
    let i = open;
    while (i < text.length) {
        const next = skipOpaque(text, i);
        if (next !== i) {
            i = next;
            continue;
        }
        if (text[i] === '{') depth++;
        else if (text[i] === '}' && --depth === 0) return i;
        i++;
    }
    return text.length;
}

function splitOutside(text, sep) {
    const parts = [];
    let start = 0;
    for (;;) {
        const i = findOutside(text, start, sep);
        parts.push(text.slice(start, i));
        if (i >= text.length) return parts;
        start = i + 1;
    }
}

function stripComments(text, gap = ' ') {
    let out = '';
    let i = 0;
    while (i < text.length) {
        if (text[i] === '/' && text[i + 1] === '*') {
            i = skipOpaque(text, i);
            out += gap;
            continue;
        }
        const next = skipOpaque(text, i);
        if (next !== i) {
            out += text.slice(i, next);
            i = next;
            continue;
        }
        out += text[i++];
    }
    return out;
}

// Where the first `length` characters of `stripComments(text, '')` end in `text`.
function rawIndex(text, length) {
    let i = 0;
    for (let left = length; left > 0;) {
        const next = skipOpaque(text, i);
        const comment = next !== i && text[i] === '/';
        if (!comment) left -= Math.max(1, next - i);
        i = Math.max(i + 1, next);
    }
    return i;
}

const lineOf = (text, index) => {
    let line = 1;
    for (let i = 0; i < index && i < text.length; i++) if (text[i] === '\n') line++;
    return line;
};

const count = (text, ch) => text.split(ch).length - 1;

// Translated text takes as many lines as the original, so a line number in a
// later GTK parse error still points at the right line of the user's file.
function keepLines(original, translated) {
    const missing = count(original, '\n') - count(translated, '\n');
    return missing > 0 ? translated + '\n'.repeat(missing) : translated;
}

// --- translation ---------------------------------------------------------------

const tokenColor = (token) => token.replace(/-/g, '_');

// `var(--workspace-x)` becomes the named color `@workspace_x`. A `var()` with a
// fallback is left alone: named colors have no fallback form.
// GAP is written so that a comment can only end in one place. With `[^]*?` a row
// of comments could be split in countless ways.
const GAP = '(?:\\s|\\/\\*[^*]*\\*+(?:[^/*][^*]*\\*+)*\\/)*';
// The first parts are there to be passed over: comments, strings and escapes. A
// comment that never closes is taken once, to the end.
const VARS = new RegExp(`\\/\\*[^]*?(?:\\*\\/|$)|${STRING}|${ESCAPE}|\\b[vV][aA][rR]\\(${GAP}--(workspace-[a-z0-9-]+)${GAP}\\)`, 'g');
function translateVars(text) {
    return text.replace(VARS, (m, token) => (token ? keepLines(m, `@${tokenColor(token)}`) : m));
}

// The compounds of one selector, split at combinators.
function compounds(selector) {
    // Any CSS whitespace separates compounds, a newline or a tab included.
    return splitOutside(selector.replace(/[>+~\s]/g, ' '), ' ')
        .map((s) => s.trim())
        .filter(Boolean);
}

function parseCompound(text) {
    const widget = /^(\*|[a-zA-Z][\w-]*)/.exec(text)?.[1] ?? null;
    // `:not(...)` holds a selector of its own. Its insides are not checked here,
    // and a class named only there is not a class of this compound.
    let bare = '';
    let depth = 0;
    for (const c of text) {
        if (c === '(') depth++;
        else if (c === ')' && depth > 0) depth--;
        else if (depth === 0) bare += c;
    }
    const classes = [...bare.matchAll(/\.([\w-]+)/g)].map((m) => m[1]);
    const states = [...bare.matchAll(/::?([a-zA-Z][\w-]*)/g)].map((m) => m[1]);
    return { widget, classes, states, hasId: /#[\w-]/.test(bare), hasAttr: bare.includes('[') };
}

// These parts sit below the switch or the scale and have no widget to carry a class.
const PARTS = { 'switch-thumb': 'slider', 'scale-track': 'trough', 'scale-fill': 'trough > highlight', 'scale-thumb': 'trough > slider' };
const STATE = '(?:[.:][\\w-]+(?:\\([^()]*\\))?)*';
const PART = new RegExp(`((?:^|[\\s>+~])(switch|scale)${STATE}(?:\\s*>\\s*|\\s+))\\.(\\2-(?:thumb|track|fill))(?=${STATE}\\s*$)`);

function translateSelector(raw, warn) {
    // A comment is nothing in a selector: `.a/* b */:hover` is `.a:hover`.
    const plain = stripComments(raw, '');
    const selector = plain.trim();
    if (!selector) return raw;
    const parts = compounds(selector).map(parseCompound);
    const shown = selector.length > 100 ? `${selector.slice(0, 99)}…` : selector;
    for (const part of parts) {
        if (part.widget && part.widget !== '*' && !WIDGETS.includes(part.widget)) {
            warn(
                part.widget === 'contents'
                    ? `"${shown}" names the GTK node "contents". Style the popover class itself, for example ".workspace-menu".`
                    : `"${shown}" uses the GTK node name "${part.widget}", which is outside the theme contract.`,
            );
        }
        for (const state of part.states) {
            if (!STATES.includes(state)) warn(`"${shown}" uses ":${state}", which is outside the theme contract.`);
        }
        if (part.hasId || part.hasAttr) warn(`"${shown}" uses an id or attribute selector, which is outside the theme contract.`);
    }
    const subject = parts[parts.length - 1];
    if (subject && !subject.widget && subject.classes.some((c) => POPOVER_CLASSES.includes(c))) {
        const end = raw.trimEnd().length;
        return `${raw.slice(0, end)} > contents${raw.slice(end)}`;
    }
    const found = PART.exec(plain);
    if (!found || !PARTS[found[3]]) return raw;
    // Only the name of the part changes, the text around it stays as it is.
    const end = found.index + found[0].length;
    return raw.slice(0, rawIndex(raw, end - found[3].length) - 1) + PARTS[found[3]] + raw.slice(rawIndex(raw, end));
}

function checkDeclarations(body, warn) {
    for (const raw of splitOutside(stripComments(body), ';')) {
        const colon = raw.indexOf(':');
        if (colon < 0) continue;
        const name = raw.slice(0, colon).trim().toLowerCase();
        const value = raw.slice(colon + 1);
        if (!name || /[{}]/.test(name)) continue;
        if (name.startsWith('-gtk-')) warn(`"${name}" is a GTK-only property.`);
        else if (!propertyAllowed(name)) warn(`"${name}" is outside the theme contract.`);
        checkValue(value, warn);
    }
}

function checkValue(value, warn) {
    const plain = value.replace(OPAQUE, '""');
    for (const m of plain.matchAll(/(?<![\w-])(-?[a-zA-Z][\w-]*)\(/g)) {
        if (!FUNCTIONS.includes(m[1].toLowerCase())) warn(`"${m[1]}()" is outside the theme contract.`);
    }
    for (const m of plain.matchAll(/var\(\s*(--[\w-]+)\s*,/gi)) {
        if (m[1].startsWith('--workspace-')) warn(`"var(${m[1]}, …)" has a fallback, which the tokens do not support. Write "var(${m[1]})".`);
    }
    for (const m of plain.matchAll(/@([a-zA-Z_][\w-]*)/g)) {
        const name = m[1];
        if (name.startsWith('workspace_')) {
            warn(`"@${name}" is the old way to read a token. Write "var(--${name.replace(/_/g, '-')})".`);
        } else {
            warn(`"@${name}" is a GTK named color, which is outside the theme contract.`);
        }
    }
}

// A theme's own custom properties, from every top-level `:root` rule. A named
// color cannot read a custom property, so a token built from one gets the
// property's value written in.
function ownProperties(source) {
    const own = new Map();
    forEachRule(source, (prelude, body) => {
        if (stripComments(prelude).trim() !== ':root') return;
        for (const raw of splitOutside(stripComments(body), ';')) {
            const m = /^(--[\w-]+)\s*:\s*([\s\S]+)$/.exec(raw.trim());
            if (m && !m[1].startsWith('--workspace-')) own.set(m[1], m[2]);
        }
    });
    return own;
}

function forEachRule(source, visit) {
    let i = 0;
    while (i < source.length) {
        const opaque = skipOpaque(source, i);
        if (opaque !== i && source[i] === '/') {
            i = opaque;
            continue;
        }
        if (/\s/.test(source[i])) {
            i++;
            continue;
        }
        const stop = findOutside(source, i, '{;');
        if (stop >= source.length) return;
        if (source[stop] === ';') {
            i = stop + 1;
            continue;
        }
        const close = blockEnd(source, stop);
        if (source[i] !== '@') visit(source.slice(i, stop), source.slice(stop + 1, close));
        i = close + 1;
    }
}

// `var(--mine)` replaced by the value the theme gave `--mine`, a few levels deep.
// A property that names itself several times would grow without the limit.
const MAX_INLINED = 4096;
function inlineOwn(value, own, warn) {
    let out = value;
    let added = 0;
    for (let depth = 0; depth < 8; depth++) {
        let changed = false;
        out = out.replace(/var\(\s*(--[\w-]+)\s*\)/gi, (whole, name) => {
            if (name.startsWith('--workspace-') || !own.has(name)) return whole;
            if (added + own.get(name).length > MAX_INLINED) return whole;
            added += own.get(name).length;
            changed = true;
            return own.get(name);
        });
        if (!changed) break;
    }
    const left = /var\(\s*(--(?!workspace-)[\w-]+)/i.exec(out);
    if (left) warn(`a token cannot be built from "${left[1]}": the theme does not define it in ":root", or it refers to itself.`);
    return out;
}

// The declarations of a rule with the theme's own custom properties written in, for a GTK
// that has none. GTK reports what is left of them.
const writtenIn = (body, own) => splitOutside(body, ';').map((d) => inlineOwn(d, own, () => {})).join(';');

// `:root { --workspace-x: v; }` becomes `@define-color workspace_x v;`. Custom
// properties that are not tokens stay in a `:root` rule for the toolkit.
function translateRoot(body, warn, own, variables) {
    const defines = [];
    const rest = [];
    for (const raw of splitOutside(stripComments(body), ';')) {
        const decl = raw.trim();
        if (!decl) continue;
        const m = /^--(workspace-[a-z0-9-]+)\s*:\s*([\s\S]+)$/.exec(decl);
        if (!m) {
            rest.push(decl);
            if (!decl.startsWith('--')) warn(`":root" may only set custom properties, not "${decl.split(':')[0].trim()}".`);
            continue;
        }
        if (!TOKENS.includes(m[1])) warn(`"--${m[1]}" is not a documented token.`);
        checkValue(m[2], warn);
        defines.push(`@define-color ${tokenColor(m[1])} ${translateVars(inlineOwn(m[2].trim(), own, warn))};`);
    }
    let out = defines.join(' ');
    if (rest.length && variables) out += `${out ? ' ' : ''}:root { ${translateVars(rest.join('; '))}; }`;
    return out;
}

// Rules inside a conditional block such as `@media`. Selectors and `var()` are
// translated as at the top level. A token cannot be set there: a named color is
// defined once for the whole theme.
function translateNested(segment, warn) {
    const open = findOutside(segment, 0, '{');
    const close = blockEnd(segment, open);
    let out = segment.slice(0, open + 1);
    let i = open + 1;
    while (i < close) {
        const opaque = skipOpaque(segment, i);
        if ((opaque !== i && segment[i] === '/') || /\s/.test(segment[i])) {
            const end = opaque !== i ? opaque : i + 1;
            out += segment.slice(i, end);
            i = end;
            continue;
        }
        const stop = findOutside(segment, i, '{;');
        if (stop >= close || segment[stop] === ';') {
            const end = Math.min(close, stop + 1);
            out += segment.slice(i, end);
            i = end;
            continue;
        }
        const end = Math.min(close, blockEnd(segment, stop));
        const prelude = segment.slice(i, stop);
        const body = segment.slice(stop + 1, end);
        if (stripComments(prelude).trim() === ':root' && /--workspace-/.test(body)) {
            warn('a token cannot be set inside a conditional block such as "@media". Set it in a top-level ":root".');
        }
        const selectors = prelude.trim().startsWith('@') ? [prelude] : splitOutside(prelude, ',').map((s) => translateSelector(s, warn));
        out += `${selectors.join(',')}{${translateVars(body)}${end < close || segment[end] === '}' ? '}' : ''}`;
        i = end + 1;
    }
    return out + segment.slice(Math.min(segment.length, close));
}

function translateAtRule(segment, warn) {
    const name = /^@([\w-]+)/.exec(segment)?.[1] ?? '';
    if (name === 'define-color') {
        const color = /^@define-color\s+([\w-]+)/.exec(segment)?.[1] ?? '';
        if (color.startsWith('workspace_')) {
            warn(`"@define-color ${color}" is the old way to set a token. Write ":root { --${color.replace(/_/g, '-')}: …; }".`);
        } else {
            warn(`"@define-color ${color}" is GTK-only syntax, outside the theme contract.`);
        }
    } else {
        warn(`"@${name}" is outside the theme contract.`);
        if ((name === 'media' || name === 'supports') && segment.endsWith('}')) return translateNested(segment, warn);
    }
    return translateVars(segment);
}

// Named colors cannot be defined inside a conditional rule. Resolve literal
// pairs before translating :root and leave strings and comments alone.
function schemeColors(text, dark) {
    if (!/\blight-dark\(/i.test(text)) return text;
    const pair = /\blight-dark\([ \t]*(#[a-f\d]{6}(?:[a-f\d]{2})?)[ \t]*,[ \t]*(#[a-f\d]{6}(?:[a-f\d]{2})?)[ \t]*\)/iy;
    let out = '';
    let start = 0;
    for (let i = 0; i < text.length;) {
        const next = skipOpaque(text, i);
        if (next !== i) {
            i = next;
            continue;
        }
        if (text[i] !== 'l' && text[i] !== 'L') {
            i++;
            continue;
        }
        pair.lastIndex = i;
        const match = pair.exec(text);
        if (match) {
            out += text.slice(start, i) + match[dark ? 2 : 1];
            start = i = pair.lastIndex;
        } else i++;
    }
    return out + text.slice(start);
}

/**
 * Translate a theme into CSS for the toolkit in use.
 *
 * Returns `{ css, warnings }`. `warnings` lists what the theme uses outside the
 * contract as `{ line, message }`, each message once, at most 20. A theme with
 * warnings still loads: those parts pass through unchanged.
 *
 * `variables` says whether the toolkit has custom properties, as GTK does from 4.16 on. For an
 * older one the values of the theme's own properties are written into its rules.
 */
export function translateTheme(text, dark = false, variables = true) {
    const source = typeof text === 'string' ? schemeColors(text, dark) : '';
    const warnings = [];
    const seen = new Set();
    let at = 0;
    const warn = (message) => {
        if (seen.has(message)) return;
        seen.add(message);
        if (warnings.length < MAX_WARNINGS) warnings.push({ line: lineOf(source, at), message });
    };

    const own = ownProperties(source);
    let out = '';
    let i = 0;
    while (i < source.length) {
        // Whitespace and comments between rules pass through.
        const opaque = skipOpaque(source, i);
        if (opaque !== i && source[i] === '/') {
            out += source.slice(i, opaque);
            i = opaque;
            continue;
        }
        if (/\s/.test(source[i])) {
            out += source[i++];
            continue;
        }
        at = i;
        const stop = findOutside(source, i, '{;');
        if (source[i] === '@') {
            const end = source[stop] === '{' ? blockEnd(source, stop) : stop;
            const segment = source.slice(i, Math.min(source.length, end + 1));
            out += keepLines(segment, translateAtRule(segment, warn));
            i += segment.length;
            continue;
        }
        if (stop >= source.length || source[stop] === ';') {
            // No block follows: not a rule. Leave it for the toolkit to report.
            const segment = source.slice(i, Math.min(source.length, stop + 1));
            out += segment;
            i += segment.length;
            continue;
        }
        const close = blockEnd(source, stop);
        const prelude = source.slice(i, stop);
        const body = source.slice(stop + 1, close);
        const segment = source.slice(i, Math.min(source.length, close + 1));
        if (stripComments(prelude).trim() === ':root') {
            out += keepLines(segment, translateRoot(body, warn, own, variables));
        } else {
            const selectors = splitOutside(prelude, ',').map((s) => translateSelector(s, warn));
            checkDeclarations(body, warn);
            const values = variables ? body : writtenIn(body, own);
            out += `${selectors.join(',')}{${translateVars(values)}${close < source.length ? '}' : ''}`;
        }
        i += segment.length;
    }
    return { css: out, warnings };
}
