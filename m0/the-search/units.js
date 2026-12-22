// Unit and currency conversion for the search: "100 km", "30 c in f",
// "5 GiB to GB", "20 usd in eur".
//
// the-core has a Rust copy of these rules (m0/the-core/src/search/units.rs).
// Both read data/units.json and run the cases in
// tests/fixtures/units-cases.json, so a change here needs the same change
// there.
//
// Pure (no gi imports): the unit table and the exchange rates come in as
// arguments, so node tests can drive it.
//
// A query is a number, a unit, and optionally a connector word ("in", "to",
// "as", "into", "=", "->") with a second unit. Without the second unit the
// quantity converts to the unit's usual counterpart (the "to" field of the
// table): km to mi, °C to °F, GB to GiB. Currencies come from the ECB rates
// (rates.js) when the currency provider is on; EUR converts to USD by
// default, every other currency to EUR.

import { formatQuantity, readNumber, roundHalfAway } from './calc.js';

const CONNECTORS = new Set(['in', 'to', 'as', 'into', '=', '->', '→']);
const CURRENCY_SYMBOLS = { '$': 'USD', '€': 'EUR', '£': 'GBP', '¥': 'JPY' };
/** Longest query the converter looks at. */
export const MAX_QUERY = 128;

/** A unit name as the table lists it: lowercase, ² and ³ as 2 and 3, no dots, single spaces. */
function normalizeUnitName(s) {
    return `${s ?? ''}`
        .toLowerCase()
        .replaceAll('²', '2')
        .replaceAll('³', '3')
        .replaceAll('µ', 'u')
        .replaceAll('.', '')
        .replaceAll('° ', '°')
        .split(/\s+/)
        .filter(Boolean)
        .join(' ');
}

/** The lookup tables for data/units.json: { byName: Map(name -> unit), byId: Map(id -> unit) }. */
export function buildUnits(data) {
    const byName = new Map();
    const byId = new Map();
    for (const [category, list] of Object.entries(data?.categories ?? {})) {
        for (const u of list) {
            const unit = { ...u, category };
            byId.set(`${category}:${u.id}`, unit);
            for (const n of u.names) byName.set(normalizeUnitName(n), unit);
        }
    }
    return { byName, byId };
}

// The unit or currency `text` names, or null.
function resolve(text, units, rates) {
    const name = normalizeUnitName(text);
    if (!name) return null;
    const u = units.byName.get(name);
    if (u) return u;
    if (!rates) return null;
    const code = CURRENCY_SYMBOLS[name] ?? name.toUpperCase();
    if (code === 'EUR' || rates.rates.has(code)) {
        return { category: 'currency', id: code, symbol: code, to: code === 'EUR' ? 'USD' : 'EUR' };
    }
    return null;
}

/**
 * The number and unit text of a quantity query, or null:
 * { value, from, to } where `to` is null without a target unit.
 */
function parseQuantityQuery(query, dec = '.') {
    let s = `${query ?? ''}`.trim();
    if (!s || s.length > MAX_QUERY) return null;
    let sign = 1;
    if (s[0] === '-' || s[0] === '−') {
        sign = -1;
        s = s.slice(1);
    } else if (s[0] === '+') {
        s = s.slice(1);
    }
    // A currency symbol may come first: "$20", "€ 5".
    let prefix = '';
    if (CURRENCY_SYMBOLS[s[0]]) {
        prefix = s[0];
        s = s.slice(1).trimStart();
    }
    const n = readNumber(s, dec);
    if (!n) return null;
    let rest = s.slice(n.length)
        .replaceAll('->', ' -> ')
        .replaceAll('→', ' → ')
        .replaceAll('=', ' = ')
        .trim();
    if (prefix) rest = rest ? `${prefix} ${rest}` : prefix;
    if (!rest) return null;
    const words = rest.split(/\s+/);
    const value = sign * n.value;
    // The first connector that has a unit on both sides splits the query.
    for (let i = 1; i < words.length - 1; i++) {
        if (!CONNECTORS.has(words[i].toLowerCase())) continue;
        return { value, from: words.slice(0, i).join(' '), to: words.slice(i + 1).join(' '), split: i };
    }
    return { value, from: words.join(' '), to: null };
}

/**
 * The conversion `query` asks for, or null:
 * { value, unit, fromValue, fromUnit, category } where the units are table
 * entries (symbol, id). `rates` is null when currency conversion is off, else
 * { date, rates: Map(code -> units per euro) }.
 */
export function convert(query, units, { dec = '.', rates = null } = {}) {
    const q = parseQuantityQuery(query, dec);
    if (!q) return null;
    let from = resolve(q.from, units, rates);
    let to = null;
    if (q.to !== null) {
        to = resolve(q.to, units, rates);
        // "5 in in cm": the first "in" was the unit. A failed split means the
        // whole rest names one unit ("5 nautical miles").
        if (!from || !to) {
            from = resolve(`${q.from} ${q.to}`, units, rates);
            to = null;
            if (!from) return null;
        }
    }
    if (!from) return null;
    if (!to) {
        to = from.category === 'currency'
            ? resolve(from.to, units, rates)
            : units.byId.get(`${from.category}:${from.to}`);
        if (!to) return null;
    }
    if (to.category !== from.category) return null;
    let value;
    if (from.category === 'currency') {
        const rate = (c) => (c === 'EUR' ? 1 : rates.rates.get(c));
        value = (q.value / rate(from.id)) * rate(to.id);
    } else {
        const base = q.value * from.factor + from.offset;
        value = (base - to.offset) / to.factor;
    }
    if (!Number.isFinite(value) || Math.abs(value) > 1e300) return null;
    return { value, unit: to, fromValue: q.value, fromUnit: from, category: from.category };
}

/** An amount of money: two decimals from 1 up, four significant digits below 1. */
function formatMoney(v, dec = '.') {
    if (Math.abs(v) < 1 || Math.abs(v) >= 1e15) return formatQuantity(v, dec);
    const cents = roundHalfAway(v * 100);
    const sign = cents < 0 ? '-' : '';
    const a = Math.abs(cents);
    const s = `${sign}${Math.floor(a / 100)}.${String(a % 100).padStart(2, '0')}`;
    return dec === ',' ? s.replace('.', ',') : s;
}

/** "62.14 mi": a conversion's result as shown and copied. */
export function formatConversion(c, dec = '.') {
    const n = c.category === 'currency' ? formatMoney(c.value, dec) : formatQuantity(c.value, dec);
    return `${n} ${c.unit.symbol}`;
}

/** "100 km": what a conversion started from. */
export function formatSource(c, dec = '.') {
    const n = c.category === 'currency' ? formatMoney(c.fromValue, dec) : formatQuantity(c.fromValue, dec);
    return `${n} ${c.fromUnit.symbol}`;
}
