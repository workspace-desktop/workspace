// The Settings search index (search-index.json) against the pages it comes
// from: it must be exactly what tools/gen-search-index.js writes now, so a
// page with a row the index lacks fails here. Also checks the row ids
// Settings accepts on its command line and a few rows the searches rely on.
// Run: dbus-run-session -- gjs -m desktop/workspace-settings/tests/search-index.test.gjs

import GLib from 'gi://GLib';
import System from 'system';

import { currentIndexText, formatManifest, loadAllPages, INDEX_PATH, MANIFEST_PATH } from '../tools/gen-search-index.js';
import { PAGES } from '../pages/index.js';
import { rowTitles, sectionLabel, slug } from '../lib/search-index.js';
import { bestFit, findRows } from '../lib/find-rows.js';

let failures = 0;
const check = (name, ok, detail = '') => {
    print(`${ok ? 'ok' : 'FAIL'} - ${name}${!ok && detail ? `: ${detail}` : ''}`);
    if (!ok) failures++;
};

const allPages = await loadAllPages();
const shipped = new TextDecoder().decode(GLib.file_get_contents(INDEX_PATH)[1]);
const now = currentIndexText(allPages);
check('search-index.json matches the pages (regenerate with tools/gen-search-index.js)', shipped === now);

const shippedManifest = new TextDecoder().decode(GLib.file_get_contents(MANIFEST_PATH)[1]);
const nowManifest = formatManifest(allPages);
check('pages/manifest.js matches the pages (regenerate with tools/gen-search-index.js)', shippedManifest === nowManifest);

const index = JSON.parse(shipped);
check('every page is indexed', PAGES.every((p) => index.pages.some((x) => x.id === p.id)));
for (const p of index.pages) {
    const ids = p.rows.map((r) => r.id);
    check(`${p.id}: row ids are unique slugs`, new Set(ids).size === ids.length && ids.every((id) => /^[a-z0-9]+(-[a-z0-9]+)*$/.test(id)));
}
const row = (page, id) => index.pages.find((p) => p.id === page)?.rows.find((r) => r.id === id);
check('bar edge is a row of bars', row('bars', 'bar-edge')?.keywords.includes('position'));
check('appearance has a Theme row', !!row('appearance', 'theme'));
check('tailscale rows need the program', row('network', 'tailscale')?.requires === 'tailscale');
check('the search page lists currency', !!row('search', 'currency-conversion'));
// The search field of Settings.
const all = index.pages.map((p) => ({ page: p.id, rows: p.rows }));
const first = (q) => { const m = findRows(all, q)[0]; return m && `${m.page}/${m.row.id}`; };
for (const [q, want] of [['scale', 'displays/scale'], ['tailscale', 'network/tailscale'], ['night light', 'displays/night-light'], ['currency', 'search/currency']])
    check(`"${q}" finds ${want} first, not ${first(q)}`, first(q) === want);
check('every setting is found by its own title', all.every(({ rows }) => rows.every((r) => findRows(all, r.title.toLowerCase()).some((m) => m.row === r))));
check('words from the title and the keywords fit together', ['battery charge', 'touchpad gesture'].every((q) => findRows(all, q).length));
const pages = PAGES.map((page) => ({ page, rows: index.pages.find((p) => p.id === page.id).rows }));
const enter = (q) => { const b = bestFit(pages, findRows(pages, q), q); return b && [b.page.id, b.row?.id].filter(Boolean).join('/'); };
for (const p of PAGES) check(`Enter on "${p.title}" opens that page`, enter(p.title.toLowerCase()) === p.id, enter(p.title.toLowerCase()));
for (const [q, want] of [['power', 'power'], ['apps', 'apps'], ['audio', 'sound'], ['scale', 'displays/scale'], ['dark mode', 'appearance/theme'],
    ['display', 'displays'], ['privacy', 'privacy'], ['model', 'local-models'], ['system', 'system-snapshots'], ['workspaces', 'multitasking/workspaces'], ['mouse', 'mouse'],
    ['memory', 'power/memory'], ['time', 'datetime'], ['files', 'storage/temporary-files'], ['ask', 'voice/ask-before-every-step'], ['out', 'sound/output-volume'], ['hot', 'multitasking/hot-corners'], ['font', 'fonts'], ['', null], ['qqq', null]])
    check(`Enter on "${q}" opens ${want}`, enter(q) === want, enter(q));
check('nothing is found without a word, or for one that is nowhere', !findRows(all, '').length && !findRows(all, 'qqq').length);
const scratch = PAGES.find((p) => p.id === 'scratch');
for (const q of ['temp', 'tmp', 'cache', 'build', 'disk full', 'AI agent', 'clean up'])
    check(`"${q}" finds Scratch space`, scratch.keywords.some((k) => k.includes(q.toLowerCase())));
// Settings highlights a row by the label it shows, which a curated title may not be.
check('bar edge is highlighted as Edge', row('bars', 'bar-edge')?.label === 'Edge');
check('a row titled as shown has no label', row('bars', 'edge') && !('label' in row('bars', 'edge')));
check('section label: own title shown', sectionLabel({ title: 'Edge' }, ['Edge', 'Mode']) === null);
check('section label: ends with a row', sectionLabel({ title: 'Text size' }, ['Size', 'Font']) === 'Size');
check('section label: starts with a row', sectionLabel({ title: 'Output volume' }, ['Input', 'Output']) === 'Output');
check('section label: named by the page', sectionLabel({ title: 'Default web browser', label: 'Web' }, []) === 'Web');
check('section label: none found', sectionLabel({ title: 'Add a bar' }, ['Edge']) === null);

check('slug', slug('Wi-Fi networks') === 'wi-fi-networks' && slug('  Left-handed ') === 'left-handed');
check('row titles skip prose and empty states', JSON.stringify(rowTitles(
    "row('Mode', x); switchRow(\"Blur\", y); group('Coming soon', []); row('Remove this bar?'); row(`t${x}`); row('No devices found')",
)) === JSON.stringify(['Mode', 'Blur']));

if (failures) {
    print(`${failures} failed`);
    System.exit(1);
}
print('all passed');
