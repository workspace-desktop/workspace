// node desktop/workspace-search/tests/calc.test.js
//
// The search calculator and unit converter: the shared cases in
// fixtures/calc-cases.json and fixtures/units-cases.json (workspace-core runs them
// too), plus locale detection, limits and round trips.
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import {
    decimalSeparatorFor, evaluate, formatNumber, formatQuantity, MAX_DEPTH, numericLocale, parseNumberLiteral,
} from '../calc.js';
import { buildUnits, convert, formatConversion, formatSource } from '../units.js';
import { check, finish } from './harness.js';

const here = dirname(fileURLToPath(import.meta.url));
const read = (p) => JSON.parse(readFileSync(join(here, p), 'utf8'));

for (const c of read('fixtures/calc-cases.json').cases) {
    const v = evaluate(c.input, c.dec);
    const got = v === null ? null : formatNumber(v, c.dec);
    check(`calc ${JSON.stringify(c.input.slice(0, 40))} (${c.dec})`, got === c.result, `got ${got}, want ${c.result}`);
}

const units = buildUnits(JSON.parse(readFileSync(join(here, '..', 'data', 'units.json'), 'utf8')));
const uc = read('fixtures/units-cases.json');
const rates = { date: uc.rates.date, rates: new Map(Object.entries(uc.rates.rates)) };
for (const c of uc.cases) {
    const r = convert(c.input, units, { dec: c.dec, rates: c.currency ? rates : null });
    const got = r ? `${formatSource(r, c.dec)} = ${formatConversion(r, c.dec)}` : null;
    check(`units ${JSON.stringify(c.input)} (${c.dec})`, got === c.result, `got ${got}, want ${c.result}`);
}

// Locale.
check('de uses a comma', decimalSeparatorFor('de_DE.UTF-8') === ',');
check('en uses a point', decimalSeparatorFor('en_US.UTF-8') === '.');
check('C uses a point', decimalSeparatorFor('C') === '.');
check('pt_BR uses a comma', decimalSeparatorFor('pt_BR') === ',');
check('LC_ALL wins', numericLocale((k) => ({ LC_ALL: 'fr_FR', LANG: 'en_US' })[k]) === 'fr_FR');
check('LANG is the fallback', numericLocale((k) => ({ LANG: 'de_AT.UTF-8' })[k]) === 'de_AT.UTF-8');
check('comma output', formatNumber(2.5, ',') === '2,5' && formatQuantity(62.137, ',') === '62,14');

// Number literals.
check('1,000 groups in English', parseNumberLiteral('1,000', '.') === 1000);
check('1,000 is one in German', parseNumberLiteral('1,000', ',') === 1);
check('mixed separators', parseNumberLiteral('1,234,567.5', '.') === 1234567.5);
check('bad groups', parseNumberLiteral('12,34,567', '.') === null);
check('trailing separator', parseNumberLiteral('5.', '.') === null);

// Limits: none of these may throw, all give no result.
const deep = `${'('.repeat(MAX_DEPTH + 5)}1${')'.repeat(MAX_DEPTH + 5)}`;
check('deep nesting refused', evaluate(deep) === null);
check('long minus chain refused', evaluate(`${'-'.repeat(500)}1+1`) === null);
check('long input refused', evaluate(`1+${'1'.repeat(400)}`) === null);
check('huge power refused', evaluate('9^9^9') === null);
check('nan refused', evaluate('sqrt(-4)+1') === null);
check('tan overflow handled', evaluate('tan(pi/2)') === null || Number.isFinite(evaluate('tan(pi/2)')));
let threw = false;
try {
    for (const q of ['((', '))', '^^', '%%%', '1e99999*1', '.,.', '1..2', 'sqrt', 'sin()', '2^', '()', '1%%2']) evaluate(q);
} catch (e) {
    threw = true;
}
check('garbage never throws', !threw);

// Unit round trips: a -> b -> a returns the start value.
const trips = [['km', 'mi'], ['kg', 'lb'], ['l', 'gal'], ['c', 'f'], ['f', 'k'], ['ha', 'ac'], ['GiB', 'MB'], ['mph', 'kmh'], ['h', 's']];
for (const [a, b] of trips) {
    for (const v of [1, 37.5, -12, 1000]) {
        const there = convert(`${v} ${a} in ${b}`, units);
        const back = there && convert(`${there.value} ${b} in ${a}`, units);
        check(`round trip ${v} ${a} via ${b}`, back && Math.abs(back.value - v) < 1e-9 * Math.max(1, Math.abs(v)));
    }
}
// Temperature offsets.
check('0 c is 32 f', Math.abs(convert('0 c in f', units).value - 32) < 1e-9);
check('100 c is 212 f', Math.abs(convert('100 c in f', units).value - 212) < 1e-9);
check('-273.15 c is 0 k', Math.abs(convert('-273.15 c in k', units).value) < 1e-9);
check('mass and length do not mix', convert('5 kg in m', units) === null);
check('currency off gives nothing', convert('5 usd', units) === null);

// Speed: a keystroke's worth of work stays far under a millisecond.
// The fastest round, so that a busy computer does not count.
let perPair = Infinity;
for (let r = 0; r < 20; r++) {
    const t0 = process.hrtime.bigint();
    for (let i = 0; i < 50; i++) {
        evaluate('(12.5*7+sqrt 2)/3^2');
        convert('100 km in mi', units);
    }
    perPair = Math.min(perPair, Number(process.hrtime.bigint() - t0) / 1e6 / 50);
}
check(`calc + convert ${perPair.toFixed(4)} ms per keystroke`, perPair < 0.5);

finish();
