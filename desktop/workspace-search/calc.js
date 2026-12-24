// The search calculator: arithmetic typed into the overview or the launcher.
//
// workspace-core has a Rust copy of these rules (desktop/workspace-core/src/search/calc.rs).
// Both run the cases in tests/fixtures/calc-cases.json, so a change here needs
// the same change there.
//
// Pure (no gi imports), so node tests can drive it. Nothing here evaluates
// text as code: a tokenizer and a recursive descent parser compute the value
// directly.
//
// Grammar, loosest first:
//   expr    := term (('+' | '-') term)*
//   term    := unary (('*' | '/' | '%') unary | unary after a name or '(')*
//   unary   := ('-' | '+') unary | power
//   power   := postfix ('^' unary)?           right associative, so 2^3^2 = 2^9
//   postfix := primary '%'*                   '%' at the end of an operand is percent
//   primary := number | constant | function unary | '(' expr ')'
// "a + b%" and "a - b%" add or take b percent of a. '%' between two operands
// is the remainder. Functions take radians.

/** Longest query the calculator looks at. */
export const MAX_INPUT = 256;
/** Most tokens in one expression. */
export const MAX_TOKENS = 128;
/** Deepest nesting of parentheses, unary signs and function calls. */
export const MAX_DEPTH = 32;
/** Results larger than this are dropped as overflow. */
export const MAX_MAGNITUDE = 1e300;
/** Longest number literal. */
const MAX_LITERAL = 64;

const FUNCTIONS = new Set(['sqrt', 'sin', 'cos', 'tan', 'log', 'ln', 'abs', 'round']);
const CONSTANTS = { pi: Math.PI, e: Math.E };

// Languages that write a decimal comma. The Rust copy has the same list.
const COMMA_LANGS = new Set([
    'af', 'az', 'be', 'bg', 'bs', 'ca', 'cs', 'da', 'de', 'el', 'es', 'et', 'eu', 'fi', 'fr', 'gl',
    'hr', 'hu', 'id', 'is', 'it', 'ka', 'kk', 'ky', 'lt', 'lv', 'mk', 'mn', 'nb', 'nl', 'nn', 'no',
    'pl', 'pt', 'ro', 'ru', 'sk', 'sl', 'sq', 'sr', 'sv', 'tr', 'uk', 'uz', 'vi',
]);

/**
 * The decimal separator for a locale name such as "de_DE.UTF-8": ',' for the
 * languages that write a decimal comma, '.' otherwise.
 */
export function decimalSeparatorFor(locale) {
    const lang = `${locale ?? ''}`.split(/[_.@]/)[0].toLowerCase();
    return COMMA_LANGS.has(lang) ? ',' : '.';
}

/** The locale that decides number formatting: LC_ALL, then LC_NUMERIC, then LANG. */
export function numericLocale(getenv) {
    for (const k of ['LC_ALL', 'LC_NUMERIC', 'LANG']) {
        const v = getenv(k);
        if (v) return v;
    }
    return '';
}

class CalcError extends Error {}

const isDigit = (c) => c >= '0' && c <= '9';
const isLetter = (c) => (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z');

/**
 * The value of a number literal made of digits, '.' and ',', or null when it
 * is not a well formed number. A single separator is the decimal point,
 * except that a separator other than the locale's with exactly three digits
 * after it groups thousands ("1,000" is 1000 in English and 1 in German).
 * Two different separators: the last one is the decimal point. The same one
 * twice or more: thousands groups.
 */
export function parseNumberLiteral(raw, dec = '.') {
    const v = Number(plainLiteral(`${raw}`, dec) ?? NaN);
    return Number.isFinite(v) ? v : null;
}

/** The same number without groups and with '.' as the decimal point, or null. */
function plainLiteral(s, dec) {
    if (!s || s.length > MAX_LITERAL) return null;
    if (!/^[0-9.,]+$/.test(s)) return null;
    const dots = s.split('.').length - 1;
    const commas = s.split(',').length - 1;
    let decimalSep = null;
    let groupSep = null;
    if (dots === 0 && commas === 0) {
        // plain digits
    } else if (dots > 0 && commas > 0) {
        decimalSep = s.lastIndexOf('.') > s.lastIndexOf(',') ? '.' : ',';
        groupSep = decimalSep === '.' ? ',' : '.';
        if ((decimalSep === '.' ? dots : commas) !== 1) return null;
    } else {
        const sep = dots > 0 ? '.' : ',';
        const count = dots + commas;
        if (count > 1) {
            groupSep = sep;
        } else {
            const at = s.indexOf(sep);
            const after = s.length - at - 1;
            // Nobody groups after a zero: 0.125 is an eighth in every locale.
            if (sep !== dec && after === 3 && at > 0 && !s.startsWith('0')) groupSep = sep;
            else decimalSep = sep;
        }
    }
    let intPart = s;
    let fracPart = '';
    if (decimalSep) {
        const at = s.lastIndexOf(decimalSep);
        intPart = s.slice(0, at);
        fracPart = s.slice(at + 1);
        if (fracPart === '' || !/^[0-9]+$/.test(fracPart)) return null;
    }
    if (groupSep) {
        const groups = intPart.split(groupSep);
        if (groups[0].length < 1 || groups[0].length > 3 || groups[0][0] === '0') return null;
        for (let i = 1; i < groups.length; i++) {
            if (groups[i].length !== 3) return null;
        }
        intPart = groups.join('');
    }
    if (!/^[0-9]*$/.test(intPart)) return null;
    if (intPart === '' && fracPart === '') return null;
    return `${intPart || '0'}${fracPart ? `.${fracPart}` : ''}`;
}

/**
 * The number literal at the start of `s` (digits, '.', ',' and an exponent
 * such as "e5"), as { value, length }, or null.
 */
export function readNumber(s, dec = '.') {
    let i = 0;
    while (i < s.length && (isDigit(s[i]) || s[i] === '.' || s[i] === ',')) i++;
    if (i === 0) return null;
    let text = plainLiteral(s.slice(0, i), dec);
    if (text === null) return null;
    // An exponent: e or E, an optional sign, then digits. "2e" alone is 2 times e.
    if (i < s.length && (s[i] === 'e' || s[i] === 'E')) {
        let j = i + 1;
        if (j < s.length && (s[j] === '+' || s[j] === '-')) j++;
        const start = j;
        while (j < s.length && isDigit(s[j])) j++;
        if (j > start) {
            if (j - start > 4) return null;
            // Read as one number: 10 ** -324 alone is 0, 1000e-324 is not.
            text += `e${s[i + 1] === '-' ? '-' : ''}${s.slice(start, j)}`;
            i = j;
        }
    }
    const value = Number(text);
    return Number.isFinite(value) ? { value, length: i } : null;
}

// Characters typed for an operator, and the operator they mean.
const OP_CHARS = { '+': '+', '-': '-', '−': '-', '*': '*', '×': '*', '/': '/', '÷': '/', '^': '^', '%': '%' };

/** The tokens of `s`: { t: 'num'|'op'|'('|')'|'name', v }. Throws CalcError. */
export function tokenize(s, dec = '.') {
    const out = [];
    let i = 0;
    while (i < s.length) {
        const c = s[i];
        if (c === ' ' || c === '\t') {
            i++;
            continue;
        }
        if (out.length >= MAX_TOKENS) throw new CalcError('too long');
        if (isDigit(c) || ((c === '.' || c === ',') && i + 1 < s.length && isDigit(s[i + 1]))) {
            const n = readNumber(s.slice(i), dec);
            if (!n) throw new CalcError('bad number');
            out.push({ t: 'num', v: n.value });
            i += n.length;
            continue;
        }
        if (c === '*' && s[i + 1] === '*') {
            out.push({ t: 'op', v: '^' });
            i += 2;
            continue;
        }
        if (OP_CHARS[c]) {
            out.push({ t: 'op', v: OP_CHARS[c] });
            i++;
            continue;
        }
        if (c === '(' || c === ')') {
            out.push({ t: c });
            i++;
            continue;
        }
        if (c === 'π') {
            out.push({ t: 'name', v: 'pi' });
            i++;
            continue;
        }
        if (isLetter(c)) {
            let j = i;
            while (j < s.length && isLetter(s[j])) j++;
            const name = s.slice(i, j).toLowerCase();
            if (!FUNCTIONS.has(name) && !Object.hasOwn(CONSTANTS, name)) throw new CalcError('unknown name');
            out.push({ t: 'name', v: name });
            i = j;
            continue;
        }
        throw new CalcError('unexpected character');
    }
    return out;
}

const check = (v) => {
    if (!Number.isFinite(v) || Math.abs(v) > MAX_MAGNITUDE) throw new CalcError('out of range');
    return v;
};

// Round half away from zero, as Rust's f64::round does.
export const roundHalfAway = (v) => Math.sign(v) * Math.round(Math.abs(v));

// No double is exactly pi, so sin(pi) comes out as 1.2e-16. A result that small
// next to its angle is 0. The limit keeps the results of huge angles.
const wave = (v, x) => (Math.abs(v) <= Math.min(Math.abs(x) * Number.EPSILON, 1e-9) ? 0 : v);

function applyFunction(name, x) {
    switch (name) {
    case 'sqrt': return Math.sqrt(x);
    case 'sin': return wave(Math.sin(x), x);
    case 'cos': return wave(Math.cos(x), x);
    case 'tan': return wave(Math.tan(x), x);
    case 'log': return Math.log10(x);
    case 'ln': return Math.log(x);
    case 'abs': return Math.abs(x);
    case 'round': return roundHalfAway(x);
    default: throw new CalcError('unknown function');
    }
}

class Parser {
    constructor(tokens) {
        this.toks = tokens;
        this.pos = 0;
        this.depth = 0;
        // Whether anything was computed: an operator, a function or a percent.
        this.computed = false;
    }

    peek(k = 0) { return this.toks[this.pos + k]; }

    isOp(tok, v) { return tok && tok.t === 'op' && tok.v === v; }

    enter() {
        if (++this.depth > MAX_DEPTH) throw new CalcError('too deep');
    }

    // Whether `tok` can start an operand (for implicit multiplication and to
    // tell percent from remainder).
    startsOperand(tok) {
        return !!tok && (tok.t === 'num' || tok.t === 'name' || tok.t === '(');
    }

    expr() {
        this.enter();
        let { v } = this.term();
        for (;;) {
            const tok = this.peek();
            if (!this.isOp(tok, '+') && !this.isOp(tok, '-')) break;
            this.pos++;
            const r = this.term();
            this.computed = true;
            const sign = tok.v === '+' ? 1 : -1;
            v = check(r.pct ? v * (1 + sign * r.v) : v + sign * r.v);
        }
        this.depth--;
        return v;
    }

    // { v, pct }: pct is true when the term is one operand with a '%' after it.
    term() {
        let first = this.unary();
        let v = first.v;
        let pct = first.pct;
        for (;;) {
            const tok = this.peek();
            let op = null;
            if (this.isOp(tok, '*') || this.isOp(tok, '/') || this.isOp(tok, '%')) {
                op = tok.v;
                this.pos++;
            } else if (tok && (tok.t === 'name' || tok.t === '(')) {
                op = '*';
            } else {
                break;
            }
            const r = this.unary().v;
            this.computed = true;
            pct = false;
            if (op === '*') v = check(v * r);
            else if (op === '/') {
                if (r === 0) throw new CalcError('division by zero');
                v = check(v / r);
            } else {
                if (r === 0) throw new CalcError('division by zero');
                v = check(v % r);
            }
        }
        return { v, pct };
    }

    unary() {
        const tok = this.peek();
        if (this.isOp(tok, '-') || this.isOp(tok, '+')) {
            this.enter();
            this.pos++;
            const r = this.unary();
            this.depth--;
            return { v: tok.v === '-' ? -r.v : r.v, pct: false };
        }
        return this.power();
    }

    power() {
        const base = this.postfix();
        if (this.isOp(this.peek(), '^')) {
            this.pos++;
            this.enter();
            const exp = this.unary().v;
            this.depth--;
            this.computed = true;
            return { v: check(base.v ** exp), pct: false };
        }
        return base;
    }

    postfix() {
        let v = this.primary();
        let pct = false;
        while (this.isOp(this.peek(), '%') && !this.startsOperand(this.peek(1))) {
            this.pos++;
            v = check(v / 100);
            pct = true;
            this.computed = true;
        }
        return { v, pct };
    }

    primary() {
        const tok = this.peek();
        if (!tok) throw new CalcError('missing operand');
        if (tok.t === 'num') {
            this.pos++;
            return tok.v;
        }
        if (tok.t === '(') {
            this.pos++;
            const v = this.expr();
            if (!this.peek() || this.peek().t !== ')') throw new CalcError('missing )');
            this.pos++;
            return v;
        }
        if (tok.t === 'name') {
            this.pos++;
            if (Object.hasOwn(CONSTANTS, tok.v)) return CONSTANTS[tok.v];
            this.enter();
            // sqrt(9)^2 squares the root, sqrt 9^2 takes the root of 81.
            const arg = this.peek()?.t === '(' ? this.primary() : this.unary().v;
            this.depth--;
            this.computed = true;
            return check(applyFunction(tok.v, arg));
        }
        throw new CalcError('unexpected token');
    }
}

/**
 * The value of the arithmetic in `input`, or null when `input` is not
 * arithmetic (no operator or function, an unknown word) or has no finite
 * value (division by zero, a square root of a negative number, overflow).
 * Never throws.
 */
export function evaluate(input, dec = '.') {
    const s = `${input ?? ''}`.trim();
    if (!s || s.length > MAX_INPUT) return null;
    try {
        const tokens = tokenize(s, dec);
        if (!tokens.length) return null;
        const p = new Parser(tokens);
        const v = p.expr();
        if (p.pos !== tokens.length) return null;
        if (!p.computed) return null;
        return Number.isFinite(v) ? (Object.is(v, -0) ? 0 : v) : null;
    } catch (e) {
        if (e instanceof CalcError || e instanceof RangeError) return null;
        throw e;
    }
}

// `v` in plain decimal digits (shortest round trip), or in "1.5e20" form
// outside [1e-6, 1e15). `digits` is the number of significant digits kept.
function formatSignificant(v, digits) {
    if (v === 0 || Object.is(v, -0)) return '0';
    const a = Math.abs(v);
    if (a >= 1e15 || a < 1e-6) {
        const [m, e] = v.toExponential(digits - 1).split('e');
        const mant = m.includes('.') ? m.replace(/0+$/, '').replace(/\.$/, '') : m;
        return `${mant}e${Number(e)}`;
    }
    const rounded = Number(v.toPrecision(digits));
    if (Math.abs(rounded) >= 1e15) return formatSignificant(rounded, digits);
    return String(rounded);
}

/**
 * A calculator result, with the locale's decimal separator: up to 10 significant
 * digits. A long number keeps its whole part and two decimals, up to the 15
 * digits that a double has: 2^34 is 17179869184, not 17179869180.
 */
export function formatNumber(v, dec = '.') {
    const a = Math.abs(v);
    const whole = a < 1e15 ? String(Math.trunc(a)).length : 0;
    const s = formatSignificant(v, Math.min(15, Math.max(10, whole + 2)));
    return dec === ',' ? s.replace('.', ',') : s;
}

/** From here up a double can't tell all hundredths apart. */
export const HUNDREDTHS_END = 9e13;

/**
 * A converted quantity: two decimals from 1 up, none from 9e13 up, four
 * significant digits below 1, with the locale's decimal separator.
 */
export function formatQuantity(v, dec = '.') {
    let s;
    const a = Math.abs(v);
    if (a >= HUNDREDTHS_END && a < 1e15) s = String(roundHalfAway(v));
    else if (a >= 1 && a < 1e15) s = String(roundHalfAway(v * 100) / 100);
    else s = formatSignificant(v, 4);
    if (s === '-0') s = '0';
    return dec === ',' ? s.replace('.', ',') : s;
}
