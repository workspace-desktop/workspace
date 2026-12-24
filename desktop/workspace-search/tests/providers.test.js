// node desktop/workspace-search/tests/providers.test.js
//
// Provider ranking and grouping: the shared cases in
// fixtures/providers-cases.json (workspace-core runs them too) against the shipped
// Settings index and action list, plus timing.
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { rankApps, searchFields } from '../../workspace-launcher/app-search.js';
import { arrange, calculatorResult, prepareActions, prepareSettings, searchAll, toggleSubtitle } from '../providers.js';
import { buildUnits } from '../units.js';
import { check, finish } from './harness.js';

const here = dirname(fileURLToPath(import.meta.url));
const tree = join(here, '..', '..');
const json = (p) => JSON.parse(readFileSync(join(tree, p), 'utf8'));

const fixture = json('workspace-search/tests/fixtures/providers-cases.json');
const apps = fixture.apps.map((a) => ({ ...a, search: searchFields({ name: [a.name], keywords: a.keywords, id: a.id }) }));
const index = json('workspace-settings/search-index.json');
const settings = prepareSettings(index, { hasProgram: () => false });
const actionsData = json('workspace-search/data/actions.json');
const units = buildUnits(json('workspace-search/data/units.json'));

for (const c of fixture.cases) {
    const actions = prepareActions(actionsData, { surface: c.surface });
    const groups = searchAll(c.query, { apps: rankApps(apps, c.query, { limit: 5 }), settings, actions, calc: { dec: '.', units } });
    const got = JSON.stringify(groups.map((g) => ({ kind: g.kind, titles: g.items.map((i) => i.title), subtitles: g.items.map((i) => i.subtitle ?? '') })));
    check(`${c.surface} ${JSON.stringify(c.query)}`, got === JSON.stringify(c.groups), got);
}

// Providers that are off add nothing.
const off = searchAll('dark', { apps: [], settings: null, actions: null, calc: { calculator: false, units } });
check('everything off: no groups', off.length === 0);
check('calculator off', calculatorResult('12*7', { calculator: false }) === null);
check('calculator result copies its title', calculatorResult('12*7').copy === '84');
check('comma locale', calculatorResult('1,5*2', { dec: ',' }).title === '3' && calculatorResult('3/4', { dec: ',' }).title === '0,75');
const rates = { date: '2026-12-11', rates: new Map([['USD', 1.05]]) };
check('currency subtitle names the rate date', calculatorResult('100 usd', { units, rates }).subtitle === '100.00 USD, rates from 2026-12-11');

// The overview has no "Show the overview".
check('overview hides the overview action', !prepareActions(actionsData, { surface: 'overview' }).some((a) => a.id === 'overview'));
check('launcher offers it', prepareActions(actionsData, { surface: 'launcher' }).some((a) => a.id === 'overview'));
check('every action has a kind the front ends run', actionsData.actions.every((a) => ['toggle', 'action', 'confirm'].includes(a.kind)));
check('destructive actions ask first', ['logout', 'restart', 'power-off'].every((id) => actionsData.actions.find((a) => a.id === id).kind === 'confirm'));
check('tailscale rows need the program', !settings.some((s) => s.row === 'tailscale')
    && prepareSettings(index, { hasProgram: () => true }).some((s) => s.row === 'tailscale'));
check('toggle subtitles', toggleSubtitle(true) === 'On' && toggleSubtitle(false) === 'Off' && toggleSubtitle(undefined) === 'Switch');
check('arrange: exact app beats exact action', arrange({
    actions: [{ title: 'Files', score: 0 }], apps: [{ title: 'Files', score: 0 }],
}, 'files').map((g) => g.kind).join() === 'apps,actions');

// Speed: every keystroke of a few typical queries, all providers on.
const actions = prepareActions(actionsData, { surface: 'launcher' });
const typed = ['bar position', 'night light', '100 km in mi', 'terminal', '12*7+3'];
// The fastest round, so that a busy computer does not count.
let ms = Infinity;
for (let r = 0; r < 20; r++) {
    const t0 = process.hrtime.bigint();
    let keys = 0;
    for (const q of typed) {
        for (let i = 1; i <= q.length; i++) {
            const sub = q.slice(0, i);
            searchAll(sub, { apps: rankApps(apps, sub, { limit: 5 }), settings, actions, calc: { units } });
            keys++;
        }
    }
    ms = Math.min(ms, Number(process.hrtime.bigint() - t0) / 1e6 / keys);
}
check(`providers ${ms.toFixed(3)} ms per keystroke (budget 2 ms)`, ms < 2);
finish();
