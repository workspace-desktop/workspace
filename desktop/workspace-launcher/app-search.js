// The app search every shell picker uses: the launcher, the app grid, the
// new-window placeholder, the app menu and the Settings startup picker. The
// overview's search in workspace-core uses a Rust copy of these rules
// (desktop/workspace-core/src/appmatch.rs). Both run the cases in
// tests/fixtures/app-search/cases.json, so a change here needs the same change
// there.
//
// Pure (no gi imports), so node tests can drive it.
//
// An app's search fields are plain arrays of normalised strings, small enough to
// keep in the app grid's cache file:
//   { n: names, g: GenericName, k: Keywords, x: program name,
//     c: words for the Categories, d: Comment, i: the desktop id's app part }
// searchFields() builds them once per app list change. A query is normalised
// the same way (lowercase, accents removed) and split into words; every query
// word has to match somewhere. Each match gets a rank, lower is better:
//    0  the whole query is the name
//    1  the name starts with the word
//    2  a word in the name or the desktop id starts with it
//    3  GenericName word, 4 Keywords, 5 program name, 6 Categories, 7 Comment
//    8  inside a word of the name or the id, 9 GenericName, 10 Keywords,
//       11 program name
//   12  one typo away from a name or id word, 13 GenericName, 14 Keywords,
//       15 Categories
// Typos count only for query words of 4 or more letters whose first letter is
// right, and only when no app matches without them: "calc" must not list the
// chat apps that have "call" as a keyword. An app ranks by its worst query
// word; equal ranks sort by the sum of the word ranks, then by name. The shell
// does not count launches, so there is no usage order.

const FIELD_KEYS = ['n', 'g', 'k', 'x', 'c', 'd', 'i'];
const NAME = 0;
const COMMENT = 5;
const ID = 6;
// Fields that count a match inside a word, and fields that count typos (the
// name's typo words include the id's).
const SUBSTRING_FIELDS = [0, 1, 2, 3];
const FUZZY_FIELDS = [0, 1, 2, 4];
const FUZZY_MIN = 4;
const NO_MATCH = Infinity;

/** Most values one field keeps, and the longest value. Longer text is cut. */
export const MAX_FIELD_VALUES = 48;
export const MAX_VALUE_CHARS = 200;

// Accented Latin letters and the plain letters they search as. Lowercase only:
// text is lowercased first. The Rust copy has the same table.
const FOLD_GROUPS = [
    ['a', 'àáâãäåāăą'], ['c', 'çćĉċč'], ['d', 'ďđð'], ['e', 'èéêëēĕėęě'],
    ['g', 'ĝğġģ'], ['h', 'ĥħ'], ['i', 'ìíîïĩīĭįı'], ['j', 'ĵ'], ['k', 'ķ'],
    ['l', 'ĺļľŀł'], ['n', 'ñńņňŉ'], ['o', 'òóôõöøōŏő'], ['r', 'ŕŗř'],
    ['s', 'śŝşšſ'], ['t', 'ţťŧ'], ['u', 'ùúûüũūŭůűų'], ['w', 'ŵ'], ['y', 'ýÿŷ'],
    ['z', 'źżž'], ['ss', 'ß'], ['ae', 'æ'], ['oe', 'œ'], ['th', 'þ'],
];
const FOLD = new Map();
for (const [plain, letters] of FOLD_GROUPS) {
    for (const ch of letters) FOLD.set(ch, plain);
}

/** `s` lowercased, with accents and combining marks (U+0300 to U+036F) removed. */
export function normalizeText(s) {
    let out = '';
    for (const ch of `${s ?? ''}`.toLowerCase()) {
        const cp = ch.codePointAt(0);
        if (cp >= 0x300 && cp <= 0x36f) continue;
        out += FOLD.get(ch) ?? ch;
    }
    return out;
}

// Rust's char::is_alphanumeric is Alphabetic or a number.
const WORD_CHAR = /^[\p{Alphabetic}\p{N}]$/u;
const isWordChar = (ch) => WORD_CHAR.test(ch);
const WORD_SPLIT = /[^\p{Alphabetic}\p{N}]+/u;

// Categories as words people type. Categories missing here (GNOME, GTK, Qt,
// KDE, X-...) say nothing about what an app does and are left out.
const CATEGORY_WORDS = {
    TerminalEmulator: 'terminal',
    WebBrowser: 'browser web',
    FileManager: 'files file manager',
    TextEditor: 'text editor',
    Calculator: 'calculator',
    Email: 'email mail',
    InstantMessaging: 'chat messaging',
    Chat: 'chat',
    IRCClient: 'chat irc',
    VideoConference: 'video call',
    AudioVideo: 'multimedia',
    Audio: 'audio sound',
    Music: 'music',
    Video: 'video',
    Player: 'player',
    Recorder: 'recorder',
    Graphics: 'graphics',
    RasterGraphics: 'image',
    VectorGraphics: 'vector drawing',
    '3DGraphics': '3d',
    Photography: 'photo',
    Viewer: 'viewer',
    Scanning: 'scanner',
    Development: 'development programming',
    IDE: 'ide code',
    Debugger: 'debugger',
    Office: 'office',
    Spreadsheet: 'spreadsheet',
    WordProcessor: 'word processor document',
    Presentation: 'presentation slides',
    Calendar: 'calendar',
    ContactManagement: 'contacts',
    Game: 'game games',
    Settings: 'settings',
    System: 'system',
    Monitor: 'monitor',
    Archiving: 'archive',
    Compression: 'archive',
    Network: 'network internet',
    FileTransfer: 'download transfer',
    P2P: 'torrent',
    Security: 'security',
    PackageManager: 'software packages',
    Maps: 'maps',
    Clock: 'clock',
    Documentation: 'help',
    Education: 'education',
    Science: 'science',
    Accessibility: 'accessibility',
    Utility: 'utility',
};

/** The search words for one desktop Categories value, or '' for none. */
function categoryWords(category) {
    return Object.prototype.hasOwnProperty.call(CATEGORY_WORDS, category) ? CATEGORY_WORDS[category] : '';
}

// Programs that start another program: their name says nothing about the app.
const WRAPPERS = new Set([
    'env', 'flatpak', 'snap', 'sh', 'bash', 'gapplication', 'gtk-launch',
    'python', 'python3', 'java', 'wine', 'pkexec', 'sudo',
]);
// The words of an Exec line: split at spaces, a double-quoted part is one
// word, and a backslash inside quotes takes the next character as it is.
function execWords(exec) {
    const words = [];
    let cur = '';
    let has = false;
    let quoted = false;
    const chars = Array.from(`${exec ?? ''}`);
    for (let i = 0; i < chars.length; i++) {
        const ch = chars[i];
        if (quoted && ch === '\\' && i + 1 < chars.length) {
            cur += chars[++i];
        } else if (ch === '"') {
            quoted = !quoted;
            has = true;
        } else if (!quoted && (ch === ' ' || ch === '\t')) {
            if (has) words.push(cur);
            cur = '';
            has = false;
        } else {
            cur += ch;
            has = true;
        }
    }
    if (has) words.push(cur);
    return words;
}
const baseName = (p) => p.slice(p.lastIndexOf('/') + 1);

/** The options of env with a word of their own after them. */
const ENV_TAKES = new Set(['-u', '--unset', '-C', '--chdir', '-a', '--argv0']);

/**
 * The program an Exec line starts, as a search word: "/usr/bin/ghostty --x"
 * gives "ghostty", a Flatpak line its --command. '' when there is none worth
 * matching.
 */
export function execName(exec) {
    const words = execWords(exec);
    let i = 0;
    if (words[i] !== undefined && baseName(words[i]) === 'env') {
        i++;
        // Its options and variables. The program comes after them.
        while (i < words.length && (words[i].startsWith('-') || words[i].includes('='))) {
            i += ENV_TAKES.has(words[i]) ? 2 : 1;
        }
    }
    if (i >= words.length) return '';
    const cmd = baseName(words[i]);
    if (cmd === 'flatpak') {
        const c = words.find((w) => w.startsWith('--command='));
        return c ? normalizeText(baseName(c.slice('--command='.length))) : '';
    }
    if (!cmd || cmd.startsWith('%') || WRAPPERS.has(cmd)) return '';
    return normalizeText(cmd);
}

/**
 * The part of a desktop id that names the app: "org.gnome.Ptyxis.desktop"
 * gives "ptyxis", "google-chrome.desktop" gives "google-chrome". The rest of a
 * reverse-DNS id ("org", "gnome") would match every app of that vendor.
 */
export function idWord(id) {
    let s = `${id ?? ''}`;
    if (s.endsWith('.desktop')) s = s.slice(0, -'.desktop'.length);
    const parts = s.split('.');
    return normalizeText(parts.length >= 3 ? parts[parts.length - 1] : s);
}

function cleanValues(values, max = MAX_FIELD_VALUES) {
    const out = [];
    for (const v of values) {
        if (typeof v !== 'string') continue;
        const n = Array.from(normalizeText(v).trim()).slice(0, MAX_VALUE_CHARS).join('').trim();
        if (n && !out.includes(n)) out.push(n);
        if (out.length >= max) break;
    }
    return out;
}

const listOf = (v) => (Array.isArray(v) ? v : v === undefined || v === null ? [] : [v]);

/**
 * The search fields of one app. `raw` holds what its desktop entry says, each a
 * string or a list (localised value and the plain one): { name, id, generic,
 * keywords, exec, categories, comment }, plus `alias`, other names that rank
 * like the id (an AppImage's file name). Put the name the user sees first: it
 * is the name results sort by.
 */
export function searchFields(raw) {
    const r = raw || {};
    const categories = listOf(r.categories).map((c) => categoryWords(`${c}`.trim())).filter(Boolean);
    return {
        n: cleanValues(listOf(r.name)),
        g: cleanValues(listOf(r.generic)),
        k: cleanValues(listOf(r.keywords)),
        x: cleanValues([execName(r.exec)]),
        c: cleanValues(categories),
        d: cleanValues(listOf(r.comment)),
        i: cleanValues([r.id ? idWord(r.id) : '', ...listOf(r.alias)]),
    };
}

/**
 * `v` checked and copied as search fields (from the grid's cache file), or null
 * when it is not one.
 */
export function cleanSearchFields(v) {
    if (!v || typeof v !== 'object' || Array.isArray(v)) return null;
    const out = {};
    for (const key of FIELD_KEYS) {
        const list = v[key];
        if (!Array.isArray(list) || list.length > MAX_FIELD_VALUES) return null;
        for (const s of list) {
            // A character may take two UTF-16 units.
            if (typeof s !== 'string' || s.length > 2 * MAX_VALUE_CHARS || s.includes('\0')) return null;
        }
        out[key] = [...list];
    }
    return out;
}

// The word lists the matcher needs, built once per fields object.
const prepared = new WeakMap();
function prepare(fields) {
    let p = prepared.get(fields);
    if (p) return p;
    const values = FIELD_KEYS.map((k) => (Array.isArray(fields[k]) ? fields[k] : []));
    const words = values.map((list, f) => {
        if (!FUZZY_FIELDS.includes(f)) return [];
        const seen = new Set();
        for (const v of f === NAME ? [...list, ...values[ID]] : list) {
            for (const w of v.split(WORD_SPLIT)) {
                if (Array.from(w).length >= FUZZY_MIN - 1) seen.add(w);
            }
        }
        return [...seen].map((w) => Array.from(w));
    });
    p = { values, words };
    prepared.set(fields, p);
    return p;
}

/** A query as the matcher takes it: normalised, with its words. */
export function parseQuery(query) {
    const phrase = normalizeText(query).trim().split(/\s+/).filter(Boolean).join(' ');
    const terms = phrase ? [...new Set(phrase.split(' '))] : [];
    return { phrase, terms, chars: terms.map((t) => Array.from(t)) };
}

// The character before UTF-16 index `i` of `s`.
function charBefore(s, i) {
    const lo = s.charCodeAt(i - 1);
    if (lo >= 0xdc00 && lo <= 0xdfff && i >= 2) return s.slice(i - 2, i);
    return s[i - 1];
}

// 0 when `value` starts with `term`, 1 when a word in it does, 2 when it is
// only inside a word, -1 when it is not there.
function placeOf(value, term) {
    let i = value.indexOf(term);
    if (i < 0) return -1;
    if (i === 0) return 0;
    while (i >= 0) {
        if (!isWordChar(charBefore(value, i))) return 1;
        i = value.indexOf(term, i + 1);
    }
    return 2;
}

// Whether a[0..al) and b[0..bl) are at most one edit apart: one letter added,
// dropped, changed, or two next to each other swapped.
function withinOneEdit(a, al, b, bl) {
    if (Math.abs(al - bl) > 1) return false;
    let i = 0;
    while (i < al && i < bl && a[i] === b[i]) i++;
    if (i === al && i === bl) return true;
    const same = (ai, bi, n) => {
        for (let k = 0; k < n; k++) if (a[ai + k] !== b[bi + k]) return false;
        return true;
    };
    if (al === bl) {
        if (same(i + 1, i + 1, al - i - 1)) return true;
        return i + 1 < al && a[i] === b[i + 1] && a[i + 1] === b[i] && same(i + 2, i + 2, al - i - 2);
    }
    if (al > bl) return same(i + 1, i, bl - i);
    return same(i, i + 1, al - i);
}

// Whether `term` is one typo away from `word`, or from its start as long as
// the term or one letter more ("termna" for "terminal"). A start one letter
// shorter would let "calc" match "cachy".
function typoMatch(term, word) {
    if (term[0] !== word[0]) return false;
    const n = term.length;
    if (withinOneEdit(term, n, word, word.length)) return true;
    for (let len = n; len <= n + 1 && len < word.length; len++) {
        if (withinOneEdit(term, n, word, len)) return true;
    }
    return false;
}

function termRank(p, term, chars, typos) {
    let best = NO_MATCH;
    for (const v of p.values[NAME]) {
        const at = placeOf(v, term);
        if (at === 0) return 1;
        if (at === 1) best = Math.min(best, 2);
        else if (at === 2) best = Math.min(best, 8);
    }
    for (const v of p.values[ID]) {
        const at = placeOf(v, term);
        if (at === 0 || at === 1) best = Math.min(best, 2);
        else if (at === 2) best = Math.min(best, 8);
    }
    for (let f = 1; f <= COMMENT && best > 2 + f; f++) {
        for (const v of p.values[f]) {
            const at = placeOf(v, term);
            if (at === 0 || at === 1) {
                best = Math.min(best, 2 + f);
                break;
            }
            if (at === 2 && SUBSTRING_FIELDS.includes(f)) best = Math.min(best, 8 + f);
        }
    }
    if (best !== NO_MATCH || !typos || chars.length < FUZZY_MIN) return best;
    for (let i = 0; i < FUZZY_FIELDS.length; i++) {
        const f = FUZZY_FIELDS[i];
        for (const w of p.words[f]) {
            if (typoMatch(chars, w)) return 12 + i;
        }
    }
    return NO_MATCH;
}

/**
 * How well `fields` match `query` (from parseQuery), lower is better, or -1
 * for no match. The rank (see the top of this file) times 256 plus the sum of
 * the word ranks. `typos` lets a word match one typo away.
 */
export function scoreFields(fields, query, { typos = false } = {}) {
    if (!fields || !query.terms.length) return -1;
    const p = prepare(fields);
    let worst = 0;
    let sum = 0;
    for (let i = 0; i < query.terms.length; i++) {
        const r = termRank(p, query.terms[i], query.chars[i], typos);
        if (r === NO_MATCH) return -1;
        worst = Math.max(worst, r);
        sum += r;
    }
    for (const v of p.values[NAME]) {
        if (v === query.phrase) return 0;
        if (worst > 1 && v.startsWith(query.phrase)) {
            worst = 1;
            sum = 0;
        }
    }
    return worst * 256 + Math.min(sum, 255);
}

/**
 * Whether `fields` match `query` (a string or a parseQuery result). Pass
 * `typos: true` when no item of the list matches without them (see
 * needsTypos).
 */
export function matchesQuery(fields, query, { typos = false } = {}) {
    const q = typeof query === 'string' ? parseQuery(query) : query;
    return scoreFields(fields, q, { typos }) >= 0;
}

/** Whether no item of `list` matches `query` without typos. */
export function needsTypos(list, query, fieldsOf = (a) => a.search) {
    const q = typeof query === 'string' ? parseQuery(query) : query;
    return q.terms.length > 0 && !list.some((a) => scoreFields(fieldsOf(a), q) >= 0);
}

/**
 * The apps matching `query`, best first. `fieldsOf(app)` gives an app's search
 * fields (default `app.search`); an app without any is left out. Typo matches
 * count only when nothing matches without them.
 */
export function rankApps(apps, query, { limit = Infinity, fieldsOf = (a) => a.search } = {}) {
    const q = typeof query === 'string' ? parseQuery(query) : query;
    if (!q.terms.length) return [];
    let hits = rankPass(apps, q, fieldsOf, false);
    if (!hits.length) hits = rankPass(apps, q, fieldsOf, true);
    hits.sort((x, y) => x.score - y.score || (x.key < y.key ? -1 : x.key > y.key ? 1 : 0));
    if (hits.length > limit) hits.length = limit;
    return hits.map((h) => h.a);
}

function rankPass(apps, q, fieldsOf, typos) {
    const hits = [];
    for (const a of apps) {
        const fields = fieldsOf(a);
        const score = scoreFields(fields, q, { typos });
        if (score >= 0) hits.push({ score, key: fields?.n?.[0] || '', a });
    }
    return hits;
}
