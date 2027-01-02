// Checks for the screenshot tool's key routing and region selection
// (selection.js): Enter, the keypad's Enter, Space and Ctrl+C capture and Escape
// cancels, with Gdk's real keysyms; GNOME's mode letters; the starting region in
// the middle of the screen; a saved region coming back only on its own screen and
// only while it fits, per screen; the eight handles, the sides and moving the
// selection, by drag and by arrow key; the same rectangle math at scales 1, 1.25,
// 1.5 and 2 and on rotated screens; a click without a drag giving the old selection
// back; the default window; the settings file.
//
//   dbus-run-session -- gjs -m desktop/workspace-shot/tests/selection.test.js
import Gdk from 'gi://Gdk?version=4.0';
import System from 'system';
import {
    HANDLE_REACH,
    MAX_SAVED_REGIONS,
    NUDGE_STEP_SHIFT,
    bigEnough,
    defaultRegion,
    defaultWindow,
    dragRegion,
    fitRegion,
    grabCursor,
    handlePoints,
    HINT_WIDEST_SCREEN,
    HINT_WIDEST_SIDE,
    hintSamples,
    hintText,
    keyAction,
    nextWindow,
    notePlace,
    nudgeKey,
    parseMinimum,
    parseSettings,
    pickSavedRegion,
    regionHit,
    rememberRegionIn,
    restoreRegion,
    tooSmallToRecord,
    windowAt,
    windowsOnScreen,
} from '../selection.js';
import { regionToPixels } from '../screens.js';

let failures = 0;
let passes = 0;
function check(name, ok, detail = '') {
    if (ok) {
        passes += 1;
    } else {
        failures += 1;
        printerr(`FAIL ${name}${detail ? `: ${detail}` : ''}`);
    }
}
const eq = (a, b) => JSON.stringify(a) === JSON.stringify(b);

// Keys.
for (const k of ['KEY_Return', 'KEY_KP_Enter', 'KEY_ISO_Enter', 'KEY_space', 'KEY_KP_Space']) {
    check(`${k} captures`, keyAction(Gdk[k], Gdk) === 'capture');
    // Held modifiers do not change it (Shift+Enter still captures).
    check(`${k} with Ctrl captures`, keyAction(Gdk[k], Gdk, true) === 'capture');
}
check('Escape cancels', keyAction(Gdk.KEY_Escape, Gdk) === 'cancel');
check('Ctrl+C captures', keyAction(Gdk.KEY_c, Gdk, true) === 'capture');
check('C picks Screen', keyAction(Gdk.KEY_c, Gdk) === 'mode:screen');
check('S picks Region', keyAction(Gdk.KEY_s, Gdk) === 'mode:region');
check('Shift+S picks Region', keyAction(Gdk.KEY_S, Gdk) === 'mode:region');
check('W picks Window', keyAction(Gdk.KEY_w, Gdk) === 'mode:window');
check('P toggles the pointer', keyAction(Gdk.KEY_p, Gdk) === 'pointer');
check('A opens the sound menu', keyAction(Gdk.KEY_a, Gdk) === 'audio');
check('Ctrl+A does not', keyAction(Gdk.KEY_a, Gdk, true) === null);
check('V toggles recording', keyAction(Gdk.KEY_v, Gdk) === 'video');
check('Ctrl+S is not a mode key', keyAction(Gdk.KEY_s, Gdk, true) === null);
check('Tab is left to GTK', keyAction(Gdk.KEY_Tab, Gdk) === null);
check('number keys are left to the screen picker', keyAction(Gdk.KEY_1, Gdk) === null);

// The starting region: a quarter of the screen, centred (GNOME: 3/8 to 5/8).
check('default region 1920x1080', eq(defaultRegion(1920, 1080), { x: 720, y: 405, w: 480, h: 270 }),
    JSON.stringify(defaultRegion(1920, 1080)));
check('default region on a tiny screen stays inside', (() => {
    const r = defaultRegion(10, 6);
    return r.x >= 0 && r.y >= 0 && r.x + r.w <= 10 && r.y + r.h <= 6 && bigEnough(r);
})());

// A saved region.
const saved = { connector: 'DP-1', x: 100, y: 50, w: 300, h: 200 };
check('saved region on its screen', eq(restoreRegion(saved, 'DP-1', { w: 1920, h: 1080 }), { x: 100, y: 50, w: 300, h: 200 }));
check('saved region on another screen is not used', restoreRegion(saved, 'HDMI-A-1', { w: 1920, h: 1080 }) === null);
check('saved region that no longer fits is not used', restoreRegion(saved, 'DP-1', { w: 320, h: 1080 }) === null);
check('saved region without a size is not used', restoreRegion(saved, 'DP-1', null) === null);
check('broken saved region is not used', restoreRegion({ connector: 'DP-1', x: 'a', y: 0, w: 9, h: 9 }, 'DP-1', { w: 99, h: 99 }) === null);
check('negative saved region is not used', restoreRegion({ ...saved, x: -1 }, 'DP-1', { w: 1920, h: 1080 }) === null);

// What a press grabs.
const r = { x: 100, y: 100, w: 200, h: 100 };
check('top-left corner', regionHit(r, 100, 100) === 'nw');
check('top-right corner, a little outside', regionHit(r, 300 + HANDLE_REACH - 1, 95) === 'ne');
check('bottom-left corner', regionHit(r, 102, 198) === 'sw');
check('bottom-right corner', regionHit(r, 300, 200) === 'se');
check('inside moves', regionHit(r, 200, 150) === 'move');
check('outside starts a new one', regionHit(r, 20, 20) === null);
check('no selection grabs nothing', regionHit(null, 1, 1) === null);
check('corners win on a tiny selection', regionHit({ x: 10, y: 10, w: 6, h: 6 }, 16, 16) === 'se');

// The sides and their middle handles.
check('top middle handle', regionHit(r, 200, 100) === 'n');
check('right middle handle', regionHit(r, 300, 150) === 'e');
check('bottom middle handle', regionHit(r, 200, 205) === 's');
check('left middle handle', regionHit(r, 92, 150) === 'w');
check('the top side away from a handle', regionHit(r, 150, 103) === 'n');
check('the right side just outside', regionHit(r, 310, 130) === 'e');
check('the bottom side', regionHit(r, 260, 197) === 's');
check('the left side', regionHit(r, 100, 170) === 'w');
check('beside the selection, past a side, starts a new one', regionHit(r, 100, 230) === null);
check('just past reach of a side is outside', regionHit(r, 300 + HANDLE_REACH + 1, 130) === null);
check('cursor for a side', grabCursor('e') === 'e-resize');
check('cursor for a corner', grabCursor('nw') === 'nw-resize');
check('cursor inside', grabCursor('move') === 'move');
check('cursor outside', grabCursor(null) === 'crosshair');
const hp = handlePoints(r);
check('eight handles', hp.length === 8 && new Set(hp.map((h) => h[0])).size === 8);
check('handles sit on the outline', hp.every(([, x, y]) =>
    (x === r.x || x === r.x + r.w || x === r.x + r.w / 2) && (y === r.y || y === r.y + r.h || y === r.y + r.h / 2)));
check('each handle grabs itself', hp.every(([name, x, y]) => regionHit(r, x, y) === name),
    JSON.stringify(hp.map(([n, x, y]) => [n, regionHit(r, x, y)])));

// Dragging it.
check('move keeps the size', eq(dragRegion(r, 'move', 50, -20, { x: 0, y: 0, w: 1920, h: 1080 }), { x: 150, y: 80, w: 200, h: 100 }));
check('move stops at the edge', eq(dragRegion(r, 'move', -500, 5000, { x: 0, y: 0, w: 1920, h: 1080 }), { x: 0, y: 980, w: 200, h: 100 }));
check('se grows', eq(dragRegion(r, 'se', 10, 20, { x: 0, y: 0, w: 1920, h: 1080 }), { x: 100, y: 100, w: 210, h: 120 }));
check('nw shrinks from the top-left', eq(dragRegion(r, 'nw', 10, 20, { x: 0, y: 0, w: 1920, h: 1080 }), { x: 110, y: 120, w: 190, h: 80 }));
check('ne past the opposite corner flips', eq(dragRegion(r, 'ne', -250, 0, { x: 0, y: 0, w: 1920, h: 1080 }), { x: 50, y: 100, w: 50, h: 100 }));
check('sw is clamped to the screen', eq(dragRegion(r, 'sw', -500, 5000, { x: 0, y: 0, w: 1920, h: 1080 }), { x: 0, y: 100, w: 300, h: 980 }));

check('e changes only the width', eq(dragRegion(r, 'e', 30, 99, { x: 0, y: 0, w: 1920, h: 1080 }), { x: 100, y: 100, w: 230, h: 100 }));
check('n changes only the top', eq(dragRegion(r, 'n', 99, -40, { x: 0, y: 0, w: 1920, h: 1080 }), { x: 100, y: 60, w: 200, h: 140 }));
check('s past the top flips', eq(dragRegion(r, 's', 0, -150, { x: 0, y: 0, w: 1920, h: 1080 }), { x: 100, y: 50, w: 200, h: 50 }));
check('w stops at the screen edge', eq(dragRegion(r, 'w', -500, 0, { x: 0, y: 0, w: 1920, h: 1080 }), { x: 0, y: 100, w: 300, h: 100 }));

// The arrow keys.
check('Left nudges one pixel left', eq(nudgeKey(Gdk.KEY_Left, Gdk), { dx: -1, dy: 0 }));
check('Shift+Down nudges further', eq(nudgeKey(Gdk.KEY_Down, Gdk, true), { dx: 0, dy: NUDGE_STEP_SHIFT }));
check('the keypad Up nudges', eq(nudgeKey(Gdk.KEY_KP_Up, Gdk), { dx: 0, dy: -1 }));
check('other keys do not nudge', nudgeKey(Gdk.KEY_a, Gdk) === null);
check('a nudge stops at the edge', eq(dragRegion({ x: 5, y: 5, w: 10, h: 10 }, 'move', -10, 0, { x: 0, y: 0, w: 100, h: 100 }), { x: 0, y: 5, w: 10, h: 10 }));

// Pulled back onto a screen that turned out smaller.
check('fit moves it inside', eq(fitRegion({ x: 900, y: 10, w: 200, h: 100 }, 1000, 800), { x: 800, y: 10, w: 200, h: 100 }));
check('fit shrinks a too big one', eq(fitRegion({ x: 0, y: 0, w: 1920, h: 1080 }, 1600, 1000), { x: 0, y: 0, w: 1600, h: 1000 }));
check('fit leaves one that fits', eq(fitRegion(r, 1920, 1080), r));

// The same rectangle math at every scale, and on rotated screens. The overlay works
// in logical pixels: a 2560x1440 screen is 2048x1152 at 1.25. The frozen frame is
// physical, so a crop is the region times the scale.
for (const scale of [1, 1.25, 1.5, 2]) {
    for (const [pw, ph, turn] of [[2560, 1440, 'upright'], [1440, 2560, 'turned 90°']]) {
        const w = Math.round(pw / scale);
        const h = Math.round(ph / scale);
        const tag = `${scale}x ${turn}`;
        const d = defaultRegion(w, h);
        check(`${tag}: the starting region is on the screen`, d.x >= 0 && d.y >= 0 && d.x + d.w <= w && d.y + d.h <= h);
        check(`${tag}: the starting region is centred`,
            Math.abs(d.x + d.w / 2 - w / 2) <= 1 && Math.abs(d.y + d.h / 2 - h / 2) <= 1);
        const pts = handlePoints(d);
        check(`${tag}: handles on the selection's own corners and sides`,
            pts[0][1] === d.x && pts[0][2] === d.y && pts[4][1] === d.x + d.w && pts[4][2] === d.y + d.h);
        check(`${tag}: every handle grabs itself`, pts.every(([name, x, y]) => regionHit(d, x, y) === name));
        const moved = dragRegion(d, 'move', 10000, 10000, { x: 0, y: 0, w, h });
        check(`${tag}: a move stops at the far corner`, moved.x + moved.w === w && moved.y + moved.h === h,
            JSON.stringify(moved));
        const grown = dragRegion(d, 'se', 10000, 10000, { x: 0, y: 0, w, h });
        check(`${tag}: a resize stops at the screen edge`, grown.x + grown.w === w && grown.y + grown.h === h);
        const px = regionToPixels(d, { w, h }, { w: pw, h: ph });
        check(`${tag}: the crop is the region in physical pixels`,
            Math.abs(px.x - d.x * pw / w) <= 1 && Math.abs(px.w - d.w * pw / w) <= 1 &&
            px.x + px.w <= pw && px.y + px.h <= ph, JSON.stringify(px));
    }
}

// A click without a drag is not a selection, so the drag gives the old one back.
check('a click is not big enough', !bigEnough({ x: 5, y: 5, w: 0, h: 0 }));
check('a thin line is not big enough', !bigEnough({ x: 5, y: 5, w: 200, h: 2 }));
check('a real drag is', bigEnough({ x: 5, y: 5, w: 40, h: 30 }));

// The windows on screen, and the one a click picks.
const rect = { x: 0, y: 0, w: 100, h: 100 };
const wins = [
    { id: 1, workspace: 0, focused: false, rect },
    { id: 2, workspace: 1, focused: true, rect },
    { id: 3, workspace: 0, focused: true, rect: { x: 50, y: 50, w: 100, h: 100 } },
    { id: 4, workspace: 0, focused: false, minimized: true, rect },
];
const ids = (list) => list.map((w) => w.id).join();
const shown = windowsOnScreen(wins, 0, [1, 3]);
check('only windows on screen, the topmost first', ids(shown) === '1,3' && ids(windowsOnScreen(wins, 0, [3, 1])) === '3,1');
check('without the stack the focused window is on top', ids(windowsOnScreen(wins, 0)) === '3,1');
check('a window that left the stack is gone', ids(windowsOnScreen(wins, 0, [3])) === '3');
check('a click takes the topmost window', windowAt(shown, 60, 60)?.id === 1 && windowAt(shown, 120, 120)?.id === 3);
check('a click beside the windows takes none', windowAt(shown, 100, 10) === null);
check('the focused window is the default', defaultWindow(shown) === 3 && defaultWindow(shown.slice(0, 1)) === 1);
check('no window', defaultWindow([]) === null && nextWindow([], 1, 1) === null);
check('Tab goes around', nextWindow(shown, 3, 1) === 1 && nextWindow(shown, 1, -1) === 3 && nextWindow(shown, null, 1) === 3);

// Settings file.
const none = { pointer: false, audio: 'none', region: null, regions: {} };
check('missing file gives the defaults', eq(parseSettings(''), none));
check('garbage gives the defaults', eq(parseSettings('{not json'), none));
check('array gives the defaults', eq(parseSettings('[1]'), none));
check('a file with only the last region reads back', eq(parseSettings(JSON.stringify({ pointer: true, region: saved })),
    { pointer: true, audio: 'none', region: saved, regions: { 'DP-1': { x: 100, y: 50, w: 300, h: 200 } } }));
check('a non-boolean pointer is ignored', parseSettings('{"pointer":"yes"}').pointer === false);
check('no audio is the default', parseSettings('{"pointer":true}').audio === 'none');
for (const a of ['none', 'desktop', 'desktop+mic']) {
    check(`the sound choice ${a} reads back`, parseSettings(JSON.stringify({ audio: a })).audio === a);
}
check('an unknown sound choice is no audio', parseSettings('{"audio":"mic"}').audio === 'none');
check('a non-string sound choice is no audio', parseSettings('{"audio":true}').audio === 'none');
check('a half region is ignored', parseSettings('{"region":{"connector":"DP-1","x":1}}').region === null);

// Remembering regions: saved, written, read back and restored per screen.
let st = parseSettings('');
st.audio = 'desktop+mic';
st = rememberRegionIn(st, 'DP-1', { x: 100, y: 50, w: 300, h: 200 });
st = rememberRegionIn(st, 'HDMI-A-1', { x: 10.4, y: 20, w: 400, h: 300 });
check('the last region is the newest', eq(st.region, { connector: 'HDMI-A-1', x: 10, y: 20, w: 400, h: 300 }));
check('each screen keeps its own', eq(st.regions['DP-1'], { x: 100, y: 50, w: 300, h: 200 }));
const back = parseSettings(JSON.stringify(st));
check('the settings file round-trips', eq(back, st), JSON.stringify(back));
check('the sound choice survives a region being remembered', back.audio === 'desktop+mic');
const big = { w: 1920, h: 1080 };
check('reopening gives the last region on its screen',
    eq(pickSavedRegion(back, [{ connector: 'DP-1', size: big }, { connector: 'HDMI-A-1', size: big }]),
        { connector: 'HDMI-A-1', x: 10, y: 20, w: 400, h: 300 }));
check('with its screen gone, another screen\'s own region',
    eq(pickSavedRegion(back, [{ connector: 'DP-1', size: big }]), { connector: 'DP-1', x: 100, y: 50, w: 300, h: 200 }));
check('a region never moves to a screen it was not taken on',
    pickSavedRegion(back, [{ connector: 'DP-2', size: big }]) === null);
check('a region that no longer fits its screen is not restored',
    eq(pickSavedRegion(back, [{ connector: 'HDMI-A-1', size: { w: 300, h: 300 } }, { connector: 'DP-1', size: big }]),
        { connector: 'DP-1', x: 100, y: 50, w: 300, h: 200 }));
check('a screen without a size yet restores nothing',
    pickSavedRegion(back, [{ connector: 'HDMI-A-1', size: null }]) === null);
check('nothing saved restores nothing', pickSavedRegion(parseSettings(''), [{ connector: 'DP-1', size: big }]) === null);
// A region saved at 1x on a 2560x1440 screen still fits at 1.25 (2048x1152) only if
// it lies inside, and comes back unchanged in logical pixels.
const scaled = rememberRegionIn(parseSettings(''), 'DP-1', { x: 1800, y: 900, w: 200, h: 200 });
check('after a scale change, a region that still fits comes back',
    eq(pickSavedRegion(scaled, [{ connector: 'DP-1', size: { w: 2048, h: 1152 } }]), { connector: 'DP-1', x: 1800, y: 900, w: 200, h: 200 }));
check('after a scale change, one that does not fit is dropped',
    pickSavedRegion(scaled, [{ connector: 'DP-1', size: { w: 1707, h: 960 } }]) === null);
let many = parseSettings('');
for (let i = 0; i < MAX_SAVED_REGIONS + 3; i++) many = rememberRegionIn(many, `S-${i}`, { x: i, y: 0, w: 50, h: 50 });
check('only the newest screens are kept', Object.keys(many.regions).length === MAX_SAVED_REGIONS && !many.regions['S-0'] &&
    !!many.regions[`S-${MAX_SAVED_REGIONS + 2}`]);
check('using a screen again makes it the newest', (() => {
    const again = rememberRegionIn(many, 'S-3', { x: 1, y: 1, w: 60, h: 60 });
    const keys = Object.keys(again.regions);
    return keys[keys.length - 1] === 'S-3' && keys.length === MAX_SAVED_REGIONS;
})());
check('a broken saved region is skipped', eq(parseSettings('{"regions":{"DP-1":{"x":"a"},"DP-2":{"x":1,"y":2,"w":30,"h":40}}}').regions,
    { 'DP-2': { x: 1, y: 2, w: 30, h: 40 } }));
// A region that goes on on another screen is the last one, but not a screen's own.
{
    const own = rememberRegionIn(parseSettings(''), 'DP-1', { x: 100, y: 50, w: 300, h: 200 });
    const across = rememberRegionIn(own, 'DP-1', { x: -500, y: 50, w: 900, h: 200 }, true);
    const kept = parseSettings(JSON.stringify(across));
    const box = { x: -1920, y: 0, w: 3840, h: 1080 };
    check('a region across screens comes back',
        eq(pickSavedRegion(kept, [{ connector: 'DP-1', size: big, box }]), { connector: 'DP-1', x: -500, y: 50, w: 900, h: 200 }));
    check('without the other screen, the screen gets its own region back',
        eq(pickSavedRegion(kept, [{ connector: 'DP-1', size: big, box: { x: 0, y: 0, ...big } }]),
            { connector: 'DP-1', x: 100, y: 50, w: 300, h: 200 }));
    check('a region across screens needs the desktop', pickSavedRegion(kept, [{ connector: 'DP-1', size: big }])?.x === 100);
    check('a region saved on one screen never reaches onto the next',
        restoreRegion({ connector: 'DP-1', x: 1800, y: 50, w: 300, h: 200 }, 'DP-1', big, { x: 0, y: 0, w: 3840, h: 1080 }) === null);
    check('a region across screens that left its own is not used',
        restoreRegion({ connector: 'DP-1', x: -900, y: 50, w: 900, h: 200, across: true }, 'DP-1', big, box) === null);
}
{
    // Dragged on the right one of two screens.
    const box = { x: -1920, y: 0, w: 3840, h: 1080 };
    check('a selection moves onto the next screen',
        eq(dragRegion(r, 'move', -250, 0, box), { x: -150, y: 100, w: 200, h: 100 }));
    check('a handle reaches the next screen',
        eq(dragRegion(r, 'w', -900, 0, box), { x: -800, y: 100, w: 1100, h: 100 }));
    check('and stops at the edge of the desktop',
        eq(dragRegion(r, 'move', -9000, 0, box), { x: -1920, y: 100, w: 200, h: 100 }));
}
check('remembering without a screen changes nothing', rememberRegionIn(none, null, r) === none);

// The pill's hint: one source, and a sample list that covers every shape it takes,
// so the pill sized for the samples fits every hint.
const samples = hintSamples();
const longest = Math.max(...samples.map((t) => t.length));
let covered = true;
for (const m of ['screen', 'window', 'region']) {
    for (const video of [false, true]) {
        for (const reg of [null, { w: 4, h: 4 }, { w: 650, h: 350 }, { w: HINT_WIDEST_SIDE, h: HINT_WIDEST_SIDE }]) {
            for (const scr of [null, 1, HINT_WIDEST_SCREEN]) {
                const t = hintText(m, video, reg, scr);
                // Same text with every digit made a 9: what the pill was sized for.
                const nines = t.replace(/[0-9]+/g, (d) => '9'.repeat(d.length));
                if (nines.length > longest || !samples.some((x) => x.length >= nines.length)) covered = false;
            }
        }
    }
}
check('the samples cover every hint', covered);
check('a region hint shows its size', hintText('region', false, { w: 500, h: 300 }).startsWith('500 × 300.'));
check('video mode says what it records', hintText('window', true).includes('the highlighted window'));
check('an area too small to record does not offer to start', !hintText('region', true, null, null, true).includes('Press Enter'));
check('several screens name the chosen one', hintText('screen', false, null, 2).includes('screen 2'));
check('one screen does not', hintText('screen', false) === 'Captures the whole screen. Press Enter to capture.');

// A recording has a smallest size, in pixels of the screen: the smallest that a
// working encoder takes (run-recorder.sh --probe-min), and never less than the
// Core's 64 logical pixels.
const software = parseMinimum('0 0\n');
const card = parseMinimum('128 128\n');
check('the minimum is read', card.w === 128 && card.h === 128 && software.w === 0 && parseMinimum('none').h === 0);
const need = (w, h, scale, min) => {
    const n = tooSmallToRecord({ w, h }, scale, min);
    return n ? `${n.w}x${n.h}` : 'ok';
};
check('471 x 86 records with a software encoder', need(471, 86, 1, software) === 'ok');
check('and not with the graphics card only', need(471, 86, 1, card) === '128x128');
for (const [w, h, scale, min, want] of [
    [64, 64, 1, software, 'ok'],
    [63, 64, 1, software, '64x64'],
    [128, 128, 1, card, 'ok'],
    // An odd side loses a pixel, so 129 is 128 in the video.
    [129, 128, 1, card, 'ok'],
    [127, 200, 1, card, '128x128'],
    [200, 127, 1, card, '128x128'],
    // At 150 % 64 logical pixels are 96 of the screen, and 86 are 129, so 128.
    [64, 64, 1.5, software, 'ok'],
    [63, 200, 1.5, software, '96x96'],
    [86, 86, 1.5, card, 'ok'],
    [84, 86, 1.5, card, '128x128'],
    [471, 86, 1.5, card, 'ok'],
    // 64 x 1.333 is 85, 84 in the video. 63 logical pixels are 84 too, but the Core
    // takes 64 only.
    [64, 64, 4 / 3, software, 'ok'],
    [63, 64, 4 / 3, software, '84x84'],
]) {
    const got = need(w, h, scale, min);
    check(`${w} x ${h} at ${scale} with a minimum of ${min.w}`, got === want, got);
}

// The note about it is under the area, else above it, else inside, and never under
// the pill.
const note = { w: 200, h: 24 };
const monitor = { w: 1920, h: 1080 };
const pillAt = { x: 660, y: 830, w: 600, h: 200 };
const at = (r, avoid = pillAt) => JSON.stringify(notePlace(r, note, monitor, avoid));
check('under the area', at({ x: 400, y: 100, w: 100, h: 60 }) === '{"x":350,"y":170}', at({ x: 400, y: 100, w: 100, h: 60 }));
check('above it at the bottom', at({ x: 400, y: 1020, w: 100, h: 60 }) === '{"x":350,"y":986}');
check('above it over the pill', at({ x: 900, y: 780, w: 100, h: 60 }) === '{"x":850,"y":746}');
check('on the screen at the left edge', at({ x: 0, y: 100, w: 20, h: 20 }) === '{"x":10,"y":130}');
check('and at the right edge', at({ x: 1900, y: 100, w: 20, h: 20 }) === '{"x":1710,"y":130}');
check('inside an area as high as the screen', at({ x: 0, y: 0, w: 60, h: 1080 }) === '{"x":10,"y":10}');

print(`selection: ${passes} passed, ${failures} failed`);
if (failures) System.exit(1);
