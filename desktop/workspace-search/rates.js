// European Central Bank reference rates for the search's currency conversion.
//
// fetch-rates.js downloads the ECB's daily XML and writes the rates to a small
// cache file in the format below. The launcher reads that file with
// parseRatesCache; workspace-core reads it with a Rust copy of the same rules
// (desktop/workspace-core/src/search/rates.rs). Both run the cases in
// tests/fixtures/rates-cases.json.
//
// Pure (no gi imports), so node tests can drive it.
//
// Cache file, at most MAX_CACHE_BYTES:
//   workspace-ecb-rates 1
//   date 2026-12-11
//   USD 1.0523
//   JPY 160.12
//   ...
// One currency per line: three capital letters, a space, the units of that
// currency one euro buys. Anything else makes the whole file invalid.

/** Fixed source of the rates. The query text never goes anywhere. */
export const ECB_URL = 'https://www.ecb.europa.eu/stats/eurofxref/eurofxref-daily.xml';
/** Largest ECB document parsed. The real one is about 1.5 KB. */
export const MAX_XML_BYTES = 64 * 1024;
/** Largest cache file read. */
export const MAX_CACHE_BYTES = 4096;
/** Most currencies kept. The ECB lists about 30. */
export const MAX_CURRENCIES = 64;
const HEADER = 'workspace-ecb-rates 1';

const DATE_RE = /^(\d{4})-(\d{2})-(\d{2})$/;
const CODE_RE = /^[A-Z]{3}$/;
const RATE_RE = /^\d{1,7}(\.\d{1,8})?$/;

/** Whether `s` is a real calendar date in YYYY-MM-DD form. */
export function validDate(s) {
    const m = DATE_RE.exec(`${s}`);
    if (!m) return false;
    const [y, mo, d] = [Number(m[1]), Number(m[2]), Number(m[3])];
    if (y < 1999 || y > 9999 || mo < 1 || mo > 12 || d < 1) return false;
    const leap = (y % 4 === 0 && y % 100 !== 0) || y % 400 === 0;
    const days = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][mo - 1];
    return d <= days;
}

function validRate(s) {
    if (!RATE_RE.test(s)) return null;
    const v = Number(s);
    return Number.isFinite(v) && v > 0 ? v : null;
}

/**
 * The rates in the ECB's eurofxref XML, or null when the document is not
 * what the ECB sends: { date, rates: Map(code -> rate), raw: Map(code -> rate
 * as written) }.
 *
 * Only Cube elements count. One carries the date (time='YYYY-MM-DD'), the
 * others a currency='XXX' and a rate='1.2345' attribute and nothing else.
 * No entities, no CDATA, no doctype, at most MAX_XML_BYTES.
 */
export function parseEcbXml(xml) {
    const text = `${xml ?? ''}`;
    if (!text || text.length > MAX_XML_BYTES) return null;
    const body = text.replace(/^<\?xml[^>]*\?>/, '');
    if (/<!|&/.test(body)) return null;
    // A tag without its end would be left out below, and its rate with it.
    if (/[<>]/.test(body.replace(/<\/?\s*[A-Za-z_][^<>]*>/g, ''))) return null;
    // A cut off download parses as a shorter list: only a complete document counts.
    if (!text.trimEnd().endsWith('</gesmes:Envelope>')) return null;
    let date = null;
    const rates = new Map();
    const raw = new Map();
    const tagRe = /<\s*([A-Za-z_][\w:.-]*)([^<>]*)>/g;
    for (const m of body.matchAll(tagRe)) {
        if (m[1] !== 'Cube') continue;
        const attrs = new Map();
        const attrRe = /\s+([A-Za-z_][\w-]*)\s*=\s*(?:'([^'<>]*)'|"([^"<>]*)")/gy;
        // Without a pattern that backtracks: a tag may have a million spaces.
        let inside = m[2].trimEnd();
        if (inside.endsWith('/')) inside = inside.slice(0, -1).trimEnd();
        let at = 0;
        let am;
        attrRe.lastIndex = 0;
        while ((am = attrRe.exec(inside)) !== null) {
            if (attrs.has(am[1])) return null;
            attrs.set(am[1], am[2] ?? am[3]);
            at = attrRe.lastIndex;
        }
        if (inside.slice(at).trim() !== '') return null;
        if (attrs.size === 0) continue;
        if (attrs.has('time')) {
            if (attrs.size !== 1 || date !== null || !validDate(attrs.get('time'))) return null;
            date = attrs.get('time');
            continue;
        }
        if (attrs.size !== 2 || !attrs.has('currency') || !attrs.has('rate')) return null;
        const code = attrs.get('currency');
        const rate = validRate(attrs.get('rate'));
        if (!CODE_RE.test(code) || code === 'EUR' || rate === null || rates.has(code)) return null;
        rates.set(code, rate);
        raw.set(code, attrs.get('rate'));
        if (rates.size > MAX_CURRENCIES) return null;
    }
    if (!date || rates.size === 0) return null;
    return { date, rates, raw };
}

/** The cache file for `parsed` (from parseEcbXml). Rates are written as the ECB sent them. */
export function formatRatesCache(parsed) {
    const lines = [HEADER, `date ${parsed.date}`];
    for (const [code, rate] of parsed.rates) lines.push(`${code} ${parsed.raw?.get(code) ?? rate}`);
    return `${lines.join('\n')}\n`;
}

/** The rates in a cache file, or null when the file is not exactly the cache format. */
export function parseRatesCache(text) {
    const s = `${text ?? ''}`;
    if (!s || s.length > MAX_CACHE_BYTES) return null;
    const lines = s.split('\n');
    if (lines[lines.length - 1] === '') lines.pop();
    if (lines.length < 3 || lines[0] !== HEADER) return null;
    const dm = /^date (\S+)$/.exec(lines[1]);
    if (!dm || !validDate(dm[1])) return null;
    const rates = new Map();
    for (const line of lines.slice(2)) {
        const parts = line.split(' ');
        if (parts.length !== 2 || !CODE_RE.test(parts[0]) || parts[0] === 'EUR' || rates.has(parts[0])) return null;
        const rate = validRate(parts[1]);
        if (rate === null) return null;
        rates.set(parts[0], rate);
        if (rates.size > MAX_CURRENCIES) return null;
    }
    return { date: dm[1], rates };
}

/** Whole days from the rates' date to `now` (a Date), or Infinity for a bad date. */
export function ageDays(date, now) {
    if (!validDate(date)) return Infinity;
    const [y, m, d] = date.split('-').map(Number);
    const then = Date.UTC(y, m - 1, d);
    const today = Date.UTC(now.getUTCFullYear(), now.getUTCMonth(), now.getUTCDate());
    return Math.floor((today - then) / 86400000);
}
