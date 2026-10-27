// Checks for the screen logic the screenshot tool and the screencast picker share
// (screens.js) and the numbering rule they share with Settings
// (the-theme/screen-numbers.js): numbers with a disabled and a mirrored screen in
// the list, the overlay plan, a dragged region mapped to the Core's global
// coordinates and to frozen-frame pixels on an offset 150% screen and on rotated
// portrait screens, number keys on the main row and the keypad, that Capture in
// Screen mode saves the chosen screen's frame, and that a screen unplugged and
// plugged back while its overlay could not paint never loses a frozen frame.
//
//   dbus-run-session -- gjs -m m0/the-shot/tests/screens.test.js
import Gdk from 'gi://Gdk?version=4.0';
import System from 'system';
import { screenNumber } from '../../the-theme/screen-numbers.js';
import {
    captureTargets,
    dragRect,
    homeTarget,
    numberKey,
    planOverlays,
    regionToGlobal,
    regionToPixels,
    screenCapture,
    screenLabel,
    sortOverlays,
    targetByNumber,
} from '../screens.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);

// A GetState reply shaped like the Core's (displays.rs): sorted by connector name,
// a connected-but-disabled screen at width 0, and a mirror pinned onto its source.
// DP-1 is a 2560x1440 panel at 150% to the right of DP-3, a 1920x1080 panel turned
// 90 degrees on the left. HDMI-A-2 sits right of DP-1.
const STATE = {
    backend: 'drm',
    outputs: [
        {
            name: 'DP-1', make: 'Dell Inc.', model: 'DELL U2723QE', enabled: true,
            x: 1080, y: 300, width: 1707, height: 960, scale: 1.5, orientation: 'normal',
            current_mode: { width: 2560, height: 1440, refresh_mhz: 59951 }, primary: true,
            mirror_of: null,
        },
        {
            name: 'DP-2', make: 'LG', model: '27GL850', enabled: false,
            x: 0, y: 0, width: 0, height: 0, scale: 1, primary: false, mirror_of: null,
        },
        {
            name: 'DP-3', make: 'BenQ', model: 'GW2480', enabled: true,
            x: 0, y: 0, width: 1080, height: 1920, scale: 1, orientation: '90',
            current_mode: { width: 1920, height: 1080, refresh_mhz: 60000 }, primary: false,
            mirror_of: null,
        },
        {
            name: 'HDMI-A-1', make: 'unknown', model: 'HDMI-A-1', enabled: true,
            x: 1080, y: 300, width: 1707, height: 960, scale: 1.5, primary: false,
            mirror_of: 'DP-1',
        },
        {
            name: 'HDMI-A-2', make: 'Samsung', model: 'S24', enabled: true,
            x: 2787, y: 300, width: 1920, height: 1080, scale: 1, primary: false,
            mirror_of: null,
        },
    ],
};

// --- numbering ------------------------------------------------------------------
// The Settings rule (pages/displays.js): 1 + the index in the unfiltered list.
const settingsRule = STATE.outputs.map((o, i) => [o.name, i + 1]);
check('every screen gets 1 + its place in the full GetState list',
    settingsRule.every(([name, n]) => screenNumber(STATE.outputs, name) === n));
check('a disabled screen keeps its number', screenNumber(STATE.outputs, 'DP-2') === 2);
check('a mirror keeps its number', screenNumber(STATE.outputs, 'HDMI-A-1') === 4);
check('an unknown name has no number', screenNumber(STATE.outputs, 'eDP-1') === 0);
check('no list, no number', screenNumber(undefined, 'DP-1') === 0 && screenNumber(STATE.outputs, '') === 0);

const targets = captureTargets(STATE);
check('capture targets leave out the disabled screen and the mirror',
    same(targets.map((t) => t.name), ['DP-1', 'DP-3', 'HDMI-A-2']));
check('capture targets keep their Settings numbers, gaps included',
    same(targets.map((t) => t.number), [1, 3, 5]));
check('capture targets carry their layout position',
    same(targets.map((t) => [t.x, t.y, t.width, t.height]),
        [[1080, 300, 1707, 960], [0, 0, 1080, 1920], [2787, 300, 1920, 1080]]));
check('the primary is home', homeTarget(targets)?.name === 'DP-1');
check('no primary: the first screen is home',
    homeTarget(targets.map((t) => ({ ...t, primary: false })))?.name === 'DP-1');
check('number keys follow the badges, not the list position',
    targetByNumber(targets, 3)?.name === 'DP-3' && targetByNumber(targets, 2) === null &&
    targetByNumber(targets, 5)?.name === 'HDMI-A-2');
check('the main-row digits 1 to 9 are screen numbers',
    numberKey(Gdk.KEY_1, Gdk) === 1 && numberKey(Gdk.KEY_3, Gdk) === 3 && numberKey(Gdk.KEY_9, Gdk) === 9);
check('so are the keypad digits',
    numberKey(Gdk.KEY_KP_1, Gdk) === 1 && numberKey(Gdk.KEY_KP_5, Gdk) === 5 && numberKey(Gdk.KEY_KP_9, Gdk) === 9);
check('0 and other keys are not',
    numberKey(Gdk.KEY_0, Gdk) === 0 && numberKey(Gdk.KEY_KP_0, Gdk) === 0 && numberKey(Gdk.KEY_a, Gdk) === 0 &&
    numberKey(Gdk.KEY_Return, Gdk) === 0);
check('labels read like Settings: make and model',
    screenLabel(STATE.outputs[0]) === 'Dell Inc. DELL U2723QE');
check('a screen without EDID is called by its connector, not "unknown"',
    screenLabel(STATE.outputs[3]) === 'HDMI-A-1');
check('nothing to read: no targets', captureTargets(null).length === 0 &&
    captureTargets({ outputs: 'nope' }).length === 0);

// --- overlay plan ---------------------------------------------------------------
// GTK lists the mirror as a monitor too (it is a live wl_output), and a monitor
// whose connector has not arrived yet has none.
const monitors = [
    { connector: 'DP-3', monitor: 'mon-dp3' },
    { connector: 'HDMI-A-1', monitor: 'mon-mirror' },
    { connector: null, monitor: 'mon-new' },
    { connector: 'DP-1', monitor: 'mon-dp1' },
];
const plan = planOverlays(targets, monitors);
check('one overlay per capturable screen GTK knows, home first',
    same(plan.map((p) => [p.target.name, p.monitor, p.home]),
        [['DP-1', 'mon-dp1', true], ['DP-3', 'mon-dp3', false]]));
const noPrimaryMonitor = planOverlays(targets, [{ connector: 'HDMI-A-2', monitor: 'm5' },
    { connector: 'DP-3', monitor: 'm3' }]);
check('the primary has no monitor: the lowest number with one is home',
    same(noPrimaryMonitor.map((p) => [p.target.name, p.home]), [['DP-3', true], ['HDMI-A-2', false]]));
check('no monitor matches: an empty plan', planOverlays(targets, [{ connector: 'X', monitor: 1 }]).length === 0);

// --- regions --------------------------------------------------------------------
// The Core's AREA picks the screen that holds the region's centre (udev.rs,
// capture_with). The same pick, over the targets' layout rectangles:
const screenAt = (r) => {
    const cx = r.x + Math.trunc(r.w / 2);
    const cy = r.y + Math.trunc(r.h / 2);
    return targets.find((t) => cx >= t.x && cx < t.x + t.width && cy >= t.y && cy < t.y + t.height)?.name;
};
const dp1 = targets[0];
const dp3 = targets[1];
const onDp1 = { x: 100, y: 50, w: 400, h: 300 };
const g1 = regionToGlobal(dp1, onDp1);
check('a region on the offset screen moves by that screen\'s origin',
    same(g1, { x: 1180, y: 350, w: 400, h: 300 }));
check('the Core captures the screen the region was drawn on', screenAt(g1) === 'DP-1');
check('sent window-local, the same region would land on the screen at 0,0',
    screenAt(onDp1) === 'DP-3');

// Frozen frame of DP-1: 2560x1440 physical pixels under a 1707x960 window.
check('150%: logical region to physical pixels',
    same(regionToPixels(onDp1, { w: 1707, h: 960 }, { w: 2560, h: 1440 }), { x: 150, y: 75, w: 600, h: 450 }));
check('a crop at the edge stays inside the frame',
    same(regionToPixels({ x: 1600, y: 900, w: 107, h: 60 }, { w: 1707, h: 960 }, { w: 2560, h: 1440 }),
        { x: 2400, y: 1350, w: 160, h: 90 }));

// DP-3 is a 1920x1080 panel turned 90 degrees. The Core writes screenshots upright
// (capture_to_png, upright: true): the frame is 1080x1920, the window's shape.
const portraitFrame = { w: 1080, h: 1920 };
const low = { x: 40, y: 1500, w: 1000, h: 400 };
check('portrait at 100%: the crop is the region',
    same(regionToPixels(low, { w: 1080, h: 1920 }, portraitFrame), low));
check('portrait: the region maps to its own screen', screenAt(regionToGlobal(dp3, low)) === 'DP-3');
// A 2560x1440 panel turned 270 degrees at 125%: a 1152x2048 window over a 1440x2560 frame.
check('portrait at 125%: both axes scale by 1.25',
    same(regionToPixels({ x: 100, y: 200, w: 300, h: 400 }, { w: 1152, h: 2048 }, { w: 1440, h: 2560 }),
        { x: 125, y: 250, w: 375, h: 500 }));

// A drag that starts on DP-1 near its bottom right corner and runs off the screen.
check('a drag stops at the edge of the screen it started on',
    same(dragRect(1000, 900, 900, 200, 1707, 960), { x: 1000, y: 900, w: 707, h: 60 }));
check('a drag up and to the left stops at 0,0',
    same(dragRect(100, 100, -300, -50, 1707, 960), { x: 0, y: 50, w: 100, h: 50 }));
check('a drag inside the screen is untouched',
    same(dragRect(10.4, 20.6, 100.2, 50.1, 1707, 960), { x: 10, y: 21, w: 101, h: 50 }));

// --- Screen mode Capture --------------------------------------------------------
// Three screens, all frozen. The tool sits on DP-1 (home), the user chose DP-3.
const overlays = [
    { connector: 'DP-1', freezePath: '/run/shots/freeze-dp1.png' },
    { connector: 'DP-3', freezePath: '/run/shots/freeze-dp3.png' },
    { connector: 'HDMI-A-2', freezePath: '/run/shots/freeze-hdmi.png' },
];
const chosen = screenCapture(overlays, 'DP-3');
check('Capture saves the chosen screen\'s frozen frame, not the home screen\'s',
    chosen.freeze === overlays[1] && chosen.freeze.freezePath === '/run/shots/freeze-dp3.png');
const onItsWay = { connector: 'DP-3', freezePath: null, pendingPath: '/run/shots/freeze-dp3.png' };
check('a chosen screen whose frame is on its way waits for that frame',
    screenCapture([overlays[0], onItsWay], 'DP-3').pending === onItsWay);
check('a landed frame wins over one on its way',
    screenCapture([{ ...onItsWay, freezePath: '/run/shots/landed.png' }], 'DP-3').freeze?.freezePath ===
        '/run/shots/landed.png');
check('a chosen screen whose freeze never landed is captured live, by name',
    same(screenCapture([{ connector: 'DP-3', freezePath: null, pendingPath: null }, overlays[0]], 'DP-3'),
        { live: 'DP-3' }));
check('a chosen screen without an overlay is captured live, by name',
    same(screenCapture(overlays.slice(0, 2), 'HDMI-A-2'), { live: 'HDMI-A-2' }));
check('no screen known: an unnamed live capture', same(screenCapture(overlays, null), { live: null }));

// --- overlays across reconnects ------------------------------------------------
// The bookkeeping shot.js does around sortOverlays, run through twelve openings in
// which DP-3 is unplugged and plugged back in turn. Every plug-in brings a new
// monitor object, as GDK does. DP-3's overlay never manages to paint its empty
// closing frame, nor anywhere else it is moved to: the worst case, a window that
// stays dirty for good. A dirty window destroyed is a frozen frame kept for good.
{
    let created = 0;
    const dirtyDestroyed = [];
    let overlays = [];
    const unflushed = new Set();
    const destroy = (ov) => {
        if (ov.dirty) dirtyDestroyed.push(ov.connector);
    };
    for (let cycle = 1; cycle <= 12; cycle++) {
        const dp3 = cycle % 2 === 1;
        const mons = [{ connector: 'DP-1', monitor: { cycle } }];
        if (dp3) mons.push({ connector: 'DP-3', monitor: { cycle } });
        const plans = planOverlays(targets, mons);
        // ensureOverlays
        const { pairs, destroy: clean, flush } = sortOverlays(plans, [...new Set([...overlays, ...unflushed])]);
        overlays = pairs.map(([p, ov]) => {
            if (ov) {
                unflushed.delete(ov);
                ov.monitor = p.monitor; // rebound to the monitor GTK has now
                return ov;
            }
            created += 1;
            return { connector: p.target.name, home: p.home, monitor: p.monitor, dirty: false };
        });
        clean.forEach(destroy);
        flush.forEach((ov) => unflushed.add(ov));
        // The opening freezes every screen.
        for (const ov of overlays) ov.dirty = true;
        // The close: DP-1 paints its empty frame and stays (home); DP-3 never does,
        // neither where it is nor where it is moved to, so it stays dirty.
        for (const ov of [...overlays]) {
            if (ov.connector !== 'DP-3') ov.dirty = false;
            if (!ov.dirty && !ov.home) {
                destroy(ov);
                overlays = overlays.filter((o) => o !== ov);
            } else if (ov.dirty) {
                unflushed.add(ov);
            }
        }
    }
    check('no dirty overlay is ever destroyed across six unplug and plug-in cycles',
        dirtyDestroyed.length === 0);
    check(`the screen that comes back gets its old overlay again (${created} windows made)`,
        created === 2);
    check('at most one window waits for its empty frame', unflushed.size <= 1);

    // The rule this replaces matched the monitor OBJECT and destroyed parked windows
    // past four: the same sequence made a new DP-3 window on every plug-in.
    const sameObject = (ov, p) => ov.connector === p.target.name && ov.monitor === p.monitor && ov.home === p.home;
    const plan = planOverlays(targets, [{ connector: 'DP-3', monitor: { cycle: 9 } }])[0];
    check('a monitor object GTK made again would not have matched by identity',
        !sameObject({ connector: 'DP-3', home: plan.home, monitor: { cycle: 7 } }, plan) &&
        sortOverlays([plan], [{ connector: 'DP-3', home: plan.home, monitor: { cycle: 7 }, dirty: true }]).pairs[0][1] !== null);
}

if (failures) {
    print(`${failures} check(s) failed`);
    System.exit(1);
}
print('all screen checks passed');
