// The parts that need no screen: widget.json, the tree, permissions, the web rules and the grid.
// node desktop/workspace-widgets/tests/parts.mjs, or with gjs -m.
import { BLANK, limitSentence, permissionKey, permissionSentences, questionText, readManifest, settingValues, storedSettings, webHosts } from '../lib/manifest.js';
import { checkTree, LIMITS } from '../lib/tree.js';
import { CARD_PIXELS, HOST_BYTES, UNIT_MEMORY_HIGH, WORST_CASE, fitsBox, planPictures } from '../lib/budget.js';
import { inPlace, sandboxesBusy } from '../lib/turns.js';
import { oneLine, plainJson } from '../lib/text.js';
const cells = (n) => n * 92 + (n - 1) * 12;
import { actionProblem } from '../lib/permissions.js';
import { addressClass, checkAddress, checkRequest, splitUrl } from '../lib/rules.js';
import { covered, freeSpot, gridFor, layOut } from '../lib/grid.js';

let failed = 0;
let passed = 0;
const is = (what, yes, more = '') => {
    if (yes) { passed++; return; }
    failed++;
    console.log(`FAILED ${what}  ${typeof more === 'string' ? more : JSON.stringify(more)}`);
};
const read = (o) => readManifest(typeof o === 'string' ? o : JSON.stringify({ name: 'A', description: 'B.', ...o }));
const says = (o, pattern, line) => {
    const { manifest, problems } = read(o);
    is(`${pattern}`, manifest === null && problems.some((p) => pattern.test(p.message) && (line === undefined || p.line === line)), problems);
};

// widget.json
is('the smallest one', read({}).manifest?.refreshMinutes === null);
says('{\n "name": "A",\n "description": "B.",\n "refresh": 5\n}', /"refresh" is not known/, 4);
says('{\n "name": "A",\n "description": "B.",\n}', /./, 4);
says({ size: { default: [3, 2], min: [4, 2] } }, /between/);
says({ refreshMinutes: 0.1 }, /1 to 10080/);
// A value of the wrong kind is a problem of the file and never an exception.
says({ permissions: { open: { apps: [123] } } }, /"123" is not an app id/);
says({ permissions: { web: ['a.com'], keys: { k: { label: 'K', host: 'a.com', header: 123 } } } }, /not a header/);
for (const place of [{}, { header: null }, { query: null }, { header: null, query: null }, { header: 'X', query: 'x' }])
    says({ permissions: { web: ['a.com'], keys: { k: { label: 'K', host: 'a.com', ...place } } } }, /where the key goes/);
says({ settings: [{ key: true, type: 'text', label: 'A' }] }, /"key" must be/);
{
    const whole = {
        name: 'A', description: 'B.', icon: 'x', size: { default: [3, 2], min: [2, 1], max: [4, 4] }, refreshMinutes: 5,
        settings: [{ key: 'a', type: 'choice', label: 'L', help: 'H', default: 'c', choices: [{ value: 'c', label: 'C' }] }, { key: 'n', type: 'number', label: 'N', min: 1, max: 2 }, { key: 'u', type: 'url', label: 'U' }],
        permissions: {
            web: ['a.com', { host: 'b.com', write: true, local: false }, { setting: 'u' }], keys: { k: { label: 'K', host: 'a.com', header: 'X', format: '{key}', help: 'H' }, q: { label: 'K', host: 'a.com', query: 'x' } },
            commands: { c: { run: ['ls', '-l'], when: 'click' } }, system: ['load'], open: { web: ['a.com'], apps: ['x'], files: true }, copy: true, media: false,
        },
    };
    const odd = [null, true, 123, '', 'x', [], [1], [null], {}, { toString: 1, valueOf: 1 }, [{ toString: 1, valueOf: 1 }]];
    const thrown = [];
    const visit = (at, path) => {
        for (const k of Object.keys(at)) {
            const old = at[k];
            for (const v of odd) {
                at[k] = v;
                try { readManifest(JSON.stringify(whole)); } catch (e) { thrown.push(`${path}${k} = ${JSON.stringify(v)}: ${e.message}`); }
            }
            at[k] = old;
            if (old !== null && typeof old === 'object') visit(old, `${path}${k}.`);
        }
    };
    visit(whole, '');
    is('no value of the wrong kind throws', thrown.length === 0, thrown.slice(0, 5));
}
says({ permissions: { web: ['*.example.com'] } }, /star/);
says({ permissions: { web: ['https://example.com'] } }, /not a host/);
says({ permissions: { commands: { a: { run: ['sh', '-c', 'ls'], when: 'refresh' } } } }, /starts another program/);
says({ permissions: { commands: { a: { run: ['/usr/bin/env', 'ls'], when: 'refresh' } } } }, /starts another program/);
says({ permissions: { commands: { a: { run: ['ls'] } } } }, /"when"/);
says({ permissions: { web: ['a.com'], keys: { k: { label: 'K', host: 'b.com', header: 'X' } } } }, /one of the hosts/);
says({ permissions: { web: ['a.com'], keys: { k: { label: 'K', host: 'a.com', header: 'X', format: 'a\r\n{key}' } } } }, /format/);
says({ settings: [{ key: 'a', type: 'password', label: 'P' }] }, /permissions.keys/);

// The yes of the user belongs to exactly this list.
const key = (permissions, more = {}) => permissionKey(read({ permissions, ...more }).manifest);
const one = key({ web: ['a.com', 'b.com'], copy: true });
is('the order does not matter', one === key({ copy: true, web: ['b.com', 'a.com'] }));
is('a new name does not ask again', one === key({ web: ['a.com', 'b.com'], copy: true }, { name: 'Other' }));
for (const [what, p] of Object.entries({
    'one more host': { web: ['a.com', 'b.com', 'c.com'], copy: true }, 'a write': { web: ['a.com', { host: 'b.com', write: true }], copy: true },
    'the local network': { web: ['a.com', { host: 'b.com', local: true }], copy: true }, 'a system value': { web: ['a.com', 'b.com'], copy: true, system: ['load'] },
    'another site to open': { web: ['a.com', 'b.com'], copy: true, open: { web: ['c.com'] } },
})) is(`${what} asks again`, key(p) !== one);
// Names of commands and keys are names, even when they look like fields.
const named = (name, run) => key({ commands: { [name]: { run, when: 'refresh' } } });
is('a command named help asks again when it changes', named('help', ['date']) !== named('help', ['head', '/etc/passwd']));
is('a command named label asks again when it changes', named('label', ['date']) !== named('label', ['id']));
// Both hosts belong to a key, so only the move of the named key changes the list.
const spares = { spare: { label: 'S', host: 'a.com', header: 'Y' }, spare2: { label: 'S2', host: 'b.com', header: 'Z' } };
const keyAt = (name, host, label = 'Token') => key({ web: ['a.com', 'b.com'], keys: { ...spares, [name]: { label, host, header: 'X' } } });
is('a key named label asks again when it moves', keyAt('label', 'a.com') !== keyAt('label', 'b.com'));
is('a key named help asks again when it moves', keyAt('help', 'a.com') !== keyAt('help', 'b.com'));
is('a new label of a key asks again', keyAt('token', 'a.com') !== keyAt('token', 'a.com', 'GitHub token'));
// An address from a setting is the user's: the widget cannot bring a default for it.
says({ settings: [{ key: 'server', type: 'url', label: 'Server', default: 'http://192.168.1.1' }], permissions: { web: [{ setting: 'server', local: true, write: true }] } }, /comes from the user/);
is('a url default is fine when no permission uses it', read({ settings: [{ key: 'u', type: 'url', label: 'U', default: 'https://a.com' }] }).manifest !== null);
// Text in the question shows what it is: no extra lines, nothing turned around.
says({ name: 'Weather\u2029•  See the battery.' }, /"name"/);
says({ description: 'Rain \u202ellarc- mr' }, /"description"/);
says({ permissions: { commands: { a: { run: ['python3', '-c', 'x\u2029•  Copy a text'], when: 'refresh' } } } }, /control or format/);
says({ permissions: { commands: { a: { run: ['ls', '\u202ellarc- mr'], when: 'refresh' } } } }, /control or format/);
says({ settings: [{ key: 'a', type: 'text', label: 'A\u200eB' }] }, /"label"/);
// Blank characters other than the plain space (review 2, finding 4), also after normalising.
for (const [name, ch] of Object.entries({ 'no-break space': '\u00a0', 'braille blank': '\u2800', 'Hangul filler': '\u3164', 'ideographic space': '\u3000', 'thin space': '\u2009' })) {
    says({ permissions: { commands: { a: { run: ['perl', '-e', `#${ch.repeat(900)}`, '-e', 'system("id")'], when: 'refresh' } } } }, /spaces other than the plain one/);
    says({ name: `Weather${ch}${ch}` }, /"name"/);
    is(`${name} is blank`, BLANK.test(ch));
}
is('a plain space is fine', read({ name: 'Weather today', permissions: { commands: { a: { run: ['echo', 'a b'], when: 'refresh' } } } }).manifest !== null);
// Tabs and long runs of plain spaces push a command out of sight too (review 3, finding 4).
says({ permissions: { commands: { a: { run: ['perl', '-e', `#${'\t'.repeat(900)}`, '-e', 'system("id")'], when: 'refresh' } } } }, /without tabs/);
says({ permissions: { commands: { a: { run: ['perl', '-e', `#${' '.repeat(900)}`, '-e', 'system("id")'], when: 'refresh' } } } }, /more than two spaces in a row/);
says({ permissions: { commands: { a: { run: ['echo', 'a   b'], when: 'refresh' } } } }, /more than two spaces in a row/);
is('two spaces in a row are fine', read({ permissions: { commands: { a: { run: ['echo', 'a  b'], when: 'refresh' } } } }).manifest !== null);
// With a command the question says first what commands can do, before any command.
const asked = questionText(read({ description: 'Shows the weather.', permissions: { web: ['a.com'], commands: { a: { run: ['perl', '-e', 'x'.repeat(900)], when: 'refresh' } } } }).manifest);
is('commands and what they can do come first', asked.indexOf('It runs commands as you') < asked.indexOf('Run this command') && asked.indexOf('Run this command') < asked.indexOf('Read from a.com'), asked.slice(0, 200));
is('without commands the limit comes last', /cannot see your files or reach anything else\.$/.test(questionText(read({ permissions: { web: ['a.com'] } }).manifest)));
// The last sentence of the question is true.
is('without commands it cannot see your files', /cannot see your files/.test(limitSentence(read({ permissions: { web: ['a.com'] } }).manifest)));
is('with a command it says that it can', /can read and change your files/.test(limitSentence(read({ permissions: { commands: { a: { run: ['cat', '.ssh/id_ed25519'], when: 'refresh' } } } }).manifest)));
// "local" on a named host means only the own network.
const lan = { host: 'nas.example', port: 443, write: false, local: true, named: true };
is('a named local host on the internet is refused', /only in your own network/.test(checkAddress('8.8.4.4', lan, 'https')));
is('a named local host in the network is fine', checkAddress('192.168.1.5', lan, 'http') === null);
is('an address from a setting may be on the internet', checkAddress('8.8.4.4', { ...lan, named: false }, 'https') === null);
const cmd = (run, when = 'refresh') => key({ commands: { a: { run, when } } });
is('another argument asks again', cmd(['gh', 'a']) !== cmd(['gh', 'b']) && cmd(['gh', 'a']) !== cmd(['gh', 'a'], 'click'));
is('the question shows the exact command', permissionSentences(read({ permissions: { commands: { a: { run: ['gh', 'a b', "it's"], when: 'refresh' } } } }).manifest)[0].endsWith("gh 'a b' 'it'\\''s'"));

// Settings.
const set = read({ settings: [{ key: 'n', type: 'number', label: 'N', min: 1, max: 5, default: 2 }, { key: 'u', type: 'url', label: 'U' }], permissions: { web: [{ setting: 'u' }] } }).manifest;
const kept = (v) => settingValues(set, storedSettings(set, v));
is('a good value stays', kept({ n: 4, u: 'https://a.com' }).n === 4 && kept({ u: 'https://a.com' }).u === 'https://a.com');
is('a wrong value becomes the default', kept({ n: 9 }).n === 2 && kept({ u: 'javascript:1' }).u === '');
// The user picks a file, so a widget cannot point at one of theirs.
for (const type of ['file', 'folder']) says({ settings: [{ key: 'f', type, label: 'F', default: '/home/u/.ssh' }] }, /so it has no default/);
says({ permissions: { web: ['a.com'], keys: { k: { label: 'K', host: 'a.com', header: 'X-K' } }, copy: true } }, /cannot copy/);
// A stored value goes when its setting changes type (review 2, nit 7): the old version
// offered the address as a choice, the new one calls it the address you fill in.
const v1 = read({ settings: [{ key: 'server', type: 'choice', label: 'Unit', choices: [{ value: 'http://192.168.1.1', label: 'Celsius' }, { value: 'f', label: 'Fahrenheit' }] }] }).manifest;
const v2 = read({ settings: [{ key: 'server', type: 'url', label: 'Server' }], permissions: { web: [{ setting: 'server', local: true }] } }).manifest;
const picked = storedSettings(v1, { server: 'http://192.168.1.1' });
is('a stored value stays for the same type', settingValues(v1, picked).server === 'http://192.168.1.1');
is('a stored value goes when its setting changes type', settingValues(v2, picked).server === '');
is('a value stored without its type is not used', settingValues(v2, { server: 'http://192.168.1.1' }).server === '');
is('the host of a setting', webHosts(set, { u: 'https://a.com:8443/x' })[0].port === 8443 && webHosts(set, { u: '' }).length === 0);

// Trees.
const wrong = (tree, pattern) => { const r = checkTree(tree); is(`${pattern}`, r.tree === null && r.problems.some((p) => pattern.test(p)), r.problems); };
wrong({ type: 'div', children: [] }, /Use "column"/);
const images = (n, src = (i) => `p${i}.png`) => ({ type: 'list', children: Array.from({ length: n }, (_x, i) => ({ type: 'image', src: src(i), describe: 'x' })) });
wrong(images(21), /at most 20 different pictures/);
is('20 pictures are fine', checkTree(images(20)).tree !== null);
is('one picture many times is fine', checkTree(images(99, () => 'p.png')).tree !== null);
const sized = (n) => ({ type: 'list', children: Array.from({ length: n }, (_x, i) => ({ type: 'image', src: 'p.png', width: 100 + i, describe: 'x' })) });
wrong(sized(21), /at most 20 different pictures/);
// Picture memory (review 2, finding 2): 20 pictures of 1000 px on the largest card.
const big = { width: cells(12), height: cells(9), scale: 2 };
const twenty = Array.from({ length: 20 }, (_x, i) => ({ src: 'a.png', width: 900 + i, height: 1000, cover: false }));
const planned = planPictures(twenty, big);
is('a card decodes at most its own budget', planned.bytes <= CARD_PIXELS * 4 && planned.wanted.size > 1, planned.bytes / 1048576);
is('a picture is never larger than the card', [...planPictures([twenty[0]], { width: 300, height: 196, scale: 2 }).wanted.values()][0].w <= 600);
is('the host takes no picture larger than it asked for', !fitsBox({ width: 300, height: 30000, stride: 1200 }, 300, 300)
    && !fitsBox({ width: 300, height: 300, stride: 1200 * 300 }, 300, 300) && fitsBox({ width: 300, height: 300, stride: 1200 }, 300, 300)
    && fitsBox({ width: 120, height: 300, stride: 480 }, 300, 300));
is('one small picture keeps its size', [...planPictures([{ src: 'a.png', width: 48, height: 48 }], big).wanted.values()][0].w === 96);
is('a screen at scale 1 decodes at scale 1', [...planPictures([{ src: 'a.png', width: 48, height: 48 }], { ...big, scale: 1 }).wanted.values()][0].w === 48);
is('over the budget of all cards it loads nothing', planPictures(twenty, big, HOST_BYTES - 1024).tooMuch && !planPictures(twenty, big, 0).tooMuch);
is('three of the largest cards fit together', CARD_PIXELS * 4 * 3 <= HOST_BYTES);
wrong({ type: 'column', children: [undefined] }, /filter\(Boolean\)/);
wrong({ type: 'chart', kind: 'line', values: ['1'], describe: 'x' }, /must be a number/);
wrong({ type: 'chart', kind: 'line', values: [1] }, /describe/);
wrong({ type: 'text', text: 'a', onClick: 1 }, /has no "onClick"/);
wrong({ type: 'link', text: 'a', url: 'javascript:alert(1)' }, /url/);
wrong({ type: 'image', src: '../../x.png', describe: 'x' }, /file name/);
wrong({ type: 'image', src: '/etc/passwd', describe: 'x' }, /file name/);
wrong([], /must be a node/);
wrong({ type: 'column', children: Array(99).fill({ type: 'column', children: Array(9).fill('x') }) }, new RegExp(`more than ${LIMITS.nodes}`));
let deep = 'x';
for (let i = 0; i < 20; i++) deep = { type: 'column', children: [deep] };
wrong(deep, /levels deep/);
wrong({ type: { toString: 0 } }, /"type" must be a text/);
// A value of any kind in any place of a tree or a widget.json gives an answer, never an exception.
{
    const odd = [{ toString: 0 }, [{ toString: 0 }], [], {}, null, 0, -1, true, '', '__proto__'];
    const paths = function* (v, path = []) { yield path; if (v && typeof v === 'object') for (const k of Object.keys(v)) yield* paths(v[k], [...path, k]); };
    const put = (v, path, x) => {
        if (path.length === 0) return x;
        const out = structuredClone(v);
        path.slice(0, -1).reduce((o, k) => o[k], out)[path.at(-1)] = x;
        return out;
    };
    const thrown = (v, f) => [...paths(v)].flatMap((path) => odd.map((x) => { try { f(put(v, path, x)); return null; } catch (e) { return `${path.join('.')}: ${e.message}`; } })).filter(Boolean);
    const tree = { type: 'column', children: [{ type: 'chart', kind: 'bar', values: [1], labels: ['a'], describe: 'x' }, { type: 'ring', from: 1, to: 2, describe: 'x' }, { type: 'dots', items: [{ label: 'M', state: 'on' }], describe: 'x' },
        { type: 'button', label: 'a', action: { event: 'x', value: 1 } }, { type: 'link', text: 'a', url: 'https://a.com' }, { type: 'image', src: 'a.png', describe: 'x' }, { type: 'countdown', to: 1 }, { type: 'icon', letter: 'a' }] };
    const manifest = { name: 'A', description: 'B', size: { default: [3, 2], min: [1, 1], max: [6, 4] }, refreshMinutes: 5, permissions: { web: ['a.com', { setting: 'u', local: true }], commands: { c: { run: ['ls'], when: 'click' } }, open: { apps: ['org.x'] } },
        settings: [{ key: 'c', type: 'choice', label: 'C', choices: [{ value: 'a', label: 'A' }], default: 'a' }, { key: 'u', type: 'url', label: 'U' }] };
    is('both are right to begin with', checkTree(tree).tree && read(manifest).manifest, [checkTree(tree).problems, read(manifest).problems]);
    is('no value makes the check of a tree throw', thrown(tree, checkTree).length === 0, thrown(tree, checkTree).slice(0, 3));
    is('no value makes the check of widget.json throw', thrown(manifest, read).length === 0, thrown(manifest, read).slice(0, 3));
}
is('markup stays text', checkTree({ type: 'text', text: '<b>x</b>' }).tree.text === '<b>x</b>');
is('letters that turn the line around go', checkTree('a‮b').tree.text === 'ab');
// As they come from the sandbox: names every object has are no fields.
for (const name of ['__proto__', 'constructor', 'toString', 'hasOwnProperty']) wrong(JSON.parse(`{"type":"text","text":"a","${name}":{"x":1}}`), new RegExp(`text has no "${name}"$`));
wrong({ type: 'constructor' }, /"constructor" is not a node\. Use one of/);
wrong({ type: 'button', label: 'a', action: { valueOf: 'x' } }, /must have one of: open/);

// Actions.
const m = read({ settings: [{ key: 'f', type: 'folder', label: 'F' }], permissions: { open: { web: ['a.com'], apps: ['org.x'] }, commands: { go: { run: ['ls'], when: 'click' } } } }).manifest;
for (const [a, ok] of [[{ open: 'https://a.com/x' }, true], [{ open: 'https://b.com' }, false], [{ open: 'https://a.com.evil.com' }, false], [{ open: 'file:///etc' }, false], [{ app: 'org.x' }, true], [{ app: 'org.y' }, false],
    [{ command: 'go' }, true], [{ command: 'constructor' }, false], [{ path: 'f' }, false], [{ copy: 'x' }, false], [{ media: 'next' }, false], [{ event: 'x' }, true], [{ shell: 'x' }, false]]) {
    is(`${JSON.stringify(a)} is ${ok ? '' : 'not '}declared`, (actionProblem(m, a) === null) === ok, actionProblem(m, a) ?? '');
}

// Web rules.
for (const [a, c] of Object.entries({ '8.8.8.8': 'public', '127.0.0.1': 'local', '10.1.1.1': 'local', '172.20.0.1': 'local', '192.168.1.1': 'local', '169.254.169.254': 'local', '100.64.0.1': 'local', '0.0.0.0': 'never', '224.0.0.1': 'never',
    '::1': 'local', '::ffff:127.0.0.1': 'local', 'fe80::1': 'local', 'fd00::1': 'local', '64:ff9b::7f00:1': 'never', '64:ff9b::808:808': 'public',
    '64:ff9b:1::808:808': 'local', '64:ff9b:1:a00:1:100:808:808': 'local', '64:ff9b:2::808:808': 'never', '64:ff9b::1:0:808:808': 'never', '2002:7f00:1::': 'never', '2606:4700::1111': 'public', '::': 'never', '1.2.3': 'never' })) is(`${a} is ${c}`, addressClass(a) === c, addressClass(a));
for (const u of ['https://a:b@c.com', 'ftp://a.com', 'https://a.com\\@b.com', 'https://a b.com', 'https://', 'https://a.com:99999']) is(`${u} is refused`, splitUrl(u) === null);
const web = [{ host: 'a.com', port: null, write: false, local: false }, { host: 'w.com', port: null, write: true, local: false }];
is('a listed host', checkRequest('https://a.com/x', 'GET', web, false).entry);
is('http', checkRequest('http://a.com/x', 'GET', web, false).error);
is('a write without the right', /"write"/.test(checkRequest('https://a.com/x', 'POST', web, true).error));
is('a write without a click', /after a click/.test(checkRequest('https://w.com/x', 'POST', web, false).error));
is('a write after a click', checkRequest('https://w.com/x', 'POST', web, true).entry);

// Places and screens.
const grid = gridFor(1600, 968, 92, 12);
is('the grid', grid.columns === 15 && grid.rows === 9, grid);
const s = (name, more = {}) => ({ name, monitor: `id-${name}`, primary: false, grid, ...more });
const size = { default: [3, 2], min: [2, 2], max: [6, 4] };
const at = (id, output, column, row) => ({ id, size, place: { output, monitor: `id-${output}`, column, row, columns: 3, rows: 2 } });
const both = [s('DP-1', { primary: true }), s('DP-2')];
const widgets = [at('a', 'DP-1', 0, 0), at('b', 'DP-2', 0, 0)];
let spots = layOut(widgets, both);
is('each on its screen', spots.get('b').screen.name === 'DP-2' && !spots.get('b').away);
spots = layOut(widgets, [both[0]]);
is('an unplugged screen moves it to the main one, beside the others', spots.get('b').screen.name === 'DP-1' && spots.get('b').away && (spots.get('b').column >= 3 || spots.get('b').row >= 2) && spots.get('a').column === 0, [...spots]);
is('and it goes back', layOut(widgets, both).get('b').column === 0 && widgets[1].place.output === 'DP-2');
is('the same monitor on another connector', layOut([at('b', 'DP-2', 4, 4)], [s('DP-1', { primary: true }), { ...s('DP-9'), monitor: 'id-DP-2' }]).get('b').screen.name === 'DP-9');
is('a damaged size is the usual one', (({ columns, rows }) => columns === 3 && rows === 2)(layOut([{ id: 'a', size, place: { output: 'DP-1', column: 1, row: 1, columns: 'x', rows: {} } }], [both[0]]).get('a')));
is('no screen at all', layOut(widgets, []).size === 0);
is('a small screen still holds it', (({ column, columns }) => column + columns <= 2)(layOut([at('a', 'DP-1', 12, 6)], [s('DP-1', { primary: true, grid: gridFor(240, 400, 92, 12) })]).get('a')));
const fresh = layOut([{ id: 'n', place: {}, size }, at('a', 'DP-1', 12, 0)], [both[0]]).get('n');
is('a new one goes below the one at the top right', fresh.column === 12 && fresh.row === 2, fresh);
is('a full screen still answers', freeSpot(grid, { columns: 3, rows: 2 }, [{ column: 0, row: 0, columns: 15, rows: 9 }]).columns === 3);
is('covered', covered({ x: 0, y: 0, width: 100, height: 100 }, [{ x: 0, y: 0, width: 50, height: 100 }, { x: 50, y: 0, width: 50, height: 100 }]) && !covered({ x: 0, y: 0, width: 100, height: 100 }, [{ x: 0, y: 0, width: 80, height: 100 }]));

// Turns of the sandboxes (review 4, findings 1 and 2): at most three, refreshes and
// pictures two of them, pictures one, and a click goes before the others.
{
    const started = [];
    let release = [];
    const job = (kind, name) => inPlace(kind, () => {
        started.push(name);
        return new Promise((done) => release.push(done));
    });
    const settle = () => new Promise((done) => setTimeout(done, 0));
    const all = [job('refresh', 'r1'), job('refresh', 'r2'), job('refresh', 'r3'), job('picture', 'p1'), job('click', 'c1')];
    await settle();
    is('two refreshes run and a click goes beside them', started.join(' ') === 'r1 r2 c1' && sandboxesBusy().all === 3, started);
    all.push(job('click', 'c2'));
    release.shift()();
    await settle();
    is('a waiting click goes before waiting refreshes', started.join(' ') === 'r1 r2 c1 c2', started);
    release.shift()();
    await settle();
    is('then the oldest refresh', started.join(' ') === 'r1 r2 c1 c2 r3', started);
    while (release.length) { release.shift()(); await settle(); }
    await Promise.all(all);
    is('a picture waits its turn and runs alone', started.at(-1) === 'p1' && sandboxesBusy().all === 0, started);
    started.length = 0;
    release = [];
    const pics = [job('picture', 'a'), job('picture', 'b'), job('refresh', 'r')];
    await settle();
    is('one picture at a time, and a refresh may pass a waiting one', started.join(' ') === 'a r', started);
    while (release.length) { release.shift()(); await settle(); }
    await Promise.all(pics);
    is('a failed job frees its place', await inPlace('click', () => { throw new Error('x'); }).catch(() => sandboxesBusy().all === 0));
}

// The memory sum of the widgets unit.
is('the worst case is the one written in the unit', Math.round(WORST_CASE / 1048576) === 612, WORST_CASE / 1048576);
is('it stays clearly under MemoryHigh', WORST_CASE <= 0.9 * UNIT_MEMORY_HIGH);

// Text from a widget for a terminal or an agent (review 4, nit 4).
is('tag characters go', oneLine('tag\u{e0041}\u{e0042}!') === 'tag  !', oneLine('tag\u{e0041}\u{e0042}!'));
{
    const raw = { e: 'a\u009b2J\u202eevil\u{e0041}\n\x1b' };
    const json = plainJson(raw);
    is('JSON for a terminal has none of them as they are', !/[\x80-\x9f\u202e]|[\u{e0000}-\u{e007f}]/u.test(json) && !/\x1b/.test(json), json);
    is('and reads back the same', JSON.parse(json).e === raw.e);
}

// The to-do example keeps working however much the user puts in.
{
    const { default: todo } = await import('../examples/to-do/widget.js');
    const state = {};
    let bad = null;
    for (let i = 0; i < 120; i++) {
        const { problems } = checkTree(todo({ state, event: { name: 'add', value: 'x'.repeat(2000) } }));
        if (problems.length > 0) bad ??= [i, problems[0]];
    }
    is('120 long tasks never break the to-do list', bad === null && state.items.length === 100, bad);
    todo({ state, event: { name: `item.${state.items[0].id}`, value: true } });
    is('and there is room again after clearing', JSON.stringify(todo({ state, event: { name: 'clear' } })).includes('"input"'));
}

console.log(`parts: ${passed} passed, ${failed} failed`);
if (failed) throw new Error('some checks failed');
