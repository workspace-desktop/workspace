// How the window shows a check: its icon, its size in the grid, and for a check that is fine
// a few words in large letters with a line below. Pure code, see tests/checks.test.js.

const plural = (n, one, many = `${one}s`) => `${n} ${n === 1 ? one : many}`;
const join = (...parts) => parts.filter(Boolean).join(', ');
const upper = (text) => text.charAt(0).toUpperCase() + text.slice(1);

/** Whether a screen stands on its side. */
export const turned = (s) => ['90', '270'].includes(`${s.rotation}`.replace(/\D/g, ''));

/** One screen in words. */
export const screenText = (s) => join(`${s.width} × ${s.height}`, `${Math.round(s.hz)} Hz`, s.scale !== 1 && `${Math.round(s.scale * 100)} %`, turned(s) && 'upright');

/** The two texts of a tile. */
export const wordsOf = (tile, { state, headline, more, detail, data }) => (state === 'works' ? tile.words(data, detail) : headline ? [headline, more] : ['Not tested', detail]);

/** In the order of the grid, which is not the order the checks run in. */
export const TILES = [
    { id: 'graphics', icon: 'video-display-symbolic', span: [2, 1],
        words: (d, detail) => [d.name ?? detail.split(',')[0], join(d.cards[0]?.driver, d.nvidia ? `version ${d.nvidia}` : d.mesa && `Mesa ${d.mesa}`)] },
    { id: 'drawing', icon: 'power-profile-performance-symbolic', span: [1, 2], number: true,
        words: (d) => [`${d.average_ms.toFixed(1)} ms`, `for each picture. ${d.hz ? `Your screen gives ${(1000 / d.hz).toFixed(1)} ms at ${Math.round(d.hz)} Hz. ` : ''}The slowest picture took ${d.slowest_ms.toFixed(1)} ms.`] },
    { id: 'sound', icon: 'audio-volume-high-symbolic', span: [1, 1],
        words: (d) => [plural(d.outputs, 'output'), d.inputs ? plural(d.inputs, 'input') : 'No microphone'] },
    { id: 'screens', icon: 'video-joined-displays-symbolic', span: [2, 1],
        words: (d) => [plural(d.screens.length, 'screen'), d.screens.map(screenText).join('\n')] },
    { id: 'recording', icon: 'media-record-symbolic', span: [1, 1],
        words: (d) => ['Ready', `The ${d.encoder === 'vah264enc' ? 'graphics card' : 'processor'} makes the video`] },
    { id: 'network', icon: 'network-wireless-symbolic', span: [1, 1],
        words: (d) => [upper([...new Set(d.adapters.map((a) => (a.kind === 'wifi' ? 'Wi-Fi' : 'cable')))].join(' and ')), join(...d.adapters.map((a) => a.driver))] },
    { id: 'bluetooth', icon: 'bluetooth-active-symbolic', span: [1, 1],
        words: (d) => [plural(d.adapters, 'adapter'), d.driver] },
    { id: 'power', icon: 'battery-full-symbolic', span: [1, 1],
        words: (d) => ['Can sleep', upper(join(d.battery ? 'battery' : 'no battery', d.lid && 'lid', d.brightness && 'brightness', d.profiles.length && plural(d.profiles.length, 'power profile')))] },
    { id: 'input', icon: 'input-keyboard-symbolic', span: [1, 1],
        words: (d, detail) => [detail.split(', ').slice(0, 2).join(', '), upper(detail.split(', ').slice(2).join(', '))] },
    { id: 'x11', icon: 'application-x-executable-symbolic', span: [1, 1], words: () => ['Ready', 'Steam and other older apps can open'] },
    { id: 'portals', icon: 'document-open-symbolic', span: [1, 1], words: () => ['Ready', 'Files, screenshots and screen sharing'] },
    { id: 'shell', icon: 'view-grid-symbolic', span: [1, 1],
        words: (d) => [d.memory_mb ? `${d.memory_mb} MB` : 'All running',
            join(plural(d.parts.filter((p) => p.state === 'active').length, 'part'), d.cpu_percent !== null && `${d.cpu_percent.toFixed(1)} % of one processor core since login`)] },
    { id: 'agents', icon: 'applications-science-symbolic', span: [1, 1], words: () => ['Ready', ''] },
];
