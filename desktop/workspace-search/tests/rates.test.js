// node desktop/workspace-search/tests/rates.test.js
//
// ECB XML parsing (fixtures/ecb-cases.json, including malformed downloads) and the
// rates cache format (fixtures/rates-cases.json, which workspace-core runs too).
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { ageDays, formatRatesCache, parseEcbXml, parseRatesCache, validDate } from '../rates.js';
import { check, finish } from './harness.js';

const here = dirname(fileURLToPath(import.meta.url));
const ecb = JSON.parse(readFileSync(join(here, 'fixtures', 'ecb-cases.json'), 'utf8')).cases;

for (const c of ecb) {
    const p = parseEcbXml(c.xml);
    const ok = c.date === null ? p === null : p !== null && p.date === c.date && p.rates.size === c.count;
    check(`ecb ${c.name}`, ok);
}
const goodXml = ecb[0].xml;
const good = parseEcbXml(goodXml);
check('good USD', good?.rates.get('USD') === 1.0523);
const filler = ' '.repeat(70 * 1024);
check('oversized document refused', parseEcbXml(goodXml.replace('<Cube>', `<Cube>${filler}`)) === null);
const extra = Array.from({ length: 70 }, (_, i) =>
    `<Cube currency='A${String.fromCharCode(65 + Math.floor(i / 26))}${String.fromCharCode(65 + (i % 26))}' rate='1'/>`).join('');
check('too many currencies refused', parseEcbXml(goodXml.replace("<Cube currency='USD'", `${extra}<Cube currency='USD'`)) === null);
check('a tag without its end refused', parseEcbXml(goodXml.replace(/(<Cube currency='JPY'[^<>]*?)\/?>/, '$1')) === null);
const spaces = goodXml.replace('<Cube>', `<Cube${' '.repeat(60000)}x>`);
const began = performance.now();
parseEcbXml(spaces);
check('a tag full of spaces takes no time', spaces.length < 64 * 1024 && performance.now() - began < 1000);
check('not a string', parseEcbXml(null) === null && parseEcbXml(undefined) === null);

const cache = formatRatesCache(good);
const back = parseRatesCache(cache);
check('cache round trip', back && back.date === good.date && back.rates.size === 30 && back.rates.get('ISK') === 145.3);
check('cache keeps the ECB digits', cache.includes('ISK 145.30\n'));

for (const c of JSON.parse(readFileSync(join(here, 'fixtures', 'rates-cases.json'), 'utf8')).cases) {
    const p = parseRatesCache(c.text);
    const ok = c.date === null
        ? p === null
        : p !== null && p.date === c.date && p.rates.size === c.count && p.rates.get('USD') === c.USD;
    check(`cache: ${c.name}`, ok, JSON.stringify(p && { date: p.date, n: p.rates.size }));
}

check('valid dates', validDate('2024-02-29') && !validDate('2023-02-29') && !validDate('2026-1-01'));
check('age in days', ageDays('2026-12-11', new Date('2026-12-18T23:59:00Z')) === 7);
check('age of a bad date', ageDays('nope', new Date()) === Infinity);
finish();
