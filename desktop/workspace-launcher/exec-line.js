// Desktop Entry `Exec` parsing: turn an Exec value into the argv to spawn, per
// the Desktop Entry spec (exec-variables). Same rules as workspace-core's
// `appsearch::exec_argv`; keep the two in step.
//
// Every expanded value lands in an argument of its own and no shell ever reads
// the result, so a file name, URL or `Name=` with shell metacharacters stays
// text. Malformed input throws an ExecError.
//
// Pure JS with no gi imports, so the tests run under plain gjs.

// Why an Exec line was refused. `kind` is one of: 'empty',
// 'unterminated-quote', 'trailing-backslash', 'equals-in-program'.
export class ExecError extends Error {
    constructor(kind, message) {
        super(message);
        this.name = 'ExecError';
        this.kind = kind;
    }
}

// How a character of a split argument was written in the Exec line.
const PLAIN = 0; // bare text: a `%` here starts a field code
const QUOTED = 1; // inside double or single quotes
const ESCAPED = 2; // escaped with a backslash outside quotes: never a field code

// Undo the escapes every desktop entry string value carries (`\s`, `\n`, `\t`,
// `\r`, `\\`). The spec applies these before the quoting rules. GKeyFile, and
// so Gio.DesktopAppInfo.get_commandline(), has already done this; only a value
// read straight from the file needs it. Any other `\x` stays as written.
export function unescapeStringValue(v) {
    const map = { s: ' ', n: '\n', t: '\t', r: '\r', '\\': '\\' };
    let out = '';
    const chars = [...String(v)];
    for (let i = 0; i < chars.length; i++) {
        const c = chars[i];
        if (c !== '\\') {
            out += c;
            continue;
        }
        const n = chars[i + 1];
        if (n === undefined) {
            out += '\\';
        } else {
            out += n in map ? map[n] : `\\${n}`;
            i++;
        }
    }
    return out;
}

// Split an (already unescaped) Exec value into words of [char, kind] pairs.
// Inside double quotes `\"`, `` \` ``, `\$` and `\\` stand for the character
// itself; any other backslash stays literal. Single quotes and a backslash
// outside quotes follow POSIX shell rules, as GLib accepts them too. Every
// other character, `;`, `|`, `$` and backticks included, is plain text.
function splitExec(exec) {
    const words = [];
    let cur = null;
    const word = () => (cur ??= { chars: [], quoted: false });
    const chars = [...exec];
    let i = 0;
    while (i < chars.length) {
        const c = chars[i++];
        if (c === ' ' || c === '\t' || c === '\n' || c === '\r') {
            if (cur) words.push(cur);
            cur = null;
        } else if (c === '"') {
            const w = word();
            w.quoted = true;
            for (;;) {
                if (i >= chars.length) throw new ExecError('unterminated-quote', 'Exec has an unterminated quote');
                const q = chars[i++];
                if (q === '"') break;
                if (q === '\\') {
                    if (i >= chars.length) throw new ExecError('unterminated-quote', 'Exec has an unterminated quote');
                    const e = chars[i++];
                    if (e === '"' || e === '`' || e === '$' || e === '\\') {
                        w.chars.push([e, QUOTED]);
                    } else {
                        w.chars.push(['\\', QUOTED], [e, QUOTED]);
                    }
                } else {
                    w.chars.push([q, QUOTED]);
                }
            }
        } else if (c === "'") {
            const w = word();
            w.quoted = true;
            for (;;) {
                if (i >= chars.length) throw new ExecError('unterminated-quote', 'Exec has an unterminated quote');
                const q = chars[i++];
                if (q === "'") break;
                w.chars.push([q, QUOTED]);
            }
        } else if (c === '\\') {
            if (i >= chars.length) throw new ExecError('trailing-backslash', 'Exec ends in a lone backslash');
            word().chars.push([chars[i++], ESCAPED]);
        } else {
            word().chars.push([c, PLAIN]);
        }
    }
    if (cur) words.push(cur);
    return words;
}

// Expand the field codes of one word into zero or more arguments, pushed onto
// `out`. Returns NONE, ONE when the word expanded %f or %u, or ALL when it was
// a lone %F or %U.
//
// A word that is exactly `%F` or `%U` becomes one argument per item, and
// exactly `%i` becomes `--icon <Icon>`. A code that stands alone and expands to
// nothing drops the argument. Inside a longer word `%f`/`%F` take the first
// file, `%u`/`%U` the first URL, `%c` the name, `%k` the location, `%i`
// nothing. A quoted word that is one code and nothing else, such as `"%f"`,
// expands as the bare code would, unless the argument before it is an option
// cluster with `c` in it (`-c`, `-lc`). There `sh -c "%f"` would hand a file
// name such as `$(rm -rf ~)` to the shell as its script, so the word is quoted
// text like any other. In quoted text only `%%` expands: the spec leaves the
// rest undefined there, and `sh -c "open %f"` is where a hostile file name
// would run. Such a code does not count as a file code, so the caller appends
// the files as arguments of their own, and the quoted word stays an argument
// even when nothing is left of it, so `sh -c "%f"` never becomes `sh -c <file>`.
//
// Like GIO, a `%` followed by a letter the spec does not define is dropped
// together with that letter, so `a%20b` becomes `a0b`. A `%` that ends a word
// stays as written.
const NONE = 0;
const ONE = 1;
const ALL = 2;

// `-c`, `-lc`, `-ec`: the option that makes a shell (or python) run the next
// argument as code.
const SCRIPT_FLAG = /^-[A-Za-z]*c[A-Za-z]*$/;
export function isScriptFlag(arg) {
    return SCRIPT_FLAG.test(String(arg ?? ''));
}

function expandWord(w, v, out) {
    const urls = v.urls.length ? v.urls : v.files;
    let ch = w.chars;
    // `"%f"` reads as `%f`, except right after `-c`. A backslash-escaped `%` is
    // never a code.
    if (ch.length === 2 && ch[0][0] === '%' && ch[0][1] !== ESCAPED && ch[1][1] !== ESCAPED &&
        !isScriptFlag(out.at(-1)))
        ch = [['%', PLAIN], [ch[1][0], PLAIN]];
    if (ch.length === 2 && ch[0][0] === '%' && ch[0][1] === PLAIN && ch[1][1] === PLAIN) {
        const code = ch[1][0];
        if (code === 'F') {
            out.push(...v.files);
            return ALL;
        }
        if (code === 'U') {
            out.push(...urls);
            return ALL;
        }
        if (code === 'i') {
            if (v.icon) out.push('--icon', v.icon);
            return NONE;
        }
    }
    let arg = '';
    let targets = NONE;
    // Whether the word has text of its own beyond field codes. A quoted word
    // stays an argument even when it ends up empty, unless it was a lone code
    // read as bare above.
    let literal = w.quoted && ch === w.chars;
    for (let i = 0; i < ch.length; i++) {
        const [c, kind] = ch[i];
        if (c !== '%' || kind === ESCAPED) {
            arg += c;
            literal = true;
            continue;
        }
        if (i + 1 >= ch.length) {
            arg += '%';
            literal = true;
            break;
        }
        const code = ch[++i][0];
        let value;
        switch (code) {
        case '%':
            literal = true;
            value = '%';
            break;
        case 'f': case 'F':
            value = v.files[0] ?? null;
            break;
        case 'u': case 'U':
            value = urls[0] ?? null;
            break;
        case 'c':
            value = v.name;
            break;
        case 'k':
            value = v.location;
            break;
        default:
            // %i: two arguments have no place inside a longer word. The
            // deprecated codes, which the spec says to drop, and codes it does
            // not define, which GIO drops too.
            value = null;
        }
        if (kind === QUOTED && code !== '%') continue;
        if ('fFuU'.includes(code)) targets = ONE;
        if (value) arg += value;
    }
    if (literal || arg !== '') out.push(arg);
    return targets;
}

// Parse an Exec value that GKeyFile has already unescaped (what
// Gio.DesktopAppInfo.get_commandline() returns). `values`:
//   files    local paths, for %f %F (and %u %U when `urls` is empty)
//   urls     URLs, for %u %U
//   icon     the Icon value, for %i
//   name     the translated Name, for %c
//   location the .desktop file's path, for %k
// Returns { argv, targets, perTarget }. `targets` says whether the line
// expanded a file or URL code, so a caller can append files GIO-style when it
// did not. `perTarget` says the line has only %f or %u, which take one item:
// to open several, the caller starts the app once per item, as GIO does.
// Throws ExecError on malformed input.
export function parseExec(exec, values = {}) {
    const v = {
        files: Array.isArray(values.files) ? values.files.map(String) : [],
        urls: Array.isArray(values.urls) ? values.urls.map(String) : [],
        icon: values.icon ? String(values.icon) : null,
        name: values.name ? String(values.name) : null,
        location: values.location ? String(values.location) : null,
    };
    const argv = [];
    let targets = NONE;
    for (const w of splitExec(String(exec ?? ''))) targets = Math.max(targets, expandWord(w, v, argv));
    if (argv.length === 0 || argv[0] === '') throw new ExecError('empty', 'Exec names no program');
    if (argv[0].includes('=')) throw new ExecError('equals-in-program', "Exec program name contains '='");
    return { argv, targets: targets !== NONE, perTarget: targets === ONE };
}

// parseExec's argv alone.
export function execArgv(exec, values = {}) {
    return parseExec(exec, values).argv;
}
