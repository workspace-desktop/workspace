// Small moving pictures for steps only a hand can do. Each one loops slowly, or
// shows its end position when motion is reduced.

import { P, R, C, G } from './paint.js';

const pointer = (o) => G([P('M0 0l0 17 4.500-4 3 7 3.200-1.400-3-6.800 6-.4z', '#14182b', { s: '#ffffff', w: 1.4 })], o);
const screen = [R(2, 2, 236, 126, 8, 'fill'), R(2, 2, 236, 11, 5, 'floor')];

/** id: p (0 to 1, there and back) to shapes, on 240 by 130. */
export const DEMOS = {
    snap: (p) => [...screen, R(121, 17, 113, 107, 5, 'f2', { a: 0.5 * Math.max(0, p * 3 - 2) }),
        G([R(40, 38, 76, 58, 5, '#fdf0b8'), P('M40 49h76')], { at: [p * 112, p * -4] }), pointer({ at: [78 + p * 112, 43 + p * -4] })],
    divider: (p) => [...screen, R(8, 18, 92 + p * 36, 104, 4, 'f3'), R(106 + p * 36, 18, 126 - p * 36, 50, 4, 'f2'), R(106 + p * 36, 74, 126 - p * 36, 48, 4, '#fdf0b8'),
        pointer({ at: [102 + p * 36, 66] })],
    'bar-end': (p) => [...screen, C(196, 7.5, 2.4, 'ink'), C(206, 7.5, 2.4, 'ink'), C(216, 7.5, 2.4, 'ink'),
        ...(p > 0.7 ? [R(150, 19, 82, 60, 6, 'floor'), R(156, 25, 32, 12, 6, 'f3'), R(193, 25, 32, 12, 6, 'f2'), P('M157 48h66M157 60h66')] : []),
        pointer({ at: [120 + p * 88, 70 - p * 61] })],
    box: (p) => [...screen, R(60, 30, 120, 78, 4, '#f6b98a'), P('M92 96l4-40h10l4 40z', '#fff6ea'), P('M94 76h14v9H93z', '#d8473a'),
        R(74, 38, 12 + p * 70, 10 + p * 56, 1, null, { s: 'f1', dash: [6, 5], w: 2.6 }), pointer({ at: [86 + p * 70, 48 + p * 56] })],
    shake: (p) => [...screen, R(80, 34, 90, 70, 5, '#f6b98a'), C(140, 70, 10, '#fff1cf'), C(118 + Math.sin(p * 18) * 20 + 2, 66, 14, null, { s: 'f1', w: 2.4 }),
        pointer({ at: [118 + Math.sin(p * 18) * 20, 66] })],
    'right-click': (p) => [...screen, ...(p > 0.45 ? [R(112, 56, 92, 52, 5, 'floor'), P('M122 68h60M122 96h44'), R(116, 76, 84, 13, 3, 'f2'), P('M122 82h52')] : []),
        pointer({ at: [112 - Math.min(0, p - 0.45) * -30 + Math.max(0, p - 0.45) * 30, 54 + Math.max(0, p - 0.45) * 46] })],
    shelf: (p) => [...screen, R(8, 18, 224, 18, 5, 'f2'), R(14, 22, 26, 10, 3, 'floor'), R(60 + p * 90, 22, 30, 10, 3, 'f1'), R(200, 22, 26, 10, 3, 'floor'),
        pointer({ at: [74 + p * 90, 27] })],
};
