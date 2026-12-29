// The tour's style sheet, written out for one palette and one unit size. It sits
// above the person's theme, so the house looks the same in every theme. The
// theme still reaches it through the accent and the light or dark style.

import { SERIF } from './paint.js';

export function css(pal, u, sans, big = u) {
    const r = (n) => `${Math.round(n * u * 100) / 100}px`;
    // Headlines are large already, so larger text does not make them grow as much.
    const head = (n, least) => `${Math.round(Math.max(n * big, least * u) * 100) / 100}px`;
    const serif = `font-family: ${SERIF.split(', ').map((f) => (f === 'serif' ? f : `"${f}"`)).join(', ')}`;
    const shade = pal.dark ? '#000000' : '#1a2040';
    return `
window.tour, window.tour *, window.tour-sample .s-root, window.tour-sample .s-root * {
    font-family: ${sans ? `"${sans}"` : 'sans-serif'}; font-size: ${r(1)}; font-weight: 500; letter-spacing: 0; text-shadow: none; color: ${pal.ink};
    background: none; border: none; box-shadow: none; outline: none; min-height: 0; min-width: 0; padding: 0; margin: 0; -gtk-icon-shadow: none;
}
window.tour { background: transparent; }
window.tour .page { background-color: ${pal.paper}; }
window.tour .grid {
    background-image: linear-gradient(alpha(${pal.ink}, .06) 1px, transparent 1px), linear-gradient(90deg, alpha(${pal.ink}, .06) 1px, transparent 1px);
    background-size: ${r(1.6)} ${r(1.6)};
}
window.tour .h1, window.tour .h2, window.tour .h3 { ${serif}; font-weight: 600; letter-spacing: -0.012em; line-height: .95; }
window.tour .h1 { font-size: ${head(6.6, 3.2)}; letter-spacing: -0.025em; }
window.tour .h2 { font-size: ${head(3.2, 2.2)}; }
window.tour .h3 { font-size: ${head(2.6, 2)}; }
window.tour .say { ${serif}; font-style: italic; font-weight: 600; font-size: ${r(1.3)}; line-height: 1.15; }
window.tour .say.big { font-size: ${r(1.6)}; color: ${pal.accText}; }
window.tour .soft { color: ${pal.soft}; }
window.tour .small { font-size: ${r(0.86)}; }
window.tour .lead { font-size: ${r(1.1)}; line-height: 1.4; }
window.tour .kicker { color: ${pal.accText}; font-weight: 700; font-size: ${r(0.92)}; }
window.tour .strong { font-weight: 700; }

window.tour .t-btn {
    border-radius: ${r(0.55)}; padding: ${r(0.6)} ${r(1)}; background-color: ${pal.chip}; transition: background-color .14s, box-shadow .14s;
}
window.tour .t-btn, window.tour .t-btn label { font-weight: 650; font-size: ${r(0.96)}; }
window.tour .t-btn:hover { background-color: mix(${pal.chip}, ${pal.acc}, .24); }
window.tour .t-btn:focus-visible, window.tour .swatch:focus-visible, window.tour checkbutton:focus-visible { box-shadow: 0 0 0 ${r(0.14)} ${pal.paper}, 0 0 0 ${r(0.34)} ${pal.pop}; }
window.tour .t-btn.main { background-color: ${pal.pop}; }
window.tour .t-btn.main label { color: ${pal.popInk}; }
window.tour .t-btn.main:hover { background-color: mix(${pal.pop}, #ffffff, .14); }
window.tour .t-btn.dark { background-color: ${pal.btn}; }
window.tour .t-btn.dark label { color: ${pal.btnInk}; }
window.tour .t-btn.dark:hover { background-color: mix(${pal.btn}, ${pal.acc}, .4); }
window.tour .t-btn.tool { padding: ${r(0.5)}; }
window.tour .t-btn.link { background: none; padding: ${r(0.35)} ${r(0.2)}; }
window.tour .t-btn.link label { text-decoration: underline; }
window.tour .t-btn.big { padding: ${r(0.85)} ${r(1.4)} ${r(0.85)} ${r(1.1)}; }
window.tour .t-btn.big .head { font-size: ${r(1.15)}; font-weight: 750; }
window.tour .t-btn.big .sub { font-size: ${r(0.86)}; font-weight: 550; }
window.tour .t-btn.on { box-shadow: inset 0 0 0 ${r(0.16)} ${pal.ink}; }

window.tour .sign {
    background-color: ${pal.paper}; border-top: ${r(1.4)} solid ${pal.acc}; border-radius: ${r(0.4)}; padding: ${r(2.1)} ${r(2.3)} ${r(1.6)};
    box-shadow: 0 ${r(1.2)} ${r(3)} alpha(#000000, .32), 0 0 0 1px alpha(#000000, .12);
}
window.tour .sign.tall { border-top-width: ${r(0.8)}; padding: ${r(1.1)} ${r(1.6)} ${r(0.8)}; }
window.tour .board { transition: transform .55s cubic-bezier(.5, 0, .8, .4); }
window.tour .board.away { transform: translateY(-${r(90)}); }
window.tour .leg { background-image: linear-gradient(90deg, #ffffff, #c9cddb); box-shadow: 0 0 0 1px alpha(#000000, .14); min-width: ${r(1.1)}; }
window.tour .bell { background-color: ${pal.popInk}; border-radius: 99px; padding: ${r(0.45)}; }

window.tour .agent { background-color: ${pal.floor}; border-radius: ${r(0.6)}; padding: ${r(0.6)} ${r(1)} ${r(0.6)} ${r(0.8)}; box-shadow: 0 0 0 1px alpha(${pal.ink}, .18); }
window.tour .ribbon { background-color: ${pal.pop}; border-radius: ${r(0.55)}; }

window.tour .card {
    background-color: ${pal.paper}; border-radius: ${r(0.9)}; padding: ${r(1.1)} ${r(0.8)} ${r(1.2)};
    box-shadow: 0 ${r(0.7)} ${r(2)} alpha(${shade}, .34), 0 0 0 1px alpha(${pal.ink}, .14); margin: ${r(0.6)} ${r(1.6)} ${r(2.2)};
}
/* The air beside the rows: a ring around a button needs it, and the scroller would cut it off. */
window.tour .card .inset { margin-left: ${r(0.45)}; margin-right: ${r(0.45)}; }
window.tour .step { padding: ${r(0.35)} 0; }
window.tour .step .text { font-weight: 560; line-height: 1.25; }
window.tour .step .how { color: ${pal.soft}; font-size: ${r(0.88)}; }
window.tour .step.now .text { font-weight: 700; }
window.tour .step.later { opacity: .62; }
window.tour .tick { border-radius: ${r(0.28)}; box-shadow: inset 0 0 0 ${r(0.13)} alpha(${pal.ink}, .45); min-width: ${r(1.25)}; min-height: ${r(1.25)}; }
window.tour .step.now .tick { box-shadow: inset 0 0 0 ${r(0.17)} ${pal.pop}; }
window.tour .step.done .tick { background-color: ${pal.tick}; box-shadow: none; }
window.tour .note { background-color: ${pal.chip}; border-radius: ${r(0.55)}; padding: ${r(0.7)} ${r(0.85)}; }
window.tour .note .t-btn:not(.main) { background-color: ${pal.paper}; }
window.tour .note .t-btn:not(.main):hover { background-color: mix(${pal.paper}, ${pal.acc}, .24); }
window.tour .note label { font-size: ${r(0.9)}; line-height: 1.3; }
window.tour .swatch { border-radius: 99px; min-width: ${r(1.9)}; min-height: ${r(1.9)}; }
window.tour .swatch.on { box-shadow: 0 0 0 ${r(0.16)} ${pal.paper}, 0 0 0 ${r(0.32)} ${pal.ink}; }
window.tour .cap {
    background-color: ${pal.floor}; border-radius: ${r(0.4)}; padding: ${r(0.2)} ${r(0.6)} ${r(0.28)}; font-weight: 700; font-size: ${r(0.92)};
    box-shadow: inset 0 0 0 1px alpha(${pal.ink}, .3), inset 0 -${r(0.2)} 0 alpha(${pal.ink}, .16);
}
window.tour checkbutton { border-radius: ${r(0.3)}; padding: ${r(0.1)} ${r(0.2)}; }
window.tour checkbutton check {
    min-width: ${r(1.1)}; min-height: ${r(1.1)}; border-radius: ${r(0.28)}; margin-right: ${r(0.55)}; color: #ffffff;
    box-shadow: inset 0 0 0 ${r(0.13)} alpha(${pal.ink}, .5); -gtk-icon-size: ${r(1)};
}
window.tour checkbutton check:checked { background-color: ${pal.tick}; box-shadow: none; -gtk-icon-source: -gtk-icontheme("object-select-symbolic"); }

window.tour .paper {
    background-color: ${pal.dark ? '#f3ead6' : '#fffaf0'}; padding: ${r(2.4)} ${r(3.2)} ${r(2)}; border-radius: ${r(0.2)};
    box-shadow: 0 ${r(1)} ${r(3)} alpha(#000000, .34), inset 0 0 0 ${r(0.5)} ${pal.dark ? '#f3ead6' : '#fffaf0'}, inset 0 0 0 ${r(0.6)} alpha(#7a5233, .5);
}
window.tour .paper label { color: #2a2118; }
window.tour .paper .soft { color: #66563f; }
window.tour scrollbar { background: none; }
window.tour scrollbar slider { background-color: alpha(${pal.ink}, .35); border-radius: 99px; min-width: ${r(0.4)}; min-height: ${r(2)}; margin: ${r(0.2)}; }

window.tour-sample { background-color: #fbfbfd; color: #26272f; }
window.tour-sample .titlebar button image { color: #26272f; }
window.tour-sample .titlebar button.close:hover image, window.tour-sample .titlebar button.close:active image { color: #ffffff; }
window.tour-sample .s-notes { background-color: #fdf0b8; padding: ${r(1.4)} ${r(1.6)}; }
window.tour-sample .s-notes label { color: #3c3410; }
window.tour-sample .s-music { padding: ${r(1.4)}; }
window.tour-sample label { color: #26272f; }
window.tour-sample .s-head { color: #26272f; font-weight: 700; font-size: ${r(1.2)}; }
window.tour-sample .s-notes .s-dim { color: #786a30; }
window.tour-sample .s-dim { color: #5a5d6b; }
window.tour-sample .s-cover { border-radius: ${r(0.6)}; }
window.tour-sample .s-bar { padding-top: ${r(0.7)}; }
window.tour-sample .s-bar trough { background-color: #d5d7e0; border-radius: 99px; min-height: ${r(0.3)}; }
window.tour-sample .s-bar progress { background-color: ${pal.acc}; border-radius: 99px; min-height: ${r(0.3)}; }
`;
}
