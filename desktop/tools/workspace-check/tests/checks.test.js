// The checks and the report, with made-up computers (computers.js).
// Run: node desktop/tools/workspace-check/tests/checks.test.js
import assert from 'node:assert/strict';

import { TILES, sleepWords, wordsOf } from '../lib/tiles.js';
import { CHECKS, STATES, blockersOf, limitOf, system } from '../lib/checks.js';
import { detailsOf } from '../lib/details.js';
import { NOTE_MAX, QUESTIONS, REPORT_MAX_BYTES, buildReport, cleanNote, questionsFor, reportText } from '../lib/report.js';
import { COMPUTERS, PRIVATE, login, unit } from './computers.js';

async function look(name, extra) {
    const io = COMPUTERS[name](extra);
    const results = Object.fromEntries(await Promise.all(CHECKS.map(async (c) => [c.id, await c.run(io)])));
    for (const [id, r] of Object.entries(results)) {
        assert.ok(r.state in STATES && r.detail && r.data, `${name}: ${id} answers in full`);
        assert.doesNotMatch(`${r.detail} ${r.next}`.replace(/ undefined$/, ''), /undefined|NaN|null|\[object/, `${name}: ${id}`);
        assert.equal(r.state === 'problem', !!r.next, `${name}: ${id} says what to do about a problem, and only then`);
        const [large, small] = wordsOf(TILES.find((t) => t.id === id), r);
        assert.ok(large && large.length < 50, `${name}: ${id} has a short headline`);
        assert.doesNotMatch(`${large} ${small}`, /undefined|NaN|null|false|\[object/, `${name}: the tile of ${id}`);
        if (r.state === 'problem') assert.ok(!small || !small.includes(large), `${name}: ${id} says it once`);
        const rows = detailsOf(id, r);
        for (const [k, v] of rows) assert.doesNotMatch(`${k}: ${v}`, /undefined|NaN|null|false|\[object|: $/, `${name}: the details of ${id}`);
        if (r.state === 'works') assert.ok(rows.length, `${name}: ${id} has details`);
    }
    const states = Object.fromEntries(Object.entries(results).map(([id, r]) => [id, r.state]));
    return { results, states, report: buildReport({ facts: await system(io), results }), asked: questionsFor(results).map((q) => q.id) };
}

const desktop = await look('desktop');
assert.deepEqual(desktop.states, {
    drawing: 'works', graphics: 'works', screens: 'works', recording: 'works', sound: 'works', network: 'works', bluetooth: 'works',
    power: 'works', input: 'works', x11: 'works', portals: 'works', shell: 'works', firmware: 'works', starts: 'works',
});
assert.deepEqual(desktop.report.system, {
    install: 'package', distribution: 'fedora', distribution_version: '44', kernel: '7.2.4',
    packages: '2026-05-01', versions: { gtk: '4.24.1', gjs: '1.90.1', pipewire: '1.6.10', systemd: '262' },
    processor: 'AMD Ryzen 5 5600X', cores: 6, threads: 12, memory_gb: 31,
});
assert.equal(desktop.report.workspace, '9-alpha.2');
assert.deepEqual(desktop.report.checks.graphics, {
    state: 'works', cards: [{ vendor: '1002', device: '73df', driver: 'amdgpu' }], name: 'AMD Radeon RX 6700 XT', mesa: '26.1.2', nvidia: null, renderer: 'hardware',
});
assert.deepEqual(desktop.report.checks.screens.screens, [{ width: 2560, height: 1440, hz: 144, scale: 1, rotation: 'normal' }], 'a screen that is off is left out');
assert.equal(desktop.report.checks.screens.connectors, 2);
assert.deepEqual(desktop.report.checks.network.adapters.map((a) => a.kind).sort(), ['cable', 'wifi'], 'docker0 is no adapter');
assert.equal(desktop.report.checks.sound.outputs, 1, 'the empty output does not count');
const { state: _s, ...inputs } = desktop.report.checks.input;
assert.deepEqual(inputs, { keyboards: 1, mice: 1, touchpads: 0, touchscreens: 0, pens: 2, controllers: 1 }, 'a mouse with keys is a mouse, and two pens without an address are two');
assert.equal(desktop.report.checks.shell.memory_mb, 250);
assert.equal(desktop.report.checks.shell.cpu_percent, 5, 'five parts, 1 % each');
assert.deepEqual(desktop.report.checks.shell.parts.filter((p) => ['bar', 'recover'].includes(p.name)), [
    { name: 'bar', state: 'active', restarts: 0, hours: 1, cpu_percent: 1, peak_mb: 100 },
    { name: 'recover', state: 'inactive', restarts: 0, hours: null, cpu_percent: null, peak_mb: null },
]);
assert.ok(!desktop.asked.includes('gestures') && desktop.asked.includes('game') && desktop.asked.includes('second_screen'));

const laptop = await look('laptop');
for (const id of ['drawing', 'x11', 'portals', 'shell']) assert.equal(laptop.states[id], 'problem', id);
assert.equal(laptop.states.recording, 'problem', 'no encoder helps without the rest the recorder needs');
assert.equal(laptop.report.checks.recording.installed, false);
assert.match(laptop.results.recording.detail, /cannot be recorded.*gdp plugin/);
assert.equal(laptop.report.system.kernel, '7.0.0', 'the name of a home-made kernel stays out');
assert.equal(laptop.report.system.install, 'home');
assert.deepEqual(laptop.report.checks.power.profiles, ['balanced', null], 'only the known profiles have a name');
assert.deepEqual(laptop.report.checks.portals.missing, ['ScreenCast']);
assert.equal(laptop.report.checks.recording.encoder, null);
assert.equal(laptop.report.system.processor, 'Intel Core i5-8250U');
assert.deepEqual([laptop.report.checks.input.keyboards, laptop.report.checks.input.mice, laptop.report.checks.input.touchpads], [1, 0, 1]);
assert.deepEqual([laptop.report.checks.shell.swapped_mb, laptop.report.checks.shell.unread], [50, 1]);
assert.ok(laptop.asked.includes('gestures'));

const nvidia = await look('nvidia');
assert.equal(nvidia.report.checks.graphics.nvidia, '610.42.01');
assert.match(nvidia.results.graphics.detail, /NVIDIA 610\.42\.01/);
assert.deepEqual([nvidia.states.recording, nvidia.report.checks.recording.encoder], ['works', 'x264enc']);
assert.match(nvidia.results.recording.detail, /The processor encodes/);
assert.deepEqual([nvidia.states.graphics, nvidia.report.checks.graphics.renderer], ['untested', 'unknown'], 'a render node alone proves nothing');

const virtual = await look('virtual');
assert.equal(virtual.report.checks.graphics.renderer, 'software', 'the processor draws');
assert.equal(virtual.states.graphics, 'problem');
assert.equal(virtual.states.drawing, 'untested', 'a still screen measures nothing');
assert.equal(virtual.states.sound, 'problem');
assert.equal(virtual.states.power, 'problem');
assert.deepEqual(['game', 'sound', 'sleep', 'x11'].filter((q) => virtual.asked.includes(q)), []);

const two = await look('two');
assert.deepEqual(two.report.checks.graphics.cards.map((c) => c.driver), ['xe', 'nouveau']);
assert.deepEqual([two.states.graphics, two.report.checks.graphics.renderer], ['untested', 'unknown'], 'nobody knows which of two cards draws');
assert.equal(two.states.network, 'problem', 'a network card without a driver');

// Outside Workspace the Core does not answer. That is no fault of the computer.
const elsewhere = COMPUTERS.desktop();
elsewhere.call = async () => { throw new Error('nobody there'); };
const only = (id, io) => CHECKS.find((c) => c.id === id).run(io);
for (const id of ['drawing', 'screens']) assert.equal((await only(id, elsewhere)).state, 'untested', id);
// The units stay loaded while another desktop runs.
const other = COMPUTERS.desktop({ units: ['compositor', 'bar', 'xwayland'].map((n) => unit(n, 'inactive')) });
for (const id of ['x11', 'shell']) assert.match((await only(id, other)).detail, /does not run as a session/, id);
assert.equal((await only('x11', COMPUTERS.desktop({ units: [unit('compositor'), unit('xwayland', 'inactive')] }))).state, 'problem');
for (const name of ['bar', 'wallpaper', 'notifications']) {
    const io = COMPUTERS.desktop({ units: ['compositor', 'bar', 'wallpaper', 'notifications', 'recover'].map((n) => unit(n, [name, 'recover'].includes(n) ? 'inactive' : 'active')) });
    const { state, detail, next } = await only('shell', io);
    assert.deepEqual([state, new RegExp(`^The ${name} do(es)? not run\\. \\d`).test(detail), /log out and in again$/.test(next)], ['problem', true, true], detail);
}
for (const [restarts, state, end] of [[0, 'untested', 'Still starting: the bar'], [3, 'problem', 'The bar does not run']]) {
    const found = await only('shell', COMPUTERS.desktop({ units: [unit('compositor'), unit('bar', 'activating', restarts), unit('wallpaper'), unit('notifications')] }));
    assert.deepEqual([found.state, found.detail.includes(end)], [state, true], found.detail);
}
let total = 5000;
const again = COMPUTERS.desktop();
const { call } = again;
again.call = async (...a) => (a[4] === 'GetStats' ? JSON.stringify({ frames_total: total -= 4000, window_frames: 240, fps: 60, frame_ms_avg: 1, frame_ms_max: 2 }) : call(...a));
assert.match((await only('drawing', again)).detail, /started again/);
const portal = CHECKS.find((c) => c.id === 'portals');
assert.equal((await portal.run(elsewhere)).state, 'problem');
elsewhere.call = async (...a) => { if (a[4] !== 'ListActivatableNames') throw new Error('not running'); return ['org.freedesktop.portal.Desktop']; };
assert.equal((await portal.run(elsewhere)).state, 'untested', 'a service that starts on demand is no problem');

// Helpers that are there and hang. No answer is no result.
const silent = await look('desktop', { silent: true });
for (const id of ['graphics', 'recording', 'sound', 'x11', 'shell']) assert.equal(silent.states[id], 'untested', id);
assert.equal(silent.report.checks.graphics.renderer, 'unknown');
assert.match(silent.results.graphics.detail, /eglinfo gave no answer/);

// Drawing speed. One figure hides the other: few pictures, or each of them slow.
const draw = async (stats, extra = {}) => {
    const io = COMPUTERS.desktop({ stats: { fps: 144, frame_ms_avg: 1, frame_ms_max: 2, ...stats }, ...extra });
    const { state, detail, data } = await only('drawing', io);
    assert.ok(['fps', 'average_ms', 'slowest_ms', 'frames'].every((k) => typeof data[k] === 'number'), 'the figures stay in the data');
    return { state, detail, ms: io.spent.ms };
};
const twelve = await draw({ fps: 12, frame_ms_avg: 80 });
assert.equal(twelve.state, 'problem');
assert.match(twelve.detail, /^Movement can stutter\. Only 12 pictures a second .* can show 144/);
assert.equal((await draw({ fps: 25 })).state, 'problem', '25 pictures a second, 1 ms of the processor for each');
assert.equal((await draw({ fps: 0 })).state, 'problem', 'a picture that stands still while the bar moves');
assert.equal((await draw({ fps: 144, frame_ms_avg: 17 })).state, 'problem');
assert.equal((await draw({ fps: 144 })).state, 'works');
const slowScreen = (hz) => ({ outputs: [144000, hz * 1000].map((refresh_mhz) => ({ enabled: true, orientation: 'normal', scale: 1, current_mode: { width: 1, height: 1, refresh_mhz } })) });
assert.equal((await draw({ fps: 60 }, slowScreen(60))).state, 'works', 'the window can be on the slowest screen');
assert.equal((await draw({ fps: 100 }, { outputs: slowScreen(480).outputs.slice(1) })).state, 'works', 'nobody misses 480 pictures a second');
assert.equal((await draw({ fps: 30 }, slowScreen(30))).state, 'works', 'the limit is long enough for 30 pictures a second');
const few = await draw({ fps: 24 }, slowScreen(24));
assert.equal(few.state, 'untested', 'old pictures would still count');
assert.match(few.detail, /too few to measure/);
assert.equal((await draw({ fps: 12 }, { moving: false })).state, 'untested', 'without the window nothing has to move');
assert.equal((await draw({ fps: 0, window_frames: 0 }, { moving: false })).state, 'untested', 'no picture at all since the start');

// The internet. No answer is only a problem when a cable or Wi-Fi is connected.
assert.deepEqual([desktop.report.checks.network.answered, desktop.report.checks.network.fastest_ms, desktop.report.checks.network.ipv6, desktop.report.checks.network.names], [3, 11, true, true]);
for (const [extra, state, words] of [[{ online: false }, 'untested', /^No internet behind the router\. The router answers after 1 ms, so the network of this computer works/],
    [{ online: false, router: false, quiet: true }, 'untested', /^No internet behind the router\. The router answers, so/], [{ online: false, router: false }, 'problem', /^The router does not answer/],
    [{ online: false, gateway: false }, 'problem', /^No connection to the internet/], [{ names: false }, 'problem', /cannot be found by name/], [{ online: false, connected: false }, 'untested', /Not connected/],
    [{ net: [], online: false }, 'missing', /No network adapter/], [{ net: [] }, 'works', /^3 of 3 servers answered/]]) {
    const found = await only('network', COMPUTERS.desktop(extra));
    assert.equal(found.state, state, found.detail);
    assert.match(found.detail, words);
}

assert.deepEqual([desktop.report.checks.network.router, desktop.report.checks.network.router_ms], [true, 1]);

// The details behind a tile, and who gets to see them.
const details = (id, from) => Object.fromEntries(detailsOf(id, from.results[id]));
const net = details('network', desktop);
assert.deepEqual([net.Router, net['Cloudflare, 1.1.1.1'], net['DNS server 1'], net['DNS server 2'], net['Asked through'], net['Looking up a name']],
    ['192.168.7.1, answers in 0.8 ms', '11 ms', '192.168.7.1', 'fe80::1c2d', '127.0.0.53', '13 ms']);
assert.deepEqual([details('sound', desktop).Output, details('input', laptop).Keyboard, details('screens', desktop)['DP-1, DELL U2720Q']], ['Marlas Headphones', 'Marlas Headphones', '2560 × 1440, 144 Hz']);
assert.equal(details('power', laptop).Battery, '78 % full, holds 84 % of what it held when it was new, 1 charge');
assert.deepEqual([details('bluetooth', desktop)['Turned on'], details('bluetooth', desktop)['Devices that are paired'], details('bluetooth', desktop)['Devices that are connected']], ['Yes', '1', '0']);
assert.equal(details('shell', desktop).Bar, 'Running, 1 hour, 1.0 % of one core, at most 100 MB');
{
    const [slot, vram] = ['/sys/bus/pci/devices/0000:01:00.0', '/sys/class/drm/card0/device/mem_info_vram'];
    const io = COMPUTERS.desktop();
    const { read } = io;
    const link = { [`${slot}/current_link_speed`]: '2.5 GT/s PCIe', [`${slot}/max_link_speed`]: '16.0 GT/s PCIe', [`${slot}/current_link_width`]: '16', [`${slot}/max_link_width`]: '16', [`${vram}_total`]: `${24 * 1024 ** 3}`, [`${vram}_used`]: `${300 * 1024 ** 2}` };
    io.read = (path) => link[path] ?? read(path);
    const rows = Object.fromEntries(detailsOf('graphics', await only('graphics', io)));
    assert.deepEqual([rows.Slot, rows.Memory, rows['Maker and number']], ['PCIe 1.0 x16 right now, PCIe 4.0 x16 at most', '24 GB, 300 MB in use', 'AMD, 1002:73df'], 'a card that saves power');
}

// Servers with IPv6 are the internet too.
{
    const { states, results } = await look('desktop', { only6: true });
    assert.equal(states.network, 'works');
    assert.equal(wordsOf(TILES.find((t) => t.id === 'network'), results.network)[1], 'Cable and Wi-Fi, over IPv6');
}

// The sleep test tells only what it saw.
for (const [found, words] of [
    [{ seconds: 38, by_itself: true, lost: [], back: ['network', 'sound', 'screens'] }, 'It slept for 38 seconds. The picture, the sound and the network are back.'],
    [{ seconds: 1, by_itself: false, lost: [], back: ['network'] }, 'It slept for 1 second, until somebody woke it. The network is back.'],
    [{ seconds: 38, by_itself: true, lost: [], back: [] }, 'It slept for 38 seconds.'],
    [{ seconds: 38, by_itself: true, lost: ['network', 'screens'], back: ['sound'] }, 'It slept for 38 seconds. Not back yet: a screen and the network.']]) {
    assert.equal(sleepWords({ result: 'woke', ...found }), words);
}

// Who keeps the computer awake.
const agents = ['sleep', 'T3 Code', 'Agents are\u202e working', 'block', 1000, 5];
const film = ['idle:sleep', 'VLC', '', 'block', 1000, 6];
for (const [blockers, tile, words] of [
    [[agents], /^T3 Code holds it off right now$/, 'T3 Code keeps this computer awake: "Agents are working". Close it or let it finish, then try again.'],
    [[agents, agents, film], /^T3 Code and VLC hold it off right now$/, 'T3 Code and VLC keep this computer awake. Close them or let them finish, then try again.'],
    [[agents, film, ['sleep', '', 'x', 'block', 0, 7]], /^T3 Code and 2 more hold it off right now$/, 'T3 Code and 2 more keep this computer awake. Close them or let them finish, then try again.']]) {
    const io = COMPUTERS.desktop({ blockers });
    const found = await only('power', io);
    assert.match(wordsOf(TILES.find((t) => t.id === 'power'), found)[1], tile);
    assert.equal(sleepWords({ result: 'held off', by: await blockersOf(io) }), words);
    assert.ok(!reportText(buildReport({ results: { power: found }, tests: { sleep: { result: 'held off', by: await blockersOf(io) } } })).includes('T3 Code'), 'the report does not name the app');
}
assert.deepEqual(await blockersOf(COMPUTERS.desktop()), [], 'who only wants to know before it sleeps holds nothing off');

// A source folder tells where it is in the history.
const folder = (extra) => system(COMPUTERS.desktop({ root: '/home/marla/Workspace/desktop', files: { '/home/marla/Workspace/desktop/BUILD-INFO': '' }, ...extra }));
{
    const [clean, changed, bare] = await Promise.all([folder(), folder({ changed: true }), folder({ git: false })]);
    assert.deepEqual([clean.workspace, clean.build], ['b984a9d9', { day: '2026-12-29', number: 2526, changed: false }]);
    assert.deepEqual([changed.workspace, buildReport({ facts: changed }).workspace, bare.workspace, bare.build], ['b984a9d9-dirty', 'b984a9d9-dirty', null, null]);
}

// The computer and its BIOS.
assert.deepEqual(desktop.report.checks.firmware, { state: 'works', maker: 'ASUS', model: null, board_maker: 'ASUS', board: 'TUF GAMING B550-PLUS', bios: '2806', bios_date: '2022-10-27',
    uefi: true, secure_boot: false, tpm: 2, virtualization: true, iommu: false, threads: null, sleep: null, largest_bar_mb: 16384 });
assert.match(desktop.results.firmware.detail, /^ASUS TUF GAMING B550-PLUS, BIOS 2806 from 2022-10-27, UEFI, Secure Boot off, Resizable BAR on, TPM 2, virtualization on$/);
assert.deepEqual([laptop.report.checks.firmware.model, laptop.report.checks.firmware.bios, laptop.report.checks.firmware.secure_boot, laptop.report.checks.firmware.sleep], ['ThinkPad T480', 'N24ET76W (1.51)', true, 'deep']);
assert.equal(virtual.states.firmware, 'missing', 'a computer that tells nothing');
const model = (name) => buildReport({ results: { firmware: { state: 'works', data: { model: name } } } }).checks.firmware.model;
for (const name of ['XPS 13 9310', 'HP EliteBook 840 G8 Notebook PC', 'Laptop 13 (AMD Ryzen 7040Series)', 'MacBookPro12,1', 'MS-7C91', 'Swift SF314-43', 'Snowflake 2', 'ROG STRIX X570-E GAMING', 'ThinkSystem SR650', 'Server Board S2600', 'SER', 'SER5 Pro', 'F.20', '1.2.3.4']) assert.equal(model(name), name);
for (const secret of ['a4c3f0123456', 'deadbeefcafe4711deadbeefcafe4711', '4c4c4544-0042-4b10-8052-b4c04f4d5132', 'PF1234567', 'x'.repeat(70), '/home/marla', 'a\nb',
    'SN-4711-SECRET', 'Box S/N 4711', 'S/N4711', 'SN4711', 'S.N. 4711', 'Ser. No. 4711', 'SerNo 4711', 'Ser.-Nr. 4711', 'BoxSN4711', 'Serial 4711', '192.168.7.23', '10.0.0.2', 'A4-C3-F0-12-34-56', 'Box a4 c3 f0 12 34 56']) {
    const { model, board, bios } = buildReport({ results: { firmware: { state: 'works', data: { model: secret, board: secret, bios: secret } } } }).checks.firmware;
    assert.deepEqual([model, board, bios], [null, null, null], secret);
}
// A name that the person gave to a part, or to the computer.
const owned = (name, people, host) => buildReport({ facts: { owner: { people, host } }, results: { firmware: { state: 'works', data: { model: name } } } }).checks.firmware.model;
for (const [name, people, host, shown] of [
    ['Marlas Box', ['marla', 'Marla Example'], 'pc', true], ['Box of Marla', ['marla'], 'pc', false], ['EXAMPLE-PC', ['marla', 'Marla Example'], 'pc', false], ['Marla-ThinkPad', ['root'], 'marla-thinkpad', false],
    ['ThinkPad T480', ['marla'], 'thinkpad', true], ['ThinkPad T480', ['marla'], 'marla-thinkpad', true], ['Tower', ['marla'], 'tower', false], ['MS-7C91', ['ms'], '', true]]) {
    assert.equal(owned(name, people, host), shown ? name : null, `${name} of ${people}`);
}

// Starts and crashes, from the lines of the session script.
const day = (n) => `2026-12-${n}T12:00:00Z`;
for (const [log, state, words, data] of [
    [[...login('fine', day(20)), ...login('running', day(21), 7)], 'works', /No crash in the last 2 logins/, { sessions: 2 }],
    [login('failed', day(22)), 'problem', /^Workspace could not start\. On 22 December.*ended the login/, { failed: 1, crashes: 5, result: 'core-dump', status: 11 }],
    // Five crashes over a long day are not a start that failed.
    [login('failed', day(22)).map((l) => l.replace(' gave_up=1', '')), 'problem', /^Workspace crashed\./, { failed: 0, crashes: 5 }],
    [login('fine', day(22)).map((l) => l.replace('rc=0', 'rc=1')), 'problem', /^Workspace could not start/, { failed: 1, crashes: 0 }],
    [[...login('crashed', day(22)), ...login('fine', day(23))], 'problem', /^Workspace crashed\. The login of 22 December.* had 1 crash\. /, { crashes: 1, status: 11 }],
    [[...login('stopped', day(24)), ...login('running', day(25), 7)], 'problem', /^The computer stopped while Workspace ran\. The login of 24 December/, { stopped: 1 }],
    [login('killed', day(24)), 'problem', /^The login ended by itself/, { killed: 1 }],
    [[...login('stopped', day(10)), ...[11, 12, 13, 14, 15].flatMap((d) => login('fine', day(d)))], 'works', /last 5 logins/, { stopped: 0 }],
    // The next login starts before the last one has ended.
    [[login('fine', day(20), 1)[0], ...login('fine', day(20), 2), login('fine', day(20), 1)[1]], 'works', /last 2 logins/, {}],
    // Lines of an older version have no process.
    [['=== workspace session start: 2026-12-19T12:00:00Z ==='], 'untested', /No start/, null]]) {
    const io = COMPUTERS.desktop({ log, files: { '/proc/7/stat': '7 (bash) S' } });
    const found = await only('starts', io);
    assert.equal(found.state, state, found.detail);
    assert.match(found.detail, words);
    const report = buildReport({ results: { starts: found } }).checks.starts;
    for (const [k, v] of Object.entries(data ?? {})) assert.equal(report[k], v, `${k}: ${found.detail}`);
}
const tried = buildReport({ tests: { microphone: { result: 'heard', loudest_percent: 41.7 }, sleep: { result: 'woke', by_itself: true, seconds: 38, lost: ['network'] } } }).tests;
assert.deepEqual(tried, { microphone: { result: 'heard', loudest_percent: 42 }, sleep: { result: 'woke', by_itself: true, seconds: 38, lost: ['network'] } });

// What the desktop can do without.
for (const name of ['org.freedesktop.UPower.PowerProfiles', 'net.hadess.PowerProfiles']) {
    const io = COMPUTERS.desktop();
    const { call } = io;
    io.call = (...a) => (a[4] === 'Get' && (a[1] !== name || a[2] !== `/${name.replaceAll('.', '/')}` || a[5][0] !== name) ? Promise.reject(new Error('no such name')) : call(...a));
    assert.equal((await only('power', io)).data.profiles[0], 'balanced', name);
}
const sources = await look('desktop', { sources: 0 });
assert.deepEqual([sources.states.portals, sources.report.checks.portals.screen_sources], ['problem', 0]);
assert.equal((await look('desktop', { sources: 2 })).states.portals, 'problem', 'single windows only');
{
    const io = COMPUTERS.desktop();
    const { call } = io;
    io.call = (...a) => (a[5]?.[1] === 'AvailableSourceTypes' ? Promise.reject(new Error('no answer in time')) : call(...a));
    const { state, data } = await only('portals', io);
    assert.deepEqual([state, data.screen_sources], ['untested', null], 'no answer is no screen that works');
}
{
    const io = COMPUTERS.desktop();
    const { read } = io;
    io.read = (path) => (path.startsWith('/run/udev/') ? null : read(path));
    assert.equal((await only('input', io)).state, 'untested', 'devices without the notes of udev');
}
for (const [pipewire, state] of [['inactive', 'untested'], ['failed', 'problem']]) {
    const io = COMPUTERS.desktop({ pipewire });
    const { run } = io;
    io.run = (argv, ms) => { assert.notEqual(argv[0], 'pw-dump', 'pw-dump would start PipeWire'); return run(argv, ms); };
    assert.equal((await only('sound', io)).state, state, pipewire);
}

// All that a check waits for fits into its limit, also when nothing answers.
for (const c of CHECKS) {
    for (const extra of [{}, { silent: true }, { stats: { fps: 24, frame_ms_avg: 1, frame_ms_max: 1 }, ...slowScreen(24) }]) {
        const io = COMPUTERS.desktop(extra);
        await c.run(io);
        // The answers between two looks at the drawing speed take no time worth counting.
        const most = c.id === 'drawing' ? Math.min(io.spent.ms, 13_000) : io.spent.ms;
        assert.ok(most <= limitOf(c), `${c.id}: ${most} ms`);
    }
}

// Private facts, in every place that a check or a person could put them.
const quiet = (report) => {
    const out = reportText(report).toLowerCase();
    for (const secret of PRIVATE) assert.ok(!out.includes(secret.toLowerCase()), `${secret} is not in the report`);
};
for (const { report } of [desktop, laptop, nvidia, virtual, two]) quiet(report);
const poison = (value, secret) => {
    if (Array.isArray(value)) return [...value.map((v) => poison(v, secret)), secret, { name: secret }];
    if (value && typeof value === 'object') return { ...Object.fromEntries(Object.entries(value).map(([k, v]) => [k, poison(v, secret)])), hostname: secret, extra: { secret } };
    return typeof value === 'string' ? `${secret} ${value}` : secret;
};
const OTHERS = ['MarlasWifi', 'Marlas Headphones', 'DELL U2720Q', 'GSM', 'firefox'];
for (const secret of PRIVATE) {
    const results = poison(laptop.results, secret);
    // The names of the computer, the board and the BIOS are the only ones a maker writes freely. What the person named stays out.
    if (OTHERS.includes(secret)) for (const name of ['model', 'board', 'bios']) delete results.firmware.data[name];
    const facts = await system(COMPUTERS.laptop());
    const report = buildReport({ facts: { ...poison(facts, secret), owner: facts.owner }, results, tests: { microphone: { result: secret, loudest_percent: secret }, sleep: { result: secret, lost: [secret], at: secret }, [secret]: {} }, answers: { sound: secret, lock: 'works', [secret]: 'works' } });
    quiet(report);
    assert.deepEqual(report.answers, { lock: 'works' });
    assert.deepEqual(report.tests, { microphone: { result: null, loudest_percent: null }, sleep: { result: null, by_itself: null, seconds: null, lost: [null] } });
}
// The processor and the version, which others can name.
const facts = (f) => { const r = buildReport({ facts: f }); return { processor: r.system.processor, workspace: r.workspace, distribution: r.system.distribution }; };
for (const secret of PRIVATE) {
    for (const [processor, shown] of [[secret, null], [`AMD Ryzen ${secret}`, 'AMD Ryzen'], [`Intel ${secret}`, 'Intel'], [`QEMU Virtual CPU version ${secret}`, 'QEMU Virtual CPU'],
        [`Intel(R) Core(TM) i5-8250U CPU @ ${secret}`, 'Intel Core i5-8250U'], [`AMD Ryzen 5 5600X 6-Core Processor ${secret}`, 'AMD Ryzen 5 5600X']]) {
        assert.equal(facts({ processor }).processor, shown, processor);
    }
    for (const workspace of [secret, `${secret}-3-g1234567`, `local/${secret}`, `1-${secret}`, `1-alpha.2-${secret}`, `nightly-${secret}`, `preview-${secret}`]) {
        assert.equal(facts({ workspace }).workspace, null, workspace);
    }
    assert.equal(facts({ distribution: secret }).distribution, 'other', 'a system somebody built and named');
}
for (const [processor, shown] of [
    // A maker, a series and one number. The rest of the name can be anything, on a virtual machine.
    ['AMD Ryzen 5 5600X 6-Core Processor S-4711', 'AMD Ryzen 5 5600X'], ['QEMU Virtual CPU version 2.5+ SN4711', 'QEMU Virtual CPU'], ['AMD Ryzen SN4711', 'AMD Ryzen'], ['AMD Ryzen S-4711', 'AMD Ryzen'],
    ['Intel Xeon Processor (Skylake, IBRS)', 'Intel Xeon Processor'], ['AMD EPYC-Rome Processor', 'AMD EPYC-Rome Processor'], ['Common KVM processor', 'Common KVM processor'],
    ['13th Gen Intel(R) Core(TM) i7-1360P', '13th Gen Intel Core i7-1360P'], ['Intel(R) Core(TM) Ultra 7 155H', 'Intel Core Ultra 7 155H'], ['11th Gen Intel(R) Core(TM) i7-1165G7 @ 2.80GHz', '11th Gen Intel Core i7-1165G7'],
    ['Intel(R) Xeon(R) CPU E5-2670 v3 @ 2.30GHz', 'Intel Xeon E5-2670 v3'], ['Intel(R) Xeon(R) Gold 6248R CPU @ 3.00GHz', 'Intel Xeon Gold 6248R'], ['Intel(R) N100', 'Intel N100'],
    ['Intel(R) Celeron(R) N4020 CPU @ 1.10GHz', 'Intel Celeron N4020'], ['Intel(R) Core(TM) m3-7Y30 CPU @ 1.00GHz', 'Intel Core m3-7Y30'], ['Intel(R) Atom(TM) x5-Z8350 CPU @ 1.44GHz', 'Intel Atom x5-Z8350'],
    ['Intel(R) Core(TM)2 Duo CPU     T7500  @ 2.20GHz', 'Intel Core2 Duo T7500'], ['Intel(R) Core(TM) i7 CPU       M 620  @ 2.67GHz', 'Intel Core i7 M 620'], ['Intel(R) Core(TM) i9-14900K', 'Intel Core i9-14900K'],
    ['Intel(R) Core(TM) 5 210H', 'Intel Core 5 210H'], ['AMD Ryzen 7 7800X3D 8-Core Processor', 'AMD Ryzen 7 7800X3D'], ['AMD Ryzen AI 9 HX 370 w/ Radeon 890M', 'AMD Ryzen AI 9 HX 370'],
    ['AMD Ryzen 5 PRO 4650U with Radeon Graphics', 'AMD Ryzen 5 PRO 4650U'], ['AMD Ryzen Threadripper PRO 5995WX 64-Cores', 'AMD Ryzen Threadripper PRO 5995WX'], ['AMD EPYC 7763 64-Core Processor', 'AMD EPYC 7763'],
    ['AMD FX(tm)-8350 Eight-Core Processor', 'AMD FX-8350'], ['AMD A10-7850K APU with Radeon(TM) R7 Graphics', 'AMD A10-7850K'], ['AMD Athlon(tm) II X4 640 Processor', 'AMD Athlon II X4 640'],
    ['AMD Ryzen Z1 Extreme', 'AMD Ryzen Z1 Extreme'], ['AMD Custom APU 0405', 'AMD Custom APU 0405'], ['AMD RYZEN AI MAX+ 395 w/ Radeon 8060S', 'AMD RYZEN AI MAX+ 395']]) {
    assert.equal(facts({ processor }).processor, shown, processor);
    assert.equal(facts({ processor: shown }).processor, shown, 'the site reads the report the same way');
}
const card = (name) => buildReport({ results: { graphics: { state: 'works', data: { name } } } }).checks.graphics.name;
for (const name of ['AMD Radeon RX 7900 XTX', 'AMD Radeon 780M Graphics', 'AMD Radeon Vega 8 Graphics', 'AMD Custom GPU 0405', 'AMD Radeon R9 200 Series', 'NVIDIA GeForce RTX 4070 Ti SUPER',
    'NVIDIA GeForce RTX 3060 Laptop GPU', 'NVIDIA GeForce MX450', 'NVIDIA RTX A2000', 'Intel UHD Graphics 620', 'Intel Arc A770 Graphics', 'Intel Iris Xe Graphics', 'Apple M1']) assert.equal(card(name), name);
for (const secret of [...PRIVATE, 'SN4711']) assert.deepEqual([card(secret), card(`AMD Radeon RX 580 ${secret}`), card(`Intel ${secret}`)], [null, 'AMD Radeon RX 580', 'Intel'], secret);
// The day of the packages, one kind of system after the other.
const from = async (files) => (await system({ ...COMPUTERS.desktop(), read: (f) => files[f] ?? null, list: (dir) => Object.keys(files).filter((f) => f.startsWith(`${dir}/`)).map((f) => f.slice(dir.length + 1)),
    changed: (f) => (typeof files[f] === 'number' ? files[f] : null) })).packages;
assert.equal(await from({ '/etc/os-release': 'ID=opensuse-tumbleweed\nVERSION_ID="20261228"\n', '/usr/lib/sysimage/rpm/Packages.db': 1 }), '2026-12-28', 'the snapshot, not the day of the last package');
assert.equal(await from({ '/etc/os-release': 'ID=nixos\nVERSION_ID="26.11"\n', '/run/current-system/nixos-version': '26.11.20261228.c0e0185' }), '2026-12-28');
assert.equal(await from({ '/etc/os-release': 'ID=arch\n', '/var/lib/pacman/sync/core.db': 1_777_000_000, '/var/lib/pacman/sync/extra.db': 1_777_636_800, '/var/lib/pacman/sync/extra.db.sig': 1_800_000_000 }), '2026-05-01');
assert.equal(await from({ '/etc/os-release': 'ID=ubuntu\nVERSION_ID="26.04"\n', '/var/lib/dpkg/status': 1_777_636_800 }), '2026-05-01');
assert.equal(await from({ '/etc/os-release': 'ID=void\n' }), null);
for (const workspace of ['1', 'v1', '1.1', '1-alpha', 'v1-alpha.2', 'v1-rc', '1.1-rc.2', '1.1-alpha', '1-alpha-12-gb984a9d9', '1alpha.r2411.gb984a9d', 'nightly-20260910-abc1234', 'preview-20261229-8d23d46ab3', 'nightly-7-gb984a9d9', 'b984a9d9', 'b984a9d9-dirty', 'v1-beta-3-g1234567-dirty']) {
    assert.equal(facts({ workspace }).workspace, workspace);
}
// The same facts alone, where the shape of a field could let a single word through.
const word = buildReport({ facts: await system(COMPUTERS.desktop()), results: { shell: { state: 'works', data: { parts: [{ name: 'runner-deadbeefcafe4711deadbeefcafe4711', state: 'active' }] } } } });
quiet(word);

// The size: every list too long, every number large, a note in emoji.
const long = Array(500);
const big = buildReport({
    facts: Object.fromEntries(Object.keys(desktop.report.system).map((k) => [k, 1e9]).concat([['processor', 'Processor '.repeat(12)], ['workspace', '9-alpha.2']])),
    results: {
        graphics: { state: 'untested', data: { cards: long.fill({ vendor: 'ffff', device: 'ffff', driver: 'x'.repeat(32) }) } },
        screens: { state: 'untested', data: { screens: Array(500).fill({ width: 65536, height: 65536, hz: 1999.9, scale: 9.99, rotation: 'x'.repeat(16) }) } },
        network: { state: 'untested', data: { adapters: Array(500).fill({ kind: 'cable', driver: 'x'.repeat(32) }) } },
        firmware: { state: 'untested', data: { maker: 'Supermicro', model: 'x'.repeat(60), board: 'x'.repeat(60), bios: 'x'.repeat(60), largest_bar_mb: 1e7 } },
        shell: { state: 'untested', data: { parts: Array(500).fill({ name: 'trash-cleanup', state: 'deactivating', restarts: 999999 }) } },
    },
    answers: Object.fromEntries(QUESTIONS.map((q) => [q.id, 'not tried'])), note: '😀'.repeat(5000),
});
assert.ok(Buffer.byteLength(reportText(big)) <= REPORT_MAX_BYTES, `${Buffer.byteLength(reportText(big))} bytes`);
assert.equal([...big.note].length, NOTE_MAX);
assert.equal(cleanNote(' one\u0000\u202e\ntwo\ud800 '), 'one\ntwo');
assert.equal(facts({ processor: `Intel ${'Core '.repeat(300)}` }).processor.length <= 120, true, 'no text over 120 characters');
assert.doesNotThrow(() => reportText(buildReport({})));
console.log('workspace-check: all passed');
