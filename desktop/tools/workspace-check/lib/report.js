// The report. Every field is named here with the shape it may have, and nothing is
// copied over: a value that does not fit its shape becomes null, and a field that is
// not in the list cannot get in. Pure code, see tests/checks.test.js.

import { ENCODERS, MAKER_NAMES, STATES, UNITS } from './checks.js';

export const NOTE_MAX = 500;
export const REPORT_MAX_BYTES = 16 * 1024;

/** The questions only a person can answer. `no` says what does not work. `fits` gets the data of the checks. */
export const QUESTIONS = [
    { id: 'sound', title: 'Sound', icon: 'audio-volume-high-symbolic', ask: 'Do you hear the sound?', no: 'You hear no sound', hint: 'Press Play. If it is quiet, turn the volume up first.', fits: (d) => d.sound?.outputs !== 0 },
    { id: 'microphone', title: 'Microphone', icon: 'audio-input-microphone-symbolic', ask: 'Does the microphone work?', no: 'The microphone does not work', hint: 'Press Record and say something. After four seconds you hear it back. The recording is not saved or sent.', fits: (d) => d.sound?.inputs !== 0 },
    { id: 'flicker', title: 'Picture', icon: 'video-display-symbolic', ask: 'Is the picture calm?', no: 'The picture is not calm', hint: 'No flicker and no torn lines, also while you move a window around.' },
    { id: 'lock', title: 'Lock and unlock', icon: 'system-lock-screen-symbolic', ask: 'Can you lock the screen and come back?', no: 'Locking the screen does not work', hint: 'Lock it, then type your password.' },
    { id: 'sleep', title: 'Sleep and wake up', icon: 'weather-clear-night-symbolic', ask: 'Does it wake up well after sleep?', no: 'It does not wake up well', hint: 'Save your work first. The computer sleeps and wakes up by itself after about 40 seconds.\n\nIf it stays dark, press a key. If that does not help, hold the power button until it turns off, start the computer and open this check again. It sees what happened and puts it into the report.', fits: (d) => !['no', 'na', null, undefined].includes(d.power?.sleep) },
    { id: 'second_screen', title: 'A second screen', icon: 'video-joined-displays-symbolic', ask: 'Does a second screen work?', no: 'A second screen does not work', hint: 'Plug one in, and take it out again.', fits: (d) => d.screens?.connectors > 1 },
    { id: 'gestures', title: 'Touchpad gestures', icon: 'input-touchpad-symbolic', ask: 'Do touchpad gestures work?', no: 'Touchpad gestures do not work', hint: 'Swipe with three or four fingers.', fits: (d) => d.input?.touchpads > 0 },
    { id: 'video', title: 'Video in the browser', icon: 'media-playback-start-symbolic', ask: 'Do videos play well?', no: 'Videos do not play well', hint: 'In the browser, without stutter, also in full screen.' },
    { id: 'game', title: 'A game', icon: 'input-gaming-symbolic', ask: 'Does a game run well?', no: 'A game does not run well', hint: 'It starts, and it is as fast as you expect.', fits: (d) => d.graphics?.renderer !== 'software' },
    { id: 'x11', title: 'An older app', icon: 'application-x-executable-symbolic', ask: 'Does an older app open and look right?', no: 'An older app does not open or looks wrong', hint: 'Steam or GIMP 2, for example. They still use X11.', fits: (d) => d.x11?.installed === true },
];
/** How a sleep test can end. "held off": an app keeps the computer awake. "no wake": it was started again. "closed": only this window was. */
export const SLEEP_RESULTS = ['woke', 'held off', 'no sleep', 'no wake', 'closed'];
export const ANSWERS = ['works', 'problem', 'not tried'];

export const questionsFor = (results) => {
    const data = Object.fromEntries(Object.entries(results).map(([id, r]) => [id, r.data]));
    return QUESTIONS.filter((q) => !q.fits || q.fits(data));
};

const text = (pattern) => (v) => (typeof v === 'string' && v.length <= 120 && pattern.test(v) ? v : null);
const oneOf = (list) => (v) => (list.includes(v) ? v : null);
const number = (max, digits = 0) => (v) => (typeof v === 'number' && v >= 0 && v <= max ? Number(v.toFixed(digits)) : null);
const bool = (v) => (typeof v === 'boolean' ? v : null);
const object = (fields) => (v) => Object.fromEntries(Object.entries(fields).map(([k, shape]) => [k, shape(v?.[k])]));
const list = (shape, max) => (v) => (Array.isArray(v) ? v.slice(0, max).map(shape) : []);

const pci = text(/^[0-9a-f]{4}$/i);
const driver = text(/^[a-z][a-z0-9_-]{1,31}$/i);
const version = text(/^\d+(\.\d+){1,2}$/);
const day = text(/^20\d\d-[01]\d-[0-3]\d$/);
const few = number(99);
const sleep = oneOf(['yes', 'no', 'na', 'challenge', 'inhibited', 'inhibitor-blocked', 'challenge-inhibitor-blocked']);

// A virtual machine can give its processor any name, and a home install takes its version
// from the nearest tag in git. So only a maker, its series and one model number are read out
// of the name. What comes after the number (cores, graphics, clock speed) is left out.
const SERIES = `Core2 Core M Ultra Xeon Pentium Celeron Atom Gold Silver Bronze Platinum Max Duo Quad Extreme Processor i3 i5 i7 i9 3 5 7 9 X7 X9
    Ryzen RYZEN Threadripper EPYC EPYC-Milan EPYC-Rome EPYC-Genoa Athlon Phenom Opteron Embedded Custom APU AI MAX\\+ MAX PRO HX II X2 X3 X4 X6 Z1 Z2`
    .split(/\s+/).join('|');
const MODEL = '(?:(?:i[3579]|m[357]?|M|x[357]|w[3579]|[EWD]\\d?|FX|A\\d{1,2}|E[12]|Z[12])-)?(?:S[LPU]|QX|[A-Z])?\\d{1,5}(?:[A-Z]{1,3}\\d{0,2}[A-Z]?)?';
const CPU = new RegExp(`^(?:\\d{1,2}(?:st|nd|rd|th) Gen )?(?:Intel|AMD)(?: (?:${SERIES}))*(?: ${MODEL}(?: v\\d)?)?(?= |$)`);
const VIRTUAL_CPU = /^(QEMU Virtual CPU|Common( 32-bit)? KVM processor|VirtualApple)(?= |$)/;
const processor = (v) => {
    const name = typeof v === 'string' ? v.slice(0, 120).replace(/\((R|TM)\)/gi, '').replace(/ CPU(?= )(?! version)/g, ' ').replace(/\s+/g, ' ').trim() : '';
    return (CPU.exec(name) ?? VIRTUAL_CPU.exec(name))?.[0] ?? null;
};
// The graphics card in the same way.
const CARD = new RegExp(`^(?:AMD|ATI|NVIDIA|Intel|Apple)(?: (?:${`Radeon GeForce Quadro Tesla TITAN Arc Iris Xe Plus Pro PRO Max HD UHD FirePro Custom Vega Graphics GPU
    RTX GTX GTS GT RX WX XT XTX XTXH GRE Ti SUPER Xp X Laptop Mobile Series Ultra`.split(/\s+/).join('|')}|(?:MX|[ABKMPRTVW])?\\d{1,5}[A-Z]{0,3}))*(?= |$)`);
const card = (v) => (typeof v === 'string' ? CARD.exec(v.slice(0, 120))?.[0] ?? null : null);
// Somebody who builds a system of their own can give it their own name.
const DISTRIBUTIONS = `almalinux alpine arch archarm artix aurora bazzite bluefin cachyos centos chimera debian deepin elementary endeavouros
    fedora garuda gentoo kali kubuntu linuxmint manjaro mageia neon nixos nobara opensuse-leap opensuse-slowroll opensuse-tumbleweed
    pika pop raspbian rhel rocky slackware solus steamos ubuntu ultramarine void zorin`.split(/\s+/);
const distribution = (v) => (DISTRIBUTIONS.includes(v) ? v : typeof v === 'string' ? 'other' : null);
// A release, a nightly or preview build, or a commit, maybe after a release.
const ourVersion = text(/^(v?\d{1,3}(\.\d{1,3})?(-?(alpha|beta|rc)(\.\d{1,3})?)?(\.r\d+\.g[0-9a-f]{7,10})?|(nightly|preview)(-\d{8}-[0-9a-f]{6,10})?|(?=[0-9a-f]{7,10}(-dirty)?$)[0-9a-f]+)(-\d+-g[0-9a-f]{7,10})?(-dirty)?$/);

const SYSTEM = {
    install: oneOf(['package', 'home', 'source']),
    distribution,
    distribution_version: text(/^(\d+(\.\d+){0,2}|rolling)$/),
    // A kernel somebody built can carry any name after the numbers.
    kernel: (v) => (typeof v === 'string' ? /^\d{1,3}\.\d{1,3}(\.\d{1,4})?(-rc\d{1,2})?/.exec(v)?.[0] ?? null : null),
    packages: day,
    versions: object({ gtk: version, gjs: version, pipewire: version, systemd: text(/^\d{3}$/) }),
    processor,
    cores: number(1024), threads: number(1024), memory_gb: number(65536),
};

// The names a maker gave the computer, the board and the BIOS. Not what looks like a serial number or an address.
const PRIVATE = /\d{7}|[0-9a-f]{12}|([0-9a-f]{2}[-. ]){5}[0-9a-f]{2}|\bs[/.] ?n|\bsn(?![a-z])|sn[-_. ]?\d{3}|\bser[-_. ]{0,2}n[or]|serial|\b(10|100|127|169|172|192)(\.\d{1,3}){3}\b/i;
const named = (v) => (typeof v === 'string' && /^[A-Za-z0-9][\w +.,()/&-]{0,59}$/.test(v) && !PRIVATE.test(v) ? v : null);
const WRITTEN = ['model', 'board', 'bios'];
const maker = oneOf(MAKER_NAMES);

const CHECK_DATA = {
    graphics: { cards: list(object({ vendor: pci, device: pci, driver }), 4), name: card, mesa: version, nvidia: version, renderer: oneOf(['hardware', 'software', 'unknown']) },
    drawing: { moving: bool, frames: number(1e6), fps: number(10000), average_ms: number(10000, 1), slowest_ms: number(10000, 1), hz: number(2000, 1) },
    screens: {
        connectors: few,
        screens: list(object({ width: number(65536), height: number(65536), hz: number(2000, 1), scale: number(10, 2), rotation: text(/^[a-z0-9-]{1,16}$/) }), 8),
    },
    firmware: {
        maker, model: named, board_maker: maker, board: named, bios: named, bios_date: day, uefi: bool, secure_boot: bool, tpm: few, virtualization: bool, iommu: bool,
        threads: oneOf(['on', 'off', 'forceoff', 'notsupported', 'notimplemented']), sleep: oneOf(['deep', 's2idle', 'shallow']), largest_bar_mb: number(1e7),
    },
    recording: { encoder: oneOf(ENCODERS), installed: bool },
    sound: { answers: bool, outputs: few, inputs: few },
    network: { adapters: list(object({ kind: oneOf(['wifi', 'cable']), driver, up: bool }), 8), undriven: few, router: bool, router_ms: number(10000), answered: few, fastest_ms: number(10000), ipv6: bool, names: bool },
    bluetooth: { adapters: few, driver },
    power: {
        battery: bool, brightness: bool, lid: bool, sleep, hibernate: sleep,
        profiles: list(oneOf(['power-saver', 'balanced', 'performance']), 3),
    },
    input: { keyboards: few, mice: few, touchpads: few, touchscreens: few, pens: few, controllers: few },
    x11: { installed: bool, unit: oneOf(['active', 'inactive', 'activating', 'deactivating', 'reloading', 'failed']) },
    portals: { answers: bool, missing: list(oneOf(['ScreenCast', 'Screenshot', 'FileChooser', 'Settings']), 4), screen_sources: few },
    shell: {
        agents: bool, agents_on: bool, cpu_percent: number(1e5, 1), memory_mb: number(1e6), swapped_mb: number(1e6), unread: few,
        parts: list(object({ name: oneOf(UNITS), state: oneOf(['active', 'inactive', 'activating', 'deactivating', 'reloading', 'failed']), restarts: number(1e6),
            hours: number(1e6, 1), cpu_percent: number(1e5, 1), peak_mb: number(1e7) }), UNITS.length),
    },
    starts: { sessions: few, failed: few, stopped: few, killed: few, crashes: few, result: oneOf(['exit-code', 'signal', 'core-dump', 'watchdog', 'timeout', 'oom-kill', 'resources', 'protocol']), status: number(255) },
};

// What the buttons on the question pages found out.
const TESTS = {
    microphone: { result: oneOf(['heard', 'silent', 'failed']), loudest_percent: number(100) },
    sleep: { result: oneOf(SLEEP_RESULTS), by_itself: bool, seconds: number(1e6), lost: list(oneOf(['network', 'sound', 'screens']), 3) },
};

/**
 * Whether the name of a part is one that the owner gave it: it has a word of the name of the
 * person in it, or the name of the computer. A computer called "thinkpad" does not count.
 */
function personal(name, { people = [], host = '' } = {}) {
    const words = (text) => text.toLowerCase().split(/[^\p{L}\p{N}]+/u).filter(Boolean);
    const has = (part) => ` ${words(name).join(' ')} `.includes(` ${words(part).join(' ')} `);
    const own = words(host);
    return people.flatMap(words).some((w) => w.length > 2 && has(w)) || (own.length > 1 ? has(host) : own.length === 1 && words(name).join('') === own[0]);
}

/** What a person typed: one paragraph per line, no control characters. */
export const cleanNote = (note) => [...String(note ?? '').replace(/[\ud800-\udfff]/gu, '').replace(/[^\P{C}\n]/gu, '')]
    .slice(0, NOTE_MAX).join('').trim();

/**
 * The object that Send, Copy, Save and --json give. `facts` is checks.js system(),
 * `results` the checks by id, `answers` the answers by question id, `tests` what the
 * microphone and the sleep test found. `facts.owner` is only there to keep it out.
 */
export function buildReport({ facts, results, answers = {}, tests = {}, note = '' }) {
    const report = {
        schema: 1,
        workspace: ourVersion(facts?.workspace),
        system: object(SYSTEM)(facts),
        checks: Object.fromEntries(Object.entries(CHECK_DATA).map(([id, fields]) => [id,
            { state: oneOf(Object.keys(STATES))(results?.[id]?.state), ...object(fields)(results?.[id]?.data) }])),
        answers: Object.fromEntries(QUESTIONS.filter((q) => ANSWERS.includes(answers[q.id])).map((q) => [q.id, answers[q.id]])),
        tests: Object.fromEntries(Object.entries(TESTS).filter(([id]) => tests[id]).map(([id, fields]) => [id, object(fields)(tests[id])])),
        note: cleanNote(note),
    };
    const { firmware } = report.checks;
    for (const name of WRITTEN) if (firmware[name] && personal(firmware[name], facts?.owner)) firmware[name] = null;
    return report;
}

export const reportText = (report) => `${JSON.stringify(report, null, 2)}\n`;
