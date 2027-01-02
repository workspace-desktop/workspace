// Runs the old check with made-up computers and writes down everything it asked and what it
// made of the answers. tests/same.rs gives the new check the same answers and compares.
// Run by `cargo test`, with node or bun.

import { SERVERS, CHECKS, system } from '../../../tools/workspace-check/lib/checks.js';
import { detailsOf } from '../../../tools/workspace-check/lib/details.js';
import { buildReport, questionsFor, reportText } from '../../../tools/workspace-check/lib/report.js';
import { TILES, sleepWords, wordsOf } from '../../../tools/workspace-check/lib/tiles.js';
import { BOOT, COMPUTERS, PRIVATE, login, unit } from '../../../tools/workspace-check/tests/computers.js';

/** Writes every answer of `io` into `tape`, by what was asked. */
function recorded(io) {
    const tape = {};
    const note = (key, value) => {
        (tape[JSON.stringify(key)] ??= []).push(value === undefined ? null : value);
        return value;
    };
    const wrap = { root: io.root, log: io.log, moving: io.moving };
    for (const name of ['read', 'list', 'changed', 'link', 'has', 'monotonic', 'owner', 'config']) {
        wrap[name] = (...args) => note([name, ...args], io[name](...args));
    }
    wrap.shellMemory = () => note(['shellMemory'], io.shellMemory());
    wrap.agentInstalled = () => note(['agentInstalled'], io.agentInstalled());
    wrap.versions = async () => note(['versions'], await io.versions());
    wrap.sleep = (ms) => io.sleep(ms);
    wrap.run = async (argv, ms) => note(['run', argv], await io.run(argv, ms));
    wrap.answers = async (address) => note(['answers', address], await io.answers(address));
    wrap.internet = async (servers) => note(['internet', servers], await io.internet(servers));
    wrap.call = async (bus, name, path, iface, method, args = []) => {
        const key = ['call', name, path, iface, method, args];
        try {
            return note(key, await io.call(bus, name, path, iface, method, args));
        } catch (e) {
            note(key, null);
            throw e;
        }
    };
    return { io: wrap, tape };
}

/** What the buttons on the question pages can have found. */
const TESTS = [
    {},
    { microphone: { result: 'heard', loudest_percent: 61.5 }, sleep: { result: 'woke', by_itself: true, seconds: 41, lost: ['network'], back: ['sound'] } },
    { sleep: { result: 'held off', by: [{ who: 'VLC', why: 'Playing' }], by_itself: null, seconds: null, lost: [] } },
];
const NOTE = '  The second screen\u0000 stays \t black.\n\nNext line \u200b\ufeff\u{1F600} ' + 'x'.repeat(600);

async function look(name, io, tests = 0) {
    const { io: tapped, tape } = recorded(io);
    const results = {};
    for (const c of CHECKS) results[c.id] = await c.run(tapped);
    const facts = await system(tapped);
    const asked = questionsFor(results).map((q) => q.id);
    const answers = Object.fromEntries(asked.map((id, i) => [id, ['works', 'problem', 'not tried'][i % 3]]));
    const input = { facts, results, answers, tests: TESTS[tests], note: tests ? NOTE : '' };
    return {
        name, root: io.root, log: io.log, moving: io.moving, tape, results, facts, asked, answers, tests: TESTS[tests], note: input.note,
        report: reportText(buildReport(input)),
        words: Object.fromEntries(CHECKS.map((c) => [c.id, wordsOf(TILES.find((t) => t.id === c.id), results[c.id])])),
        details: Object.fromEntries(CHECKS.map((c) => [c.id, detailsOf(c.id, results[c.id])])),
    };
}

const desktop = (extra) => COMPUTERS.desktop(extra);
const cases = [];
const add = async (name, io, tests) => cases.push(await look(name, io, tests));

let n = 0;
for (const name of Object.keys(COMPUTERS)) await add(name, COMPUTERS[name](), n++ % 3);
await add('silent', desktop({ silent: true }), 1);

const OFF = ['compositor', 'bar', 'xwayland'].map((u) => unit(u, 'inactive'));
const ALL = ['compositor', 'bar', 'wallpaper', 'notifications', 'recover'];
await add('another desktop', desktop({ units: OFF }), 2);
await add('bridge off', desktop({ units: [unit('compositor'), unit('xwayland', 'inactive')] }));
await add('no systemctl answer', desktop({ units: undefined }));
for (const off of ['bar', 'wallpaper', 'notifications']) {
    await add(`no ${off}`, desktop({ units: ALL.map((u) => unit(u, [off, 'recover'].includes(u) ? 'inactive' : 'active')) }));
}
await add('two parts failed', desktop({ units: [unit('compositor'), unit('bar', 'failed', 2), unit('wallpaper', 'inactive'), unit('widgets', 'failed', 1)] }));
await add('bar starting', desktop({ units: [unit('compositor'), unit('bar', 'activating'), unit('wallpaper'), unit('notifications')] }));
await add('bar restarting', desktop({ units: [unit('compositor'), unit('bar', 'activating', 3), unit('wallpaper'), unit('notifications')] }));

const draw = (stats, extra = {}) => desktop({ stats: { fps: 144, frame_ms_avg: 1, frame_ms_max: 2, ...stats }, ...extra });
const screens = (...hz) => ({ outputs: hz.map((h) => ({ enabled: true, orientation: 'flipped-270', scale: 1.5, mm_width: 597, mm_height: 336, name: 'HDMI-A-1', model: 'Some\u0000 Screen  with a very long name '.repeat(4), current_mode: { width: 1920, height: 1200, refresh_mhz: h * 1000 } })) });
await add('12 pictures', draw({ fps: 12, frame_ms_avg: 80 }));
await add('no pictures', draw({ fps: 0 }));
await add('slow pictures', draw({ frame_ms_avg: 17.35, frame_ms_max: 40.05 }));
await add('two screens', draw({ fps: 60 }, screens(144, 60)));
await add('fast screen', draw({ fps: 100 }, screens(480)));
await add('slow screen', draw({ fps: 30 }, screens(30)));
await add('24 Hz', draw({ fps: 24 }, screens(24)));
await add('still, no window', draw({ fps: 12 }, { moving: false }));
await add('nothing since the start', draw({ fps: 0, window_frames: 0 }, { moving: false }));
await add('no screen on', desktop({ outputs: [{ enabled: false }] }));
let total = 5000;
const again = desktop();
const { call } = again;
again.call = async (...a) => (a[4] === 'GetStats' ? JSON.stringify({ frames_total: total -= 4000, window_frames: 240, fps: 60, frame_ms_avg: 1, frame_ms_max: 2 }) : call(...a));
await add('Workspace started again', again);

const nobody = desktop();
nobody.call = async () => { throw new Error('nobody there'); };
await add('no bus', nobody);
const onDemand = desktop();
onDemand.call = async (...a) => {
    if (a[4] !== 'ListActivatableNames') throw new Error('not running');
    return ['org.freedesktop.portal.Desktop'];
};
await add('portal not started', onDemand);
await add('no screen to share', desktop({ sources: 2 }));
await add('no source types', desktop({ sources: 0, portal: 'nothing' }));

await add('offline', desktop({ online: false }));
await add('offline, quiet router', desktop({ online: false, router: false, quiet: true }));
await add('offline, dead router', desktop({ online: false, router: false }));
await add('offline, no router', desktop({ online: false, gateway: false }));
await add('offline, not connected', desktop({ online: false, connected: false }));
await add('offline, no adapter', desktop({ online: false, net: [] }));
await add('only IPv6', desktop({ only6: true }));
await add('no names', desktop({ names: false }));
await add('a 2.5 Gbit cable', desktop({ files: { '/sys/class/net/enp5s0/speed': '2500\n', '/sys/class/net/wlxa4c3f0123456/speed': '-1\n' } }));

await add('pipewire failed', desktop({ pipewire: 'failed' }));
await add('pipewire not running', desktop({ pipewire: 'inactive' }));
await add('no outputs', desktop({ audio: [] }));
await add('no bluetooth', desktop({ bluetooth: undefined }));
await add('held off', desktop({ blockers: [['sleep:idle', 'T3 Code', 'An agent works', 'block', 1, 2], ['sleep', 'VLC', '', 'block', 1, 3], ['sleep', '', 'x', 'block', 1, 4]] }), 2);
await add('no sleep', desktop({ sleep: 'no' }));
await add('no login service', desktop({ sleep: undefined }));
const noLogin = desktop();
const own = noLogin.call;
noLogin.call = async (...a) => {
    if (a[4] === 'CanSuspend') throw new Error('nobody');
    return own(...a);
};
await add('no login answer', noLogin);
await add('laptop without backlight', desktop({ files: { '/sys/class/power_supply/BAT0/type': 'Battery\n', '/sys/class/power_supply/BAT0/charge_full': '3000\n', '/sys/class/power_supply/BAT0/charge_full_design': '4000\n' } }));
await add('no keyboard', desktop({ input: [{ kinds: ['MOUSE'], phys: 'usb-9/input0', uniq: '' }] }));
await add('no input', desktop({ input: [] }));
await add('unknown input', desktop({ input: [{ kinds: [], phys: 'usb-9/input0', uniq: '' }] }));

await add('no encoder', desktop({ recorder: 'none: no encoder works\n' }));
await add('recorder says nonsense', desktop({ recorder: 'what\n' }));
await add('no card', desktop({ cards: [] }));
await add('no render node', desktop({ render: false }));
await add('no driver', desktop({ cards: [['1002', '73df', null]] }));
await add('no eglinfo', desktop({ egl: undefined }));
await add('no mesa', desktop({ mesa: undefined, dmi: {} }));

const at = (how, day, pid) => login(how, `2026-12-0${day}T08:05:00+01:00`, pid);
const logs = {
    crashed: [...at('fine', 1, 1), ...at('crashed', 2, 2), ...at('fine', 3, 3)],
    failed: [...at('crashed', 1, 1), ...at('failed', 2, 2)],
    stopped: [...at('fine', 1, 1), ...at('stopped', 2, 2)],
    killed: [...at('fine', 1, 1), ...at('killed', 2, 2), ...at('running', 3, 3)],
    many: [1, 2, 3, 4, 5, 6, 7].flatMap((d) => at('fine', d, d)),
    empty: [],
};
for (const [name, log] of Object.entries(logs)) await add(`log ${name}`, desktop({ log, files: { '/proc/3/stat': '3 (x) S' } }));

await add('source folder', desktop({ root: '/home/marla/Projects/workspace/desktop', files: { '/home/marla/Projects/workspace/desktop/BUILD-INFO': '' }, changed: true }));
await add('source folder without git', desktop({ root: '/home/marla/src/desktop', files: { '/home/marla/src/desktop/BUILD-INFO': '' }, git: false }));
await add('tumbleweed', desktop({ os: ['opensuse-tumbleweed', '20261228'] }));

// Names that must not get in, and values of every wrong shape.
const STRINGS = [
    ...PRIVATE, '', ' ', 'AMD Ryzen 9 9950X3D 16-Core Processor', 'Intel(R) Core(TM) Ultra 9 285K', '13th Gen Intel(R) Core(TM) i7-13700H', 'Intel(R) Xeon(R) CPU E5-2680 v4 @ 2.40GHz',
    'Intel(R) Core(TM)2 Duo CPU     T7500  @ 2.20GHz', 'AMD Ryzen AI 9 HX 370 w/ Radeon 890M', 'AMD Ryzen AI MAX+ 395', 'AMD Ryzen Threadripper PRO 7995WX 96-Cores', 'AMD EPYC-Rome Processor', 'AMD FX-8350 Eight-Core Processor',
    'Intel(R) CPU version 7', 'Intel Core i7 CPU CPU 920', 'Common KVM processor', 'Common 32-bit KVM processor', 'QEMU Virtual CPU version 2.5+', 'VirtualApple @ 2.50GHz', 'Marlas own processor 3000',
    'Intel Core i5-8250U\u00a0CPU', 'AMD Radeon RX 7900 XTX', 'NVIDIA GeForce RTX 5090 Laptop GPU', 'Intel Arc B580 Graphics', 'AMD Radeon 780M', 'AMD Radeon Graphics', 'NVIDIA Marla', 'Apple M4',
    '9-alpha.2', 'v1', 'v1.2', '1.0-beta.3.r5.g1a2b3c4d', 'nightly', 'nightly-20261231-1a2b3c4d', 'preview-20261231-abcdef', 'b984a9d9', 'b984a9d9-dirty', 'v0.3-14-g1a2b3c4d-dirty', '1234567', '123456', 'abcdef0123',
    'abcdef01234', 'b984a9d9-3-g1a2b3c4d', 'marla-branch', 'fedora', 'arch', 'marlaos', 'rolling', '44', '26.04', '13.2.1', '7.2.4-200.fc44.x86_64', '7.0.0-rc2+', '7.0.0-marla', '2026-12-28', '4.24.1', '262',
    'TUF GAMING B550-PLUS (WI-FI)', 'ThinkPad T480', 'MS-7C91', 'X870E AORUS MASTER', 'Latitude 7490', 'S/N 1234', 'S.N 99', 'SN:12', 'SN', 'Snapdragon', 'SN123', 'sn-456', 'Serial', 'ser no 4', 'Ser. Nr', '1234567', 'a4c3f0123456',
    'a4-c3-f0-12-34-56', 'a4 c3 f0 12 34 56', '10.0.0.1', '127.0.0.1', '192.168.1.1', '200.1.1.1', 'marla laptop', "Marla's PC", 'MARLA-THINKPAD 2', 'Example Board', 'thinkpad', 'Äpfel', 'x'.repeat(61), 'x'.repeat(121),
];
const OWNERS = [{ people: ['marla', 'Marla Example'], host: 'marla-thinkpad' }, { people: [], host: 'thinkpad' }, { people: ['al'], host: 'fedora' }, { people: ['Äpfel'], host: '' }];
const poisoned = STRINGS.map((s, i) => {
    const facts = {
        workspace: s, install: s, distribution: s, distribution_version: s, kernel: s, packages: s, processor: s, name: s,
        versions: { gtk: s, gjs: s, pipewire: s, systemd: s, other: s }, cores: s, threads: -1, memory_gb: 1e9, extra: s, owner: OWNERS[i % OWNERS.length],
    };
    const data = {
        graphics: { cards: [{ vendor: s, device: s, driver: s }, s, null], name: s, mesa: s, nvidia: s, renderer: s, local: s },
        drawing: { moving: s, frames: 2.5, fps: 12.5, average_ms: 1.25, slowest_ms: 1.005, hz: 59.95 },
        screens: { connectors: 100, screens: Array(10).fill({ width: 1920.5, height: -1, hz: 143.998, scale: 1.255, rotation: s, name: s }) },
        firmware: { maker: s, model: s, board_maker: s, board: s, bios: s, bios_date: s, threads: s, sleep: s, uefi: 1, tpm: 2.4, largest_bar_mb: 16384, serial: s },
        network: { adapters: [{ kind: s, driver: s, up: s }], local: s, router: s },
        power: { profiles: [s, 'balanced', 'performance', 'power-saver'], sleep: s },
        portals: { missing: [s, 'Settings'] }, shell: { parts: [{ name: s, state: s, restarts: -3, hours: 1.25 }, { name: 'bar', state: 'active' }] },
        starts: { result: s, status: 256 }, recording: { encoder: s }, input: s, x11: { unit: s }, bluetooth: { driver: s },
    };
    const results = Object.fromEntries(Object.entries(data).map(([id, d]) => [id, { state: ['works', 'problem', 'missing', 'untested'][i % 4], detail: s, data: d }]));
    const answers = { sound: s, sleep: 'works', nothing: 'works', x11: 'problem' };
    const tests = { microphone: { result: s, loudest_percent: 99.5, sound: s }, sleep: { result: s, by_itself: s, seconds: 3.5, lost: [s, 'screens'], by: [s] }, other: { s } };
    return { facts, results, answers, tests, note: s, report: reportText(buildReport({ facts, results, answers, tests, note: s })) };
});

const slept = [
    { result: 'held off', by: [] },
    { result: 'held off', by: [{ who: 'VLC', why: 'Playing' }] },
    { result: 'held off', by: [{ who: 'VLC', why: '' }] },
    { result: 'held off', by: [{ who: 'VLC', why: 'a' }, { who: 'T3 Code', why: 'b' }] },
    { result: 'held off', by: [{ who: 'a', why: '' }, { who: 'b', why: '' }, { who: 'c', why: '' }] },
    { result: 'no wake' }, { result: 'closed' }, { result: 'no sleep' },
    ...[[[], []], [['network'], ['sound']], [['network', 'screens', 'sound'], []], [[], ['screens']], [[], ['sound', 'network']]].flatMap(([lost, back]) => [true, false].map((by_itself) => ({ result: 'woke', by_itself, seconds: lost.length === 1 ? 1 : 40, lost, back }))),
].map((test) => ({ test, words: sleepWords(test) }));

process.stdout.write(JSON.stringify({ servers: SERVERS, boot: BOOT, cases, poisoned, slept }));
