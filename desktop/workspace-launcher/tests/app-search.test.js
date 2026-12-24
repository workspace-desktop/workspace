// node desktop/workspace-launcher/tests/app-search.test.js
//
// The shared app search (app-search.js): the cases in
// fixtures/app-search/cases.json, which appmatch.rs in workspace-core runs too, plus
// the rules that only the JS side has (cache field checks) and a timing check.
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import {
    cleanSearchFields, execName, idWord, matchesQuery, needsTypos, normalizeText, parseQuery, rankApps, scoreFields,
    searchFields,
} from '../app-search.js';

let failures = 0;
const check = (name, ok, detail = '') => {
    if (ok) console.log(`ok - ${name}`);
    else {
        failures++;
        console.log(`FAIL - ${name}${detail ? `: ${detail}` : ''}`);
    }
};

const here = dirname(fileURLToPath(import.meta.url));
const fixtures = join(here, 'fixtures', 'app-search');

// A small reader for the fixture desktop files, with the rules GIO applies:
// the [Desktop Entry] group only, Type=Application, NoDisplay, Hidden,
// OnlyShowIn and NotShowIn. In the shell GIO reads the files (apps.js).
function readEntry(text, locale, desktops, id) {
    const kv = new Map();
    let main = false;
    for (const raw of text.split('\n')) {
        const line = raw.trim();
        if (line.startsWith('[')) {
            main = line === '[Desktop Entry]';
            continue;
        }
        const eq = line.indexOf('=');
        if (!main || eq < 0) continue;
        kv.set(line.slice(0, eq).trim(), line.slice(eq + 1).trim());
    }
    if (kv.get('Type') !== 'Application' || kv.get('NoDisplay') === 'true' || kv.get('Hidden') === 'true') return null;
    const listed = (v) => v.split(';').some((d) => desktops.includes(d.trim()));
    const only = kv.get('OnlyShowIn');
    if (only && only.trim() && !listed(only)) return null;
    if (kv.has('NotShowIn') && listed(kv.get('NotShowIn'))) return null;
    const loc = (k) => (locale && kv.has(`${k}[${locale}]`) ? kv.get(`${k}[${locale}]`) : null);
    const both = (k) => [loc(k), kv.get(k)].filter((v) => v !== null && v !== undefined);
    const list = (v) => (v || '').split(';').filter(Boolean);
    const name = loc('Name') ?? kv.get('Name');
    return {
        name,
        search: searchFields({
            name: both('Name'),
            id,
            generic: both('GenericName'),
            keywords: [...list(loc('Keywords')), ...list(kv.get('Keywords'))],
            exec: kv.get('Exec'),
            categories: list(kv.get('Categories')),
            comment: both('Comment'),
        }),
    };
}

function loadApps(locale) {
    const dir = join(fixtures, 'applications');
    const apps = [];
    for (const f of readdirSync(dir).sort()) {
        if (!f.endsWith('.desktop')) continue;
        const app = readEntry(readFileSync(join(dir, f), 'utf8'), locale, ['Workspace'], f);
        if (app) apps.push(app);
    }
    return apps;
}

const cases = JSON.parse(readFileSync(join(fixtures, 'cases.json'), 'utf8')).cases;
const appsByLocale = new Map();
for (const c of cases) {
    const locale = c.locale || '';
    if (!appsByLocale.has(locale)) appsByLocale.set(locale, loadApps(locale));
    const got = rankApps(appsByLocale.get(locale), c.query).map((a) => a.name);
    check(`"${c.query}"${locale ? ` (${locale})` : ''}`, JSON.stringify(got) === JSON.stringify(c.expect),
        `got ${JSON.stringify(got)}, want ${JSON.stringify(c.expect)}`);
}

// Normalising.
check('lowercase and accents', normalizeText('ÉCRAN Ångström') === 'ecran angstrom');
check('sharp s', normalizeText('Straße') === 'strasse' && normalizeText('STRAẞE') === 'strasse');
check('combining marks drop', normalizeText('Café') === 'cafe');
check('other scripts stay', normalizeText('Терминал') === 'терминал');

// Program names.
check('exec: path', execName('/usr/bin/ghostty --gtk-single-instance=true') === 'ghostty');
check('exec: flatpak command', execName('/usr/bin/flatpak run --command=konsole org.kde.konsole') === 'konsole');
check('exec: flatpak without command', execName('flatpak run org.gnome.Maps') === '');
check('exec: env', execName('env GDK_BACKEND=x11 /opt/app/bin/thing %U') === 'thing');
check('exec: env options', ['-u DISPLAY', '-i A=1', '--unset=DISPLAY', '-C /opt B=2 --unset C'].every(
    (o) => execName(`env ${o} /usr/bin/xfreerdp /v:pc`) === 'xfreerdp') && execName('env -u') === '');
check('exec: quoted', execName('"/opt/My App/my-app" %F') === 'my-app');
check('exec: escaped quote', execName('"/opt/a\\"b/tool"') === 'tool');
check('exec: wrapper', execName('sh -c "x"') === '' && execName('') === '');
check('id: reverse DNS', idWord('org.gnome.Ptyxis.desktop') === 'ptyxis');
check('id: plain', idWord('google-chrome.desktop') === 'google-chrome');

// Ranks.
const one = (raw) => searchFields(raw);
const files = one({ name: 'Files', id: 'org.gnome.Nautilus.desktop' });
const desc = one({ name: 'Image Viewer', comment: 'Browse files and photos' });
check('exact name ranks 0', scoreFields(files, parseQuery('files')) === 0);
check('description-only below name', scoreFields(desc, parseQuery('files')) > scoreFields(files, parseQuery('fil')));
check('id matches', matchesQuery(files, 'nautilus'));
check('empty query matches nothing', !matchesQuery(files, '   ') && rankApps([{ search: files }], '').length === 0);
check('every word must match', !matchesQuery(files, 'files zebra'));
const typos = { typos: true };
check('no typo for 3 letters', !matchesQuery(files, 'fle', typos));
check('typo needs the first letter', !matchesQuery(files, 'giles', typos));
check('typo: dropped letter', matchesQuery(files, 'fils', typos) && !matchesQuery(files, 'fils'));
check('typo: no start shorter than the word', !matchesQuery(one({ name: 'Cachy' }), 'calc', typos));
check('typo: a start one letter longer', matchesQuery(one({ name: 'Terminal' }), 'termna', typos));
check('typos only when nothing else matches',
    needsTypos([{ search: files }], 'fils') && !needsTypos([{ search: files }], 'file'));
const calc = one({ name: 'LibreOffice Calc', id: 'org.libreoffice.LibreOffice.calc.desktop' });
check('the id ranks like a name word, never as the name', scoreFields(calc, parseQuery('calc')) === 2 * 256 + 2);
check('an AppImage file name is found', matchesQuery(one({ name: 'Krita', alias: 'krita-5.2.1-x86_64' }), '5.2'));
check('substring in a name word', matchesQuery(one({ name: 'LibreOffice' }), 'office'));
check('no substring in comments', !matchesQuery(one({ name: 'X', comment: 'reconsider' }), 'consider'));
check('punctuation in the query', matchesQuery(one({ name: 'Google-Chrome' }), 'google-ch'));
check('apps without fields are skipped', rankApps([{ name: 'x' }, { search: files }], 'files').length === 1);
check('limit', rankApps([{ search: files }, { search: one({ name: 'Files 2' }) }], 'files', { limit: 1 }).length === 1);

// Cache field checks.
check('clean fields copy', JSON.stringify(cleanSearchFields(files)) === JSON.stringify(files));
check('clean fields refuse a missing key', cleanSearchFields({ n: [] }) === null);
check('clean fields refuse non strings', cleanSearchFields({ ...files, k: [1] }) === null);
check('clean fields refuse long lists', cleanSearchFields({ ...files, k: Array(100).fill('a') }) === null);
check('clean fields refuse NUL', cleanSearchFields({ ...files, d: ['a\0b'] }) === null);
const long = searchFields({ name: 'x', comment: 'é'.repeat(500), keywords: Array.from({ length: 100 }, (_, i) => `k${i}`) });
check('long values are cut', long.d[0].length === 200 && long.k.length === 48 && cleanSearchFields(long) !== null);

// Timing: 300 apps with realistic fields, one keystroke at a time.
const many = [];
const words = ['terminal', 'editor', 'browser', 'music', 'photo', 'video', 'office', 'game', 'mail', 'chat',
    'settings', 'system', 'files', 'archive', 'network', 'calendar', 'maps', 'weather', 'clock', 'notes'];
for (let i = 0; i < 300; i++) {
    const w = (k) => words[(i * 7 + k) % words.length];
    many.push({
        search: searchFields({
            name: [`${w(0)} ${w(1)} App${i}`, `${w(1)}${i}`],
            id: `org.example.App${i}.desktop`,
            generic: `${w(2)} ${w(3)}`,
            keywords: [w(4), w(5), w(6), `${w(7)}s`, `${w(8)}ing`, 'utility', 'gnome', 'desktop'],
            exec: `/usr/bin/app${i} %U`,
            categories: ['GNOME', 'GTK', 'Utility', i % 2 ? 'TerminalEmulator' : 'AudioVideo'],
            comment: `A ${w(9)} application to ${w(10)} your ${w(11)} with ${w(12)} support and more ${w(13)}`,
        }),
    });
}
const typed = ['t', 'te', 'ter', 'term', 'termi', 'termin', 'termina', 'terminal', 'termnal', 'xyzzy', 'photo ed'];
rankApps(many, 'warm');
// The fastest round, so that a busy computer does not count.
let perKey = Infinity;
for (let r = 0; r < 20; r++) {
    const t0 = process.hrtime.bigint();
    for (const q of typed) rankApps(many, q);
    perKey = Math.min(perKey, Number(process.hrtime.bigint() - t0) / 1e6 / typed.length);
}
console.log(`# 300 apps: ${perKey.toFixed(3)} ms per keystroke`);
check('300 apps in under 1 ms per keystroke', perKey < 1);

if (failures) {
    console.log(`${failures} failed`);
    process.exit(1);
}
console.log('all passed');
