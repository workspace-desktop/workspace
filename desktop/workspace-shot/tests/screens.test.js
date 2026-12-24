// Checks for the screen logic the screenshot tool and the screencast picker share
// (screens.js) and the numbering rule they share with Settings
// (workspace-theme/screen-numbers.js): numbers with a disabled and a mirrored screen in
// the list, the overlay plan, a dragged region mapped to the Core's global
// coordinates and to frozen-frame pixels on an offset 150% screen and on rotated
// portrait screens, a region over several screens and the one picture made of it,
// number keys on the main row and the keypad, that Capture in
// Screen mode saves the chosen screen's frame, and that a screen unplugged and
// plugged back while its overlay could not paint never loses a frozen frame.
//
//   dbus-run-session -- gjs -m desktop/workspace-shot/tests/screens.test.js
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import GLib from 'gi://GLib';
import System from 'system';
import { screenNumber } from '../../workspace-theme/screen-numbers.js';
import {
    captureTargets,
    desktopBox,
    dragRect,
    homeTarget,
    numberKey,
    planOverlays,
    regionParts,
    regionToGlobal,
    regionToPixels,
    screenCapture,
    screenLabel,
    sortOverlays,
    stitchPlan,
    targetByNumber,
} from '../screens.js';
import { stitch } from '../stitch.js';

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
    same(dragRect(1000, 900, 900, 200, { x: 0, y: 0, w: 1707, h: 960 }), { x: 1000, y: 900, w: 707, h: 60 }));
check('a drag up and to the left stops at 0,0',
    same(dragRect(100, 100, -300, -50, { x: 0, y: 0, w: 1707, h: 960 }), { x: 0, y: 50, w: 100, h: 50 }));
check('a drag inside the screen is untouched',
    same(dragRect(10.4, 20.6, 100.2, 50.1, { x: 0, y: 0, w: 1707, h: 960 }), { x: 10, y: 21, w: 101, h: 50 }));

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
        // The close: DP-1 paints its empty frame and is kept for the next opening,
        // its screen being there; DP-3 never paints, neither where it is nor where it
        // is moved to, so it stays dirty and waits in unflushed.
        for (const ov of [...overlays]) {
            if (ov.connector !== 'DP-3') ov.dirty = false;
            if (ov.dirty) unflushed.add(ov);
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

// A region across screens: a 1920x1080 screen at 100% between a 2560x1440 one at 150%
// on its left (1707x960) and a portrait one that starts higher.
{
    const left = { name: 'left', origin: { x: 0, y: 0 }, size: { w: 1707, h: 960 } };
    const mid = { name: 'mid', origin: { x: 1707, y: 0 }, size: { w: 1920, h: 1080 } };
    const tall = { name: 'tall', origin: { x: 3627, y: -400 }, size: { w: 1080, h: 1920 } };
    const all = [left, mid, tall];
    check('the desktop box is around every screen, seen from one of them',
        same(desktopBox(mid.origin, all), { x: -1707, y: -400, w: 4707, h: 1920 }));
    check('the desktop box of one screen is that screen',
        same(desktopBox(tall.origin, [tall]), { x: 0, y: 0, w: 1080, h: 1920 }));
    const box = desktopBox(mid.origin, all);
    check('a drag from the middle screen runs onto the left one',
        same(dragRect(100, 100, -600, 200, box), { x: -500, y: 100, w: 600, h: 200 }));
    check('a drag stops at the edge of the desktop',
        same(dragRect(100, 100, 9000, 9000, box), { x: 100, y: 100, w: 2900, h: 1420 }));

    const names = (parts) => parts.map((q) => q.on.name).join(' ');
    const r = { x: -500, y: 100, w: 600, h: 200 };
    const parts = regionParts(r, mid.origin, all);
    check('a region over two screens has a part on each, the largest first', names(parts) === 'left mid');
    check('its part on the left screen',
        parts[0].x === 1207 && parts[0].y === 100 && parts[0].w === 500 && parts[0].h === 200 && same(parts[0].at, { x: 0, y: 0 }));
    check('its part on the middle screen',
        parts[1].x === 0 && parts[1].y === 100 && parts[1].w === 100 && parts[1].h === 200 && same(parts[1].at, { x: 500, y: 0 }));
    check('a region that ends at the edge is on one screen',
        names(regionParts({ x: 0, y: 0, w: 1920, h: 1080 }, mid.origin, all)) === 'mid');
    check('a region above the shorter screens is on none',
        regionParts({ x: 0, y: -300, w: 500, h: 200 }, mid.origin, all).length === 0);

    // Two screens with the same pixels: the parts are copied, side by side.
    const right = { name: 'right', origin: { x: 1920, y: 0 }, size: { w: 1920, h: 1080 } };
    const first = { name: 'first', origin: { x: 0, y: 0 }, size: { w: 1920, h: 1080 } };
    const flat = regionParts({ x: 1900, y: 10, w: 120, h: 50 }, first.origin, [first, right])
        .map((q) => ({ ...q, img: { w: 1920, h: 1080 } }));
    const plan = stitchPlan({ w: 120, h: 50 }, flat);
    check('the picture has the size of the region', plan.w === 120 && plan.h === 50 && !plan.gaps);
    check('the right screen fills the right part',
        same(plan.pieces[0].src, { x: 0, y: 10, w: 100, h: 50 }) && same(plan.pieces[0].dst, { x: 20, y: 0, w: 100, h: 50 }));
    check('the left screen fills the left part',
        same(plan.pieces[1].src, { x: 1900, y: 10, w: 20, h: 50 }) && same(plan.pieces[1].dst, { x: 0, y: 0, w: 20, h: 50 }));

    // Mixed scales: the sharper screen gives the scale, the other one is enlarged.
    const mixed = parts.map((q) => ({ ...q, img: q.on === left ? { w: 2560, h: 1440 } : { w: 1920, h: 1080 } }));
    const sharp = stitchPlan(r, mixed);
    check('the picture has the pixels of the sharper screen', sharp.w === 900 && sharp.h === 300);
    check('the sharper screen is copied pixel by pixel',
        sharp.pieces[0].src.w === sharp.pieces[0].dst.w && sharp.pieces[0].src.h === sharp.pieces[0].dst.h);
    check('the other one is enlarged up to it', sharp.pieces[1].src.w === 100 && sharp.pieces[1].dst.w === 150);
    check('the parts meet without a gap', sharp.pieces[0].dst.x + sharp.pieces[0].dst.w === sharp.pieces[1].dst.x);

    // Every split of a region at 150%, and no part ever reads outside its frame.
    let bad = 0;
    for (let x = 1000; x < 1707; x += 7) {
        for (const w of [708, 1111, 1900]) {
            const q = { x, y: 3, w, h: 501 };
            const img = (on) => ({ w: Math.round(on.size.w * 1.5), h: Math.round(on.size.h * 1.5) });
            const z = stitchPlan(q, regionParts(q, left.origin, [left, mid]).map((e) => ({ ...e, img: img(e.on) })));
            const byX = [...z.pieces].sort((a, b) => a.dst.x - b.dst.x);
            const inside = byX.every(({ part, src, dst }) => src.x >= 0 && src.y >= 0 &&
                src.x + src.w <= part.img.w && src.y + src.h <= part.img.h && src.w === dst.w && src.h === dst.h);
            if (!inside || byX[0].dst.x !== 0 || byX[0].dst.w !== byX[1].dst.x || byX[1].dst.x + byX[1].dst.w !== z.w) bad += 1;
        }
    }
    check('no split of a region leaves a gap, blurs, or reads outside a frame', bad === 0);

    const tallPart = { x: 1900, y: -200, w: 400, h: 400 };
    const gap = stitchPlan(tallPart, regionParts(tallPart, mid.origin, all).map((q) => ({ ...q, img: q.on.size })));
    check('a corner without a screen counts as a gap', gap.gaps && gap.w === 400 && gap.h === 400);
}

// The picture itself, from two small screens of one color each: a red one with 40x30
// pixels at 100%, and right of it a blue one with 80x60 pixels at 200%.
{
    const dir = GLib.dir_make_tmp('shot-stitch-XXXXXX');
    const frame = (name, alpha, w, h, color) => {
        const pb = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, alpha, 8, w, h);
        pb.fill(color);
        const file = `${dir}/${name}.png`;
        pb.savev(file, 'png', [], []);
        return file;
    };
    const red = { origin: { x: 0, y: 0 }, size: { w: 40, h: 30 } };
    const blue = { origin: { x: 40, y: 0 }, size: { w: 40, h: 30 } };
    const out = `${dir}/out.png`;
    const pixel = (pb, x, y) => {
        const n = pb.get_n_channels();
        const at = y * pb.get_rowstride() + x * n;
        return [...pb.read_pixel_bytes().get_data().slice(at, at + n)].join(' ');
    };
    // The Core's frames have an alpha channel. Another source may leave it out.
    for (const alpha of [true, false]) {
        const files = new Map([[red, frame('red', alpha, 40, 30, 0xff0000ff)], [blue, frame('blue', alpha, 80, 60, 0x0000ffff)]]);
        const taken = (r) => {
            stitch(r, regionParts(r, red.origin, [red, blue]).map((p) => ({ ...p, file: files.get(p.on) })), out);
            return GdkPixbuf.Pixbuf.new_from_file(out);
        };
        const pb = taken({ x: 10, y: 5, w: 50, h: 20 });
        check(`the picture is as sharp as the sharper screen (alpha ${alpha})`, pb.get_width() === 100 && pb.get_height() === 40);
        check(`it shows both screens up to the edge between them (alpha ${alpha})`,
            pixel(pb, 0, 0) === '255 0 0 255' && pixel(pb, 59, 39) === '255 0 0 255' &&
            pixel(pb, 60, 0) === '0 0 255 255' && pixel(pb, 99, 39) === '0 0 255 255');
        const gap = taken({ x: 30, y: 20, w: 20, h: 20 });
        check(`it is clear where no screen is (alpha ${alpha})`,
            pixel(gap, 0, 0) === '255 0 0 255' && pixel(gap, 39, 0) === '0 0 255 255' && pixel(gap, 5, 39).endsWith(' 0'));
    }
    let threw = false;
    try {
        stitch({ x: 0, y: 0, w: 9, h: 9 }, regionParts({ x: 0, y: 0, w: 9, h: 9 }, red.origin, [red]).map((p) => ({ ...p, file: `${dir}/none.png` })), out);
    } catch (e) {
        threw = true;
    }
    check('a frame that is gone is an error, not a black picture', threw);
    for (const f of ['red', 'blue', 'out']) GLib.unlink(`${dir}/${f}.png`);
    GLib.rmdir(dir);
}

if (failures) {
    print(`${failures} check(s) failed`);
    System.exit(1);
}
print('all screen checks passed');
