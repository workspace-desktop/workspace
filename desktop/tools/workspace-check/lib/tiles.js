// How the window shows a check: its icon, its size in the grid, and for a check that is fine
// a few words in large letters with a line below. Pure code, see tests/checks.test.js.

import { fullName, holding } from './checks.js';

const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
const join = (...parts) => parts.filter(Boolean).join(', ');
const month = (day) => new Date(`${day}T12:00:00Z`).toLocaleDateString('en-GB', { month: 'long', year: 'numeric' });
const upper = (text) => text.charAt(0).toUpperCase() + text.slice(1);

/** Whether a screen stands on its side. */
export const turned = (s) => ['90', '270'].includes(`${s.rotation}`.replace(/\D/g, ''));

/** One screen in words. */
export const screenText = (s) => join(`${s.width} × ${s.height}`, `${Math.round(s.hz)} Hz`, s.scale !== 1 && `${Math.round(s.scale * 100)} %`, turned(s) && 'upright');

/** The two texts of a tile. */
export const wordsOf = (tile, { state, headline, more, detail, data }) => (state === 'works' ? tile.words(data, detail) : headline ? [headline, stop(more)] : ['Not tested', stop(detail)]);

/** With a full stop at the end. */
export const stop = (text) => text && text.replace(/\.?$/, '.');

/** "a, b and c" */
export const listed = (names) => names.join(', ').replace(/, ([^,]+)$/, ' and $1');

/** What the sleep test found, in words. */
export function sleepWords({ result, by = [], by_itself, seconds, lost, back = [] }) {
    if (result === 'held off') {
        const [first, second] = by;
        return `${first ? holding(by, 'keeps', 'keep') : 'An app keeps'} this computer awake${first?.why && !second ? `: "${first.why}"` : ''}. ${second ? 'Close them or let them finish' : 'Close it or let it finish'}, then try again.`;
    }
    if (result === 'no wake') return 'The last sleep test did not end. The computer had to be started again.';
    if (result === 'closed') return 'The last sleep test did not end, because this window closed before it was over.';
    if (result === 'no sleep') return 'The computer did not fall asleep, and no app holds it off.';
    const parts = (ids, screens) => listed(['screens', 'sound', 'network'].filter((id) => ids.includes(id)).map((id) => (id === 'screens' ? screens : `the ${id}`)));
    // On another desktop it does not know about the screens.
    const rest = lost.length ? `Not back yet: ${parts(lost, 'a screen')}.` : back.length ? `${upper(parts(back, 'the picture'))} ${back.length === 1 ? 'is' : 'are'} back.` : '';
    return `It slept for ${plural(seconds, 'second')}${by_itself ? '' : ', until somebody woke it'}. ${rest}`.trim();
}

/** In the order of the grid, which is not the order the checks run in. */
export const TILES = [
    { id: 'graphics', icon: 'video-display-symbolic', span: [2, 1],
        words: (d, detail) => [d.name ?? detail.split(',')[0], join(d.cards[0]?.driver, d.nvidia ? `version ${d.nvidia}` : d.mesa && `Mesa ${d.mesa}`)] },
    { id: 'drawing', icon: 'power-profile-performance-symbolic', span: [1, 1], number: true,
        words: (d) => [`${d.average_ms.toFixed(1)} ms`, d.hz ? `to draw a picture. Your screen shows a new one every ${(1000 / d.hz).toFixed(1)} ms.` : 'to draw a picture'] },
    { id: 'sound', icon: 'audio-volume-high-symbolic', span: [1, 1],
        words: (d) => [plural(d.outputs, 'output'), d.inputs ? plural(d.inputs, 'input') : 'No microphone'] },
    { id: 'screens', icon: 'video-joined-displays-symbolic', span: [2, 1],
        words: (d) => [plural(d.screens.length, 'screen'), d.screens.map(screenText).join('\n')] },
    { id: 'recording', icon: 'media-record-symbolic', span: [1, 1],
        words: (d) => ['Ready', `The ${d.encoder === 'vah264enc' ? 'graphics card' : 'processor'} makes the video`] },
    { id: 'network', icon: 'network-wireless-symbolic', span: [1, 1],
        words: (d) => ['Online', upper(join([...new Set(d.adapters.filter((a) => a.up).map((a) => (a.kind === 'wifi' ? 'Wi-Fi' : 'cable')))].join(' and '), d.fastest_ms === null ? 'over IPv6' : `the internet answers in ${Math.round(d.fastest_ms)} ms`))] },
    { id: 'firmware', icon: 'computer-symbolic', span: [1, 1],
        words: (d) => [(d.model ? fullName(d.maker, d.model) : fullName(d.board_maker, d.board)) ?? 'Name not known',
            join(d.bios_date ? `BIOS from ${month(d.bios_date)}` : d.bios && `BIOS ${d.bios}`, d.secure_boot === null ? null : `Secure Boot ${d.secure_boot ? 'on' : 'off'}`)] },
    { id: 'bluetooth', icon: 'bluetooth-active-symbolic', span: [1, 1],
        words: (d) => [plural(d.adapters, 'adapter'), d.driver] },
    { id: 'power', icon: 'battery-full-symbolic', span: [1, 1],
        words: (d) => ['Can sleep', d.local?.blockers.length ? `${holding(d.local.blockers, 'holds', 'hold')} it off right now` : upper(join(d.battery ? 'battery' : 'no battery', d.lid && 'lid', d.brightness && 'brightness', d.profiles.length && plural(d.profiles.length, 'power profile')))] },
    { id: 'input', icon: 'input-keyboard-symbolic', span: [1, 1],
        words: (d, detail) => [detail.split(', ').slice(0, 2).join(', '), upper(detail.split(', ').slice(2).join(', '))] },
    { id: 'x11', icon: 'application-x-executable-symbolic', span: [1, 1], words: () => ['Ready', 'Steam and other older apps can open'] },
    { id: 'portals', icon: 'document-open-symbolic', span: [1, 1], words: () => ['Ready', 'Files, screenshots and screen sharing'] },
    { id: 'shell', icon: 'view-grid-symbolic', span: [1, 1],
        words: (d) => [d.memory_mb ? `${d.memory_mb} MB` : 'All running',
            join(plural(d.parts.filter((p) => p.state === 'active').length, 'part'), d.cpu_percent !== null && `${d.cpu_percent.toFixed(1)} % of one processor core since login`)] },
    { id: 'starts', icon: 'system-reboot-symbolic', span: [1, 1], words: (d) => ['No crash', d.sessions === 1 ? 'In the last login' : `In the last ${d.sessions} logins`] },
];
