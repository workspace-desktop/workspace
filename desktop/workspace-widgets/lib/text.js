// Text that came from a widget or a web site, made safe to print. Control and C1
// characters can move a terminal's cursor, set its title or clipboard, and erase
// lines. Bidi and line separators reorder or break what the reader sees. All of
// them become spaces, so the text stays on its one line. Tag characters draw
// nothing, but a model may read them as letters, so they go too.
const UNSAFE = /[\x00-\x1f\x7f-\x9f\u061c\u200b-\u200f\u2028\u2029\u202a-\u202e\u2060-\u2069\ufeff\u{e0000}-\u{e007f}]/gu;
const UNSAFE_IN_JSON = new RegExp(UNSAFE.source.replace('\\x00-\\x1f', ''), 'gu');

/** `v` as one line of plain text, at most `n` characters. */
export const oneLine = (v, n = 1000) => String(v).replace(UNSAFE, ' ').slice(0, n);

/** Several lines of plain text: the same, but new lines stay. */
export const plainLines = (v) => String(v).split('\n').map((l) => oneLine(l, Infinity)).join('\n');

/**
 * `o` as JSON for a terminal. JSON escapes C0 characters itself, but keeps C1,
 * bidi and tag characters as they are, so they are written as \u escapes. The
 * data stays the same, and the terminal gets none of them.
 */
export const plainJson = (o) => JSON.stringify(o, null, 2).replace(UNSAFE_IN_JSON, (c) => Array.from({ length: c.length }, (_x, i) => `\\u${c.charCodeAt(i).toString(16).padStart(4, '0')}`).join(''));
