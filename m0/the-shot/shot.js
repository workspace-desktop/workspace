#!/usr/bin/env -S gjs -m
//
// the-shot: the shell's screenshot UI, GNOME-style.
//
// One overlay per screen and a small control pill on the primary: capture a whole
// SCREEN (click a screen to choose it), a WINDOW (picked from the live Windows1
// list), or a REGION (drag a rectangle on any screen). Photos land in
// ~/Pictures/Screenshots/ with timestamped names. The cursor toggle is a stub for
// now: the nested Core never composites a cursor (the host draws it), so captures
// are cursor-less until the TTY backend's cursor plane lands. VIDEO waits for
// wlr-screencopy (a real capture stream).
//
// Capture flow: the Core renders offscreen into its PRIVATE screenshot dir and
// answers with the path the file will have. the-shot polls for the file and MOVES
// it to ~/Pictures/Screenshots. While the Core renders, the overlays are fully
// transparent, so the tool is never in its own picture.
//
// Process model: unique GApplication (org.theshell.Shot). The first spawn shows,
// later spawns (PrintScreen in the Core, the system-control camera button) toggle
// the resident instance.

import Gtk from 'gi://Gtk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';
import Cairo from 'cairo';
import { installUserTheme } from '../the-theme/theme.js';
import { ControlChannel, ControlQueue } from './control.js';
import {
    captureTargets,
    dragRect,
    homeTarget,
    numberKey,
    planOverlays,
    regionToGlobal,
    regionToPixels,
    screenCapture,
    sortOverlays,
    targetByNumber,
} from './screens.js';

let _themeMonitor = null; // keeps the theme file watch alive
import system from 'system';

const LayerShell = await import('gi://Gtk4LayerShell')
    .then((m) => m.default)
    .catch(() => null);

// Captures go over the Core's private control channel (control.js), one request
// at a time and spaced out, through this queue.
const channel = new ControlChannel();
const control = new ControlQueue({
    send: (line, cb) => channel.send(line, cb),
    ready: () => channel.ready,
});
function controlRequest(line, cb, opts) {
    control.request(line, cb, opts);
}

const WorkspacesProxy = Gio.DBusProxy.makeProxyWrapper(`
<node><interface name="org.theshell.Workspaces1">
  <property name="ActiveWorkspace" type="u" access="read"/>
</interface></node>`);

const SAVE_DIR = GLib.build_filenamev([
    GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_PICTURES) ||
        GLib.build_filenamev([GLib.get_home_dir(), 'Pictures']),
    'Screenshots',
]);

const app = new Gtk.Application({ application_id: 'org.theshell.Shot' });

let started = false; // the first activation has set the app up
// The current opening, from show() to hide(), or null while the tool is closed. It
// holds one state object per screen (see screenState) and acts as the generation
// guard: every timer and reply that belongs to an opening compares its own against
// this one and does nothing once a different opening (or none) is current. The
// overlay windows outlive openings, so nothing of an opening is kept on them except
// `ov.current`, which only the current opening sets.
let open = null;
let visible = false; // open and taking input; false while ghosted for a capture
let mode = 'screen'; // screen | window | region
let targets = []; // the screens that can be captured, numbered, from Outputs1.GetState
let chosen = null; // connector of the screen Screen mode captures
let chosenByUser = false; // a click or a key chose it, so the pointer no longer does
let region = null; // { s, x, y, w, h } in the overlay's window coordinates
let dragS = null; // the screen state a region drag is running on
let pickedWindow = null;
let windowsList = []; // Windows1 snapshot for the window picker
let activeWs = 0; // only active-workspace windows are on screen to capture
let workspaces = null;

// The overlay windows, home first: one per screen, each kept alive (hidden) between
// openings while its screen is there. Destroying the extra screens' windows on every
// close and building them again on every opening (0fd307b1) saved about 30 MB idle,
// but each new window sets up a GL renderer and its surface again, and under
// llvmpipe that churn grew the tool by megabytes on every opening (VM: closed PSS
// 147 to 210 MB over eight cycles, against a flat 135 to 152 MB with the windows
// kept). A few kept windows cost a fixed amount; churn costs more every time. An
// overlay goes only once its screen has gone, and only after its empty closing frame
// has painted (afterEmpty); a window that may still show a frozen frame is parked
// instead (`unflushed`), and a screen that comes back takes its window back.
let overlays = [];
let overlaysLayered = false; // whether `overlays` are layer surfaces
let pill = null; // { modes, windowRow, hint, snap, win }, on the home overlay
let closing = 0; // overlays still painting their empty last frame before they unmap
let reopenWanted = false; // a show() that came while the last close was unmapping
// Dirty overlays (installFreeze) that no opening uses now: their screen left, or
// their close saw no paint there. A window keeps the texture of the last frame it
// painted, and one destroyed with a frozen frame as its last frame keeps that texture
// for good, so they are never destroyed while dirty (destroyOverlay). They wait,
// hidden, for a close of the tool to paint their empty frame on a screen that is
// still there (flushOverlay), or for an opening that has their screen again
// (ensureOverlays, which goes by connector name). No cap: each holds one frame until
// then, and a screen that comes back takes its own window back.
const unflushed = new Set();

// FREEZE-AT-OPEN: the moment the tool opens, every screen is captured while its
// overlay is still transparent, and the frame is shown as that overlay's
// background. The screens the user reacted to are the screens they shoot, even if
// reality moves on (user report: "freeze immediately so you don't miss
// something"). Screen and region captures serve from the frozen frames; window
// capture stays live (it re-renders the chosen window on demand).

// Freezes handed to the control queue at once. The queue sends one capture at a
// time, each after the last has landed (control.js), so this only keeps a Capture
// asked for meanwhile from queueing behind every screen's freeze.
const MAX_PENDING_FREEZES = 2;

function dropFile(path) {
    try {
        Gio.File.new_for_path(path).delete(null);
    } catch (e) { /* not there yet / already gone */ }
}

/**
 * Delete a capture nobody wants any more, once it exists. The Core answers before
 * it renders and writes the file on another thread, so deleting right away could
 * miss it and leave a frame of the screen behind in the private dir.
 */
function reapLater(path) {
    let ticks = 0;
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 100, () => {
        const landed = GLib.file_test(path, GLib.FileTest.EXISTS);
        if (landed) dropFile(path);
        return landed || ++ticks > 50 ? GLib.SOURCE_REMOVE : GLib.SOURCE_CONTINUE;
    });
}

/** The screen stops waiting for its frozen frame and shows the live screen, dimmed. */
function showLive(s) {
    s.state = 'live';
    if (s.opening === open && visible) s.ov.win.set_opacity(1);
}

function installFreeze(s, path) {
    s.freezePath = path;
    s.state = 'frozen';
    // From now on the window may paint this frame, and until a close has painted an
    // empty one over it, the window must not be destroyed (closeOverlay).
    s.ov.dirty = true;
    try {
        s.ov.picture.set_filename(path);
        s.ov.picture.set_visible(true);
    } catch (e) {
        logError(e, 'the-shot: could not display the frozen frame');
    }
    s.ov.win.set_opacity(1);
}

function startFreezes(o) {
    // A screen that cannot freeze (see screenState) shows the live screen now.
    for (const s of o.screens) if (s.state === 'live') showLive(s);
    o.freezeQueue = o.screens.filter((s) => s.state === 'pending');
    if (!channel.ready) {
        // No channel: show the live, dimmed UI as before.
        for (const s of o.freezeQueue) showLive(s);
        o.freezeQueue = [];
        return;
    }
    pumpFreezes(o);
}

function pumpFreezes(o) {
    while (o === open && visible && o.freezesPending < MAX_PENDING_FREEZES && o.freezeQueue.length) {
        const s = o.freezeQueue.shift();
        if (s.state !== 'pending') continue;
        o.freezesPending += 1;
        requestFreeze(o, s);
    }
}

function requestFreeze(o, s) {
    // Still wanted: this opening is current, not ghosted, and the screen has not
    // given up on its frame.
    const wanted = () => o === open && visible && s.state === 'pending';
    // Gives the slot back once: when the frame lands or is given up.
    let settled = false;
    const settle = () => {
        if (settled) return;
        settled = true;
        o.freezesPending -= 1;
        pumpFreezes(o);
    };
    let replied = false;
    // Reply watchdog: a Core that never answers (channel open but wedged) must not
    // leave the overlay mapped but invisible. A frame that arrives after this is
    // dropped, not shown: the Core may have rendered it after the overlay turned
    // opaque, with the tool in the picture. The slot goes back too, or the screens
    // still waiting for one would stay invisible over their screens, taking the
    // clicks, until the control request timed out. It starts when the request goes
    // out: before that it waits in the queue for the screen before it to land, which
    // on a slow machine can take longer than this.
    const armWatchdog = () => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => {
        if (!replied && wanted()) {
            showLive(s);
            settle();
        }
        return GLib.SOURCE_REMOVE;
    });
    const name = `freeze-${GLib.get_monotonic_time()}`;
    controlRequest(`FULL ${s.connector} ${name}`, (path, err) => {
        replied = true;
        if (err || !path) {
            if (wanted()) showLive(s);
            settle();
            return;
        }
        // On its way: Capture may take it from here (captureNow, screenCapture).
        if (wanted()) s.pendingPath = path;
        let ticks = 0;
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 100, () => {
            if (!wanted()) {
                // Closed, ghosted for a capture, or gone live meanwhile. A frame
                // Capture took is collect()'s to move; any other is not wanted.
                if (s.takenPath !== path) reapLater(path);
                if (s.pendingPath === path) s.pendingPath = null;
                settle();
                return GLib.SOURCE_REMOVE;
            }
            if (GLib.file_test(path, GLib.FileTest.EXISTS)) {
                s.pendingPath = null;
                installFreeze(s, path);
                settle();
                return GLib.SOURCE_REMOVE;
            }
            if (++ticks > 20) {
                s.pendingPath = null;
                showLive(s); // 2 s without a frame: degrade to the live UI
                reapLater(path);
                settle();
                return GLib.SOURCE_REMOVE;
            }
            return GLib.SOURCE_CONTINUE;
        });
    }, { wanted, sent: armWatchdog });
}

// A region capture cropped CLIENT-SIDE from that screen's frozen frame
// (physical-pixel exact: regionToPixels scales by the frame's size over the window's).
function cropFromFreeze(o, r) {
    const s = r.s;
    try {
        const pb = GdkPixbuf.Pixbuf.new_from_file(s.freezePath);
        const c = regionToPixels(
            r,
            { w: s.ov.win.get_width(), h: s.ov.win.get_height() },
            { w: pb.get_width(), h: pb.get_height() }
        );
        const out = GLib.build_filenamev([
            GLib.path_get_dirname(s.freezePath),
            `area-${GLib.get_monotonic_time()}.png`,
        ]);
        pb.new_subpixbuf(c.x, c.y, c.w, c.h).savev(out, 'png', [], []);
        // The crop is saved: the big full-frame source must not linger in the
        // private dir (one per region shot adds up; Sol review).
        dropFile(s.freezePath);
        s.freezePath = null;
        ghost();
        collect(o, out, s.target);
        return true;
    } catch (e) {
        logError(e, 'the-shot: frozen-region crop failed; falling back to live capture');
        return false;
    }
}

/** Gdk's monitors with their connector names, for planOverlays. */
function gdkMonitors() {
    const list = Gdk.Display.get_default()?.get_monitors?.();
    const out = [];
    if (!list) return out;
    for (let i = 0; i < list.get_n_items(); i++) {
        const monitor = list.get_item(i);
        if (monitor && monitor.is_valid()) out.push({ connector: monitor.get_connector(), monitor });
    }
    return out;
}

/**
 * One opening's state for one screen. A fresh object each opening, so a reply or
 * timer from an earlier opening, which holds its own, can never change this one.
 */
function screenState(o, ov) {
    const target = targets.find((t) => t.name === ov.connector) ?? null;
    const s = {
        opening: o,
        ov,
        target,
        connector: ov.connector,
        origin: target ? { x: target.x, y: target.y } : null,
        state: 'pending', // pending | frozen | live
        freezePath: null, // the frozen frame, once it has landed
        pendingPath: null, // the frozen frame while the Core is still writing it
        takenPath: null, // a pending frame Capture took over
    };
    if (!overlaysLayered) {
        // An ordinary window, not a fullscreen overlay: a frozen frame would not
        // line up with anything, so it shows the live screen.
        s.state = 'live';
    } else if (!s.connector) {
        // No output list, so no name for this screen. Without a name a freeze could
        // be of the wrong screen (the one under the pointer, shown here sideways if
        // it is a portrait one), so this overlay stays live and only learns where it
        // is, for the captures: from where its surface was last, now, and from
        // enter-monitor (makeOverlay) once it maps.
        s.state = 'live';
        const surface = ov.win.get_surface();
        const mon = surface ? Gdk.Display.get_default()?.get_monitor_at_surface(surface) : null;
        if (mon) learnMonitor(s, mon);
    }
    return s;
}

function learnMonitor(s, mon) {
    s.connector = mon.get_connector() ?? null;
    const g = mon.get_geometry();
    s.origin = { x: g.x, y: g.y };
    if (s.connector && !chosen) chosen = s.connector;
}

function show() {
    if (open || !started) return;
    // The last close is still painting its empty frame: open once it has unmapped.
    if (closing) {
        reopenWanted = true;
        return;
    }
    region = null;
    dragS = null;
    try {
        activeWs = workspaces?.ActiveWorkspace ?? 0;
    } catch (e) {
        activeWs = 0;
    }
    // Re-read the screens on every open: a monitor can arrive or leave while the
    // tool is idle in the background, and an overlay or a button for a screen that
    // is gone would capture nothing at all.
    loadScreens();
    chosen = homeTarget(targets)?.name ?? null;
    chosenByUser = false;
    try {
        ensureOverlays();
    } catch (e) {
        // Half a set of overlays (no pill, no keyboard) would only block input.
        logError(e, 'the-shot: could not build the overlays');
        destroyOverlays();
        destroyStrays();
        return;
    }
    const o = {
        screens: [],
        freezeQueue: [],
        freezesPending: 0,
        pointerSeen: false,
        clearing: null,
        closedBy: null, // 'screens' when a screen change closed the tool (closeForScreens)
    };
    open = o;
    visible = true;
    for (const ov of overlays) {
        const s = screenState(o, ov);
        ov.current = s;
        o.screens.push(s);
        resetOverlay(ov, s);
    }
    refreshWindows(() => {
        if (o === open) refreshUi();
    });
    refreshUi();
    // Present TRANSPARENT: the freeze captures render while each overlay is a
    // no-op buffer, so the tool never photobombs its own frozen frames. An overlay
    // turns opaque when its frame lands, or when it gives up and shows live.
    for (const ov of overlays) {
        ov.win.set_opacity(0);
        ov.win.present();
    }
    startFreezes(o);
}

function hide() {
    const o = open;
    if (!o) return;
    open = null;
    visible = false;
    region = null;
    dragS = null;
    // A live capture still clearing the overlays (clearForLive) is off.
    for (const h of o.clearing ?? []) h.cancel();
    // A copy: closing an overlay that never mapped destroys it at once. The pictures
    // let go of their frozen frames here, before the files are deleted below.
    for (const ov of [...overlays]) {
        ov.current = null;
        closeOverlay(ov);
    }
    // And another try for the dirty windows no opening uses.
    for (const ov of [...unflushed]) {
        if (!overlays.includes(ov)) flushOverlay(ov);
    }
    for (const s of o.screens) {
        if (s.freezePath) {
            dropFile(s.freezePath);
            s.freezePath = null;
        }
    }
    // A crop's pixbuf is a JS-owned object and lives until the next garbage
    // collection, which an idle resident process may not run for a long time.
    GLib.idle_add(GLib.PRIORITY_LOW, () => {
        system.gc();
        return GLib.SOURCE_REMOVE;
    });
    if (!channel.ready) quitSoon();
}

/**
 * End the resident process once the tool has closed without a control channel. A
 * channel that went down stays down (control.js: the fd number may belong to another
 * socket by then), and the next PrintScreen's spawn, which brings a fresh fd, would
 * only activate this instance. Ended, the next spawn starts with a working channel.
 */
function quitSoon() {
    // A moment for the notice to go out; opened again meanwhile, the next close
    // tries again. Closes still painting their empty frames do not matter: the
    // process ending frees every frame.
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 500, () => {
        if (open) return GLib.SOURCE_REMOVE;
        try {
            Gio.DBus.session.flush_sync(null);
        } catch (e) { /* the notice is best-effort */ }
        app.quit();
        return GLib.SOURCE_REMOVE;
    });
}

// How a close waits for its empty frame: one more frame is asked for after each
// paint, and again every CLOSE_RETRY_MS in case a request went unanswered. The
// overlay is invisible and takes no input meanwhile, so waiting costs nothing. After
// CLOSE_GIVE_UP_MS without two paints (a screen that shows no frames: switched off,
// or gone) it unmaps anyway.
const CLOSE_RETRY_MS = 250;
const CLOSE_GIVE_UP_MS = 2000;

/**
 * Unmap an overlay, but only after it has painted one frame without its frozen
 * frame. A window keeps the texture of the last frame it painted: hidden right after
 * the texture was dropped, it held the frame (a full-screen texture, ~14 MB per
 * screen at 1440p) until it next painted, and one destroyed that way never let go of
 * it at all, so every close added a frame per screen (VM report, measured again on
 * broadway: 42 MB a close for three 1440p frames). Fully transparent windows paint no
 * frame, so the closing frame is nearly so: content hidden, background clear, 1%
 * opacity. It is invisible. The first paint after the change can be a frame that was
 * already under way, so the window asks for one more and unmaps after that one.
 * What happens to it then is afterEmpty's call.
 */
function closeOverlay(ov) {
    if (ov.closing) return;
    paintEmpty(ov, (released) => afterEmpty(ov, released, false));
}

/**
 * The empty look: no content, clear, 1% opacity. A fully transparent GTK window paints
 * no new frame at all, and the compositor keeps showing (and capturing) its last one;
 * at 1% it paints, and what it paints is empty. `inert` (a close): it also gives up
 * the keyboard and the clicks. Without (before a live capture), the home overlay
 * keeps the keyboard, which the clipboard write needs.
 */
function emptyLook(ov, inert = true) {
    ov.picture.set_paintable(null);
    ov.picture.set_visible(false);
    ov.win.add_css_class('shot-closing');
    ov.root.set_visible(false);
    ov.win.set_sensitive(false);
    if (inert) setInert(ov, true);
    ov.win.set_opacity(0.01);
}

/**
 * cb('painted') once `ov` has painted two frames from now, cb('timeout') if it has not
 * after CLOSE_GIVE_UP_MS, cb('canceled') after cancel(). The first paint can be a
 * frame that was already under way, so the second is the one that shows what was set
 * before the call, and by then the compositor has taken the first: it sent the frame
 * callback that let the second one paint. cb runs from an idle callback, never inside
 * the frame clock's signal. `clock` is the window's frame clock (it must be mapped).
 */
function awaitTwoPaints(ov, clock, cb) {
    let paints = 0;
    let handler = 0;
    let retry = 0;
    let giveUp = 0;
    let done = false;
    const finish = (how) => {
        if (done) return;
        done = true;
        if (handler) clock.disconnect(handler);
        if (retry) GLib.source_remove(retry);
        if (giveUp) GLib.source_remove(giveUp);
        handler = retry = giveUp = 0;
        GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
            cb(how);
            return GLib.SOURCE_REMOVE;
        });
    };
    handler = clock.connect('after-paint', () => {
        // GTK paints only when asked, so the second frame has to be asked for.
        if (++paints >= 2) finish('painted');
        else ov.win.queue_draw();
    });
    retry = GLib.timeout_add(GLib.PRIORITY_DEFAULT, CLOSE_RETRY_MS, () => {
        ov.win.queue_draw();
        return GLib.SOURCE_CONTINUE;
    });
    giveUp = GLib.timeout_add(GLib.PRIORITY_DEFAULT, CLOSE_GIVE_UP_MS, () => {
        giveUp = 0;
        finish('timeout');
        return GLib.SOURCE_REMOVE;
    });
    ov.win.queue_draw();
    return { cancel: () => finish('canceled') };
}

/**
 * Give `ov` the empty look and wait until it has painted it twice: done(true). Not
 * mapped, it cannot paint: done(false) at once. No two paints in CLOSE_GIVE_UP_MS:
 * done(false). done never runs inside the frame clock's signal: unmapping,
 * destroying or opening again from there would take the surface away under it.
 */
function paintEmpty(ov, done) {
    emptyLook(ov, true);
    const clock = ov.win.get_mapped() ? ov.win.get_frame_clock() : null;
    if (!clock) {
        done(false);
        return;
    }
    closing += 1;
    ov.closing = awaitTwoPaints(ov, clock, (how) => {
        ov.closing = null;
        // Before the count drops: done may start another paint (a flush), and the
        // tool opens again only once all of them are over.
        done(how === 'painted');
        closing -= 1;
        if (closing === 0 && reopenWanted) {
            reopenWanted = false;
            show();
        }
    });
}

/**
 * What becomes of an overlay once its empty frame has painted (`released`) or could
 * not. A clean one (painted, or it never showed a frozen frame) is unmapped and kept
 * for the next opening while its screen is there (keptAfterClose), and destroyed
 * once it is not. A dirty one is never destroyed: unmapped and kept in `unflushed`,
 * and the first time also moved to a screen that is still there to paint its empty
 * frame there (flushOverlay). After that the next close of the tool tries again, or
 * an opening that has its screen again takes it back.
 */
function afterEmpty(ov, released, flushed) {
    if (released) ov.dirty = false;
    ov.win.set_visible(false);
    if (!ov.dirty) {
        unflushed.delete(ov);
        if (!keptAfterClose(ov)) destroyOverlay(ov);
        return;
    }
    unflushed.add(ov);
    if (!flushed) flushOverlay(ov);
}

/**
 * Whether a clean overlay stays, hidden, for the next opening: it belongs to the
 * current set and its screen is still connected. One moved to another screen to paint
 * its empty frame (flushOverlay) counts by its own connector; the next opening pins it
 * back (ensureOverlays). The single overlay without a monitor stays.
 */
function keptAfterClose(ov) {
    if (!overlays.includes(ov)) return false;
    if (!overlaysLayered || ov.connector === null) return true;
    return gdkMonitors().some((m) => m.connector === ov.connector);
}

/**
 * Paint a dirty, hidden overlay's empty frame on a screen that is still there: its
 * own one is gone or shows no frames, and an unmapped window cannot paint. Moved to
 * that screen and mapped with the empty look, so it is invisible and takes no input.
 */
function flushOverlay(ov) {
    if (ov.closing || !overlaysLayered) return;
    const mon = flushMonitor(ov);
    if (!mon) return; // nowhere to paint now; stays in unflushed for the next try
    if (ov.monitor !== mon) {
        LayerShell.set_monitor(ov.win, mon);
        ov.monitor = mon;
    }
    emptyLook(ov);
    ov.win.present();
    paintEmpty(ov, (released) => afterEmpty(ov, released, true));
}

/**
 * A screen to paint a stray overlay's empty frame on: the home overlay's screen, else
 * any other GTK knows, else the overlay's own if GTK still knows it. Its own comes
 * last because that is where the paint just failed. Null when there is none.
 */
function flushMonitor(ov) {
    const mons = gdkMonitors().map((m) => m.monitor);
    const own = ov.monitor;
    const home = overlays.find((o) => o.home && o !== ov)?.monitor;
    if (home && home !== own && mons.includes(home)) return home;
    return mons.find((m) => m !== own) ?? (own && mons.includes(own) ? own : null);
}

/**
 * An inert overlay takes neither the keyboard nor the pointer. The Core re-derives
 * keyboard focus on every layer commit (handlers.rs), so keyboard mode NONE hands the
 * keyboard back with the next frame, and it hit-tests the input region, so an empty
 * one lets clicks through to what is under the overlay.
 */
function setInert(ov, inert) {
    ov.inert = inert;
    if (overlaysLayered) {
        LayerShell.set_keyboard_mode(
            ov.win,
            !inert && ov.home ? LayerShell.KeyboardMode.EXCLUSIVE : LayerShell.KeyboardMode.NONE
        );
    }
    applyInput(ov);
}

/**
 * The input region: empty while the overlay is inert or ghosted (`passClicks`), so
 * clicks go to what is under it; null, the whole surface, otherwise.
 */
function applyInput(ov) {
    ov.win.get_surface()?.set_input_region(ov.inert || ov.passClicks ? new Cairo.Region() : null);
}

/** Get an overlay ready for a new opening: last opening's look and leftovers gone. */
function resetOverlay(ov, s) {
    ov.passClicks = false;
    setInert(ov, false);
    ov.win.remove_css_class('shot-closing');
    ov.root.set_visible(true);
    ov.win.set_sensitive(true);
    ov.picture.set_paintable(null);
    ov.picture.set_visible(false);
    ov.rubber.set_visible(false);
    if (s.target) {
        ov.badgeNumber.set_label(`${s.target.number}`);
        ov.badgeName.set_label(s.target.label);
    }
}

// Out of the way while a capture lands, which can take seconds or never happen:
// every overlay shows the empty look and lets clicks through, so the desktop stays
// usable meanwhile. Still mapped, and the home overlay keeps the keyboard: the
// compositor denies set_selection from a client without keyboard focus, and the
// capture goes to the clipboard. The empty look paints at 1% because a fully
// transparent window paints no frame, and a new input region only takes effect with
// the next frame. A live capture also waits for that frame (capture, clearForLive).
function ghost() {
    if (!open) return;
    visible = false;
    for (const s of open.screens) {
        emptyLook(s.ov, false);
        s.ov.passClicks = true;
        applyInput(s.ov);
    }
}

function refreshWindows(done) {
    Gio.DBus.session.call(
        'org.theshell.Core',
        '/org/theshell/Windows',
        'org.freedesktop.DBus.Properties',
        'Get',
        new GLib.Variant('(ss)', ['org.theshell.Windows1', 'Windows']),
        null,
        Gio.DBusCallFlags.NONE,
        -1,
        null,
        (conn, res) => {
            try {
                const [value] = conn.call_finish(res).deepUnpack();
                windowsList = value.deepUnpack().map((entry) => {
                    const get = (k) => (entry[k] !== undefined ? entry[k].deepUnpack() : undefined);
                    return {
                        id: get('id'),
                        title: get('title') || get('app_id') || `window ${get('id')}`,
                        workspace: get('workspace'),
                    };
                });
            } catch (e) {
                windowsList = [];
            }
            done();
        }
    );
}

// Also put the capture on the clipboard. Best-effort: the file on disk is the
// deliverable, a clipboard hiccup only logs. The resident process keeps the
// selection alive after the window hides.
function copyToClipboard(path) {
    try {
        // Raw PNG bytes with an explicit mime type: a GValue provider only
        // advertises its GType, which crosses process boundaries as nothing.
        const [, data] = GLib.file_get_contents(path);
        const clipboard = Gdk.Display.get_default()?.get_clipboard();
        if (!clipboard) return;
        const ok = clipboard.set_content(
            Gdk.ContentProvider.new_for_bytes('image/png', GLib.Bytes.new(data))
        );
        if (!ok) log('the-shot: could not claim the clipboard (set_content returned false)');
    } catch (e) {
        logError(e, 'the-shot: could not copy to the clipboard');
    }
}

/** A desktop notification, so a failure is visible without a terminal open. */
function notify(summary, body) {
    try {
        Gio.DBus.session.call(
            'org.freedesktop.Notifications', '/org/freedesktop/Notifications',
            'org.freedesktop.Notifications', 'Notify',
            new GLib.Variant('(susssasa{sv}i)', [
                'Screenshot', 0, 'camera-photo-symbolic', summary, body, [], {}, 5000,
            ]),
            null, Gio.DBusCallFlags.NONE, -1, null,
            (c, r) => { try { c.call_finish(r); } catch (e) { /* no daemon: the log stands */ } }
        );
    } catch (e) { /* never let feedback break the tool */ }
}

// How long collect() waits for a capture to land: the Core renders it, then encodes
// the PNG on another thread, which on a slow machine with a 4K screen takes a few
// seconds.
const COLLECT_TICKS = 34; // of 150 ms, about 5 s

// Move the Core's private capture to ~/Pictures/Screenshots once it appears (the
// request is fire-and-forget; poll briefly — failure means no file, reason in the
// Core's log). `screen` is the target captured, for the failure notice, or null.
function collect(o, privatePath, screen) {
    // Seconds + a monotonic suffix: two captures in the same calendar second must
    // not overwrite each other.
    const stamp = GLib.DateTime.new_now_local().format('%Y-%m-%d-%H%M%S');
    const uniq = `${GLib.get_monotonic_time() % 1000000}`;
    const dest = GLib.build_filenamev([SAVE_DIR, `Screenshot-${stamp}-${uniq}.png`]);
    let tries = 0;
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 150, () => {
        tries += 1;
        if (GLib.file_test(privatePath, GLib.FileTest.EXISTS)) {
            try {
                GLib.mkdir_with_parents(SAVE_DIR, 0o755);
                Gio.File.new_for_path(privatePath).move(
                    Gio.File.new_for_path(dest),
                    Gio.FileCopyFlags.OVERWRITE,
                    null,
                    null
                );
                print(`the-shot: saved ${dest}`);
                copyToClipboard(dest);
            } catch (e) {
                logError(e, 'the-shot: could not move the capture');
            }
            if (o === open) hide();
            return GLib.SOURCE_REMOVE;
        }
        if (tries > COLLECT_TICKS) {
            // Should it land after all, it must not stay in the private dir.
            reapLater(privatePath);
            // Say so on screen, not only in a log nobody has open. Capture is
            // fire-and-forget — the control channel answers with where the file WILL
            // land, so a request that cannot be served (the named screen was unplugged
            // between choosing it and pressing Capture) can only be noticed here, by the
            // file never arriving. Closing silently leaves neither an image nor a reason.
            log('the-shot: capture never appeared (see the Core log)');
            notify(
                'Screenshot failed',
                screen
                    ? `Nothing was captured. Screen ${screen.number} (${screen.label}) may have been disconnected.`
                    : 'Nothing was captured. The Core log has the reason.'
            );
            if (o === open) hide();
            return GLib.SOURCE_REMOVE;
        }
        return GLib.SOURCE_CONTINUE;
    });
}

/**
 * The screens that can be captured, numbered as Settings numbers them.
 *
 * Read from the Core's own Outputs1.GetState, the same ungated read path the display
 * settings page uses. captureTargets leaves out disabled screens and mirrors, but
 * keeps every screen's Settings number.
 */
function loadScreens() {
    try {
        const proxy = Gio.DBusProxy.new_for_bus_sync(
            Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null,
            'org.theshell.Core', '/org/theshell/Outputs', 'org.theshell.Outputs1', null);
        const reply = proxy.call_sync('GetState', null, Gio.DBusCallFlags.NONE, 3000, null);
        targets = captureTargets(JSON.parse(reply.deep_unpack()[0]));
    } catch (e) {
        // No output list: one overlay where the Core puts it, captures of the screen
        // it lands on, which is what this tool did before it could name a screen.
        targets = [];
    }
}

// A live capture, with the UI out of the picture first: ghosted (still mapped,
// because unmapping would drop keyboard focus and the compositor denies clipboard
// writes from a non-focused client), and every overlay's empty frame painted
// (clearForLive) before the request goes out. collect() finishes the hide once the
// clipboard is set. `request(name)` builds the control line.
function capture(o, request, screen) {
    ghost();
    clearForLive(o, (clear) => {
        if (o !== open) {
            notifyDropped(o);
            return;
        }
        if (!clear) {
            notify('Screenshot failed', 'Nothing was captured. The screen did not redraw in time ' +
                'to leave the screenshot tool out of the picture.');
            hide();
            return;
        }
        const name = `shot-${GLib.get_monotonic_time()}`;
        controlRequest(request(name), (path, err) => {
            if (o !== open) {
                if (path) reapLater(path);
                notifyDropped(o);
                return;
            }
            if (err) {
                logError(new Error(err), 'the-shot: capture failed');
                notify('Screenshot failed', channel.ready
                    ? `Nothing was captured. The compositor answered: ${err}`
                    : 'Nothing was captured. The screenshot tool lost its connection to the ' +
                      'compositor. The next screenshot starts it again.');
                hide();
                return;
            }
            collect(o, path, screen);
        // Queued behind a freeze that is still landing: not sent at all if the tool
        // has closed by then.
        }, { wanted: () => o === open });
    });
}

/**
 * The tool closed while a capture of opening `o` was under way. The screen-change
 * handlers say when that was the reason (`closedBy`); any other close gets the
 * neutral text.
 */
function notifyDropped(o) {
    notify('Screenshot canceled', o.closedBy === 'screens'
        ? 'Nothing was captured. A screen was connected or disconnected during the capture.'
        : 'Nothing was captured. The screenshot tool closed before the capture finished.');
}

/** A screen came or went: close the tool, and let a capture under way say why. */
function closeForScreens() {
    if (!open) return;
    open.closedBy = 'screens';
    hide();
}

/**
 * Take every overlay out of the picture before a live capture. ghost() only makes
 * them transparent, and a fully transparent GTK window paints no new frame, so the
 * Core would draw each overlay's last frame (the dim, the badge, the frame, maybe the
 * pill) into the capture: only the overview's capture path leaves this namespace out
 * (overview.rs). Each overlay paints the empty look instead (emptyLook, not inert, so
 * the home overlay keeps the keyboard). cb(true) once every mapped overlay has painted
 * it twice, cb(false) if one has not in CLOSE_GIVE_UP_MS or the tool closed. An
 * overlay that is not mapped is on no screen, so it is in no picture either.
 */
function clearForLive(o, cb) {
    const waits = [];
    for (const s of o.screens) {
        emptyLook(s.ov, false);
        const clock = s.ov.win.get_mapped() ? s.ov.win.get_frame_clock() : null;
        if (clock) waits.push([s.ov, clock]);
    }
    let left = waits.length;
    let clear = true;
    o.clearing = [];
    if (!left) {
        GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
            o.clearing = null;
            cb(true);
            return GLib.SOURCE_REMOVE;
        });
        return;
    }
    for (const [ov, clock] of waits) {
        o.clearing.push(awaitTwoPaints(ov, clock, (how) => {
            if (how !== 'painted') clear = false;
            if (--left === 0) {
                o.clearing = null;
                cb(clear);
            }
        }));
    }
}

// How long Capture waits for a frozen frame that is still on its way before it
// captures that screen live: as long as the freeze itself would have waited.
const PENDING_WAIT_MS = 2000;

/** cb(true) once `path` exists, or cb(false) after `ms`. */
function whenLanded(path, ms, cb) {
    const deadline = GLib.get_monotonic_time() + ms * 1000;
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 50, () => {
        if (GLib.file_test(path, GLib.FileTest.EXISTS)) cb(true);
        else if (GLib.get_monotonic_time() >= deadline) cb(false);
        else return GLib.SOURCE_CONTINUE;
        return GLib.SOURCE_REMOVE;
    });
}

function captureNow(o) {
    if (!o || o !== open || !visible) return;
    if (mode === 'screen') {
        const screen = targets.find((t) => t.name === chosen) ?? null;
        const src = screenCapture(o.screens, chosen);
        if (src.freeze) {
            // The chosen screen's frozen frame IS the capture: collect it directly.
            const p = src.freeze.freezePath;
            src.freeze.freezePath = null; // collect() moves it; hide must not delete it
            ghost();
            collect(o, p, screen);
        } else if (src.pending) {
            // Its frame is on the way (Enter right after opening): wait for that one.
            // It was rendered while the overlays were transparent, and a new capture
            // would only queue behind the freezes. If it never lands (the Core could
            // not run that capture), capture the screen live instead of failing.
            const s = src.pending;
            const p = s.pendingPath;
            s.pendingPath = null;
            s.takenPath = p; // the freeze poll leaves this file alone
            ghost();
            whenLanded(p, PENDING_WAIT_MS, (landed) => {
                if (o !== open) {
                    reapLater(p);
                    notifyDropped(o);
                    return;
                }
                if (landed) {
                    collect(o, p, screen);
                    return;
                }
                reapLater(p);
                capture(o, (name) => `FULL ${s.connector} ${name}`, screen);
            });
        } else {
            // No frame of that screen (it never landed, or GTK had no monitor to put
            // an overlay on): a live capture, of that screen by name.
            capture(o, (name) => (src.live ? `FULL ${src.live} ${name}` : `FULL ${name}`), screen);
        }
    } else if (mode === 'window' && pickedWindow !== null) {
        const id = pickedWindow;
        capture(o, (name) => `WINDOW ${id} ${name}`, null);
    } else if (mode === 'region' && region) {
        const r = region;
        if (!(r.s.freezePath && cropFromFreeze(o, r))) {
            // Live AREA takes global layout coordinates: this screen's origin plus
            // the offset on it.
            const g = regionToGlobal(r.s.origin, r);
            capture(o, (name) => `AREA ${g.x} ${g.y} ${g.w} ${g.h} ${name}`, r.s.target);
        }
    }
}

/** Make `name` the screen Screen mode captures. The pointer only sets the default. */
function chooseScreen(name, byUser) {
    if (!name || !open) return;
    if (byUser) chosenByUser = true;
    else if (chosenByUser) return;
    chosen = name;
    refreshUi();
}

function onKey(keyval) {
    // A ghosted overlay still holds the keyboard mid-capture; a stray Enter must
    // not fire a second capture into the same flow.
    if (!open || !visible) return false;
    if (keyval === Gdk.KEY_Escape) {
        hide();
        return true;
    }
    if (keyval === Gdk.KEY_Return && pill?.snap.get_sensitive()) {
        captureNow(open);
        return true;
    }
    // 1 to 9, on the main row or the keypad, choose the screen with that number on
    // its badge.
    const n = numberKey(keyval, Gdk);
    if (mode === 'screen' && targets.length > 1 && n) {
        const t = targetByNumber(targets, n);
        if (t) {
            chooseScreen(t.name, true);
            return true;
        }
    }
    return false;
}

/**
 * Make sure `overlays` fits the screens of this opening: one per capturable screen
 * GTK has a monitor for, pinned to it, home first. The windows kept from the last
 * opening, and the dirty ones in `unflushed`, are used again for the same connector
 * and role, pinned to the monitor GTK has for it now (sortOverlays); only a screen
 * without one gets a new window. Leftovers whose screen is gone are destroyed if
 * clean; dirty ones wait in `unflushed` for the next close of the tool to paint their
 * empty frame elsewhere.
 */
function ensureOverlays() {
    let layered = false;
    try {
        layered = !!LayerShell && LayerShell.is_supported();
    } catch (e) {
        layered = false;
    }
    let plans = layered ? planOverlays(targets, gdkMonitors()) : [];
    // No monitor to pin an overlay to (GTK named none of them, the output list did
    // not load, or there is no layer-shell): one overlay where the Core puts it, the
    // primary, as before.
    if (!plans.length) plans = [{ target: homeTarget(targets), monitor: null, home: true }];
    // Layer-shell support does not change while the tool runs; this is for safety.
    if (overlaysLayered !== layered) destroyOverlays();
    overlaysLayered = layered;
    const { pairs, destroy, flush } = sortOverlays(plans, [...new Set([...overlays, ...unflushed])]);
    const placed = [];
    try {
        for (const [p, ov] of pairs) {
            if (!ov) {
                placed.push(makeOverlay(p.target, p.monitor, p.home, layered));
                continue;
            }
            unflushed.delete(ov);
            // A screen that came back has a new monitor object: pin the window to it.
            if (ov.monitor !== p.monitor) {
                if (layered) LayerShell.set_monitor(ov.win, p.monitor);
                ov.monitor = p.monitor;
            }
            placed.push(ov);
        }
    } catch (e) {
        // Every window stays where show()'s clean-up finds it: the ones placed, the
        // ones not placed yet and the leftovers. One that makeOverlay left half built
        // is in no list; destroyStrays finds it among the application's windows.
        overlays = [...new Set([...placed, ...pairs.map(([, ov]) => ov).filter(Boolean), ...destroy, ...flush])];
        throw e;
    }
    overlays = placed;
    for (const ov of destroy) destroyOverlay(ov);
    for (const ov of flush) unflushed.add(ov);
    pill = overlays.find((ov) => ov.home)?.pill ?? null;
}

/**
 * Destroy an overlay window, unless it is dirty: one destroyed while its last painted
 * frame shows a frozen frame keeps that texture for good. A dirty one is unmapped and
 * kept in `unflushed` instead.
 */
function destroyOverlay(ov) {
    overlays = overlays.filter((o) => o !== ov);
    if (pill === ov.pill) pill = null;
    if (ov.dirty) {
        ov.win.set_visible(false);
        unflushed.add(ov);
        return;
    }
    unflushed.delete(ov);
    ov.picture.set_paintable(null);
    ov.win.destroy();
}

function destroyOverlays() {
    for (const ov of [...overlays, ...unflushed]) destroyOverlay(ov);
}

/**
 * Destroy every window of the application that no list tracks: what a build that
 * threw left behind. Such a window is new, so it never showed a frozen frame.
 */
function destroyStrays() {
    const tracked = new Set([...overlays, ...unflushed].map((ov) => ov.win));
    for (const w of app.get_windows()) {
        if (!tracked.has(w)) w.destroy();
    }
}

/**
 * The overlay window for one screen: a fullscreen layer surface pinned to `monitor`,
 * which shows that screen's frozen frame, its number badge, and in Screen mode a
 * frame or a veil saying whether it is the chosen one. The home overlay also carries
 * the control pill. With no monitor (GTK named none of them, or the output list did
 * not load) the Core places it, on the primary. Kept across openings: its handlers
 * act on `ov.current`, the state the current opening gave it, and on nothing once
 * that opening is over.
 */
function makeOverlay(target, monitor, home, layered) {
    const ov = {
        connector: target?.name ?? null,
        monitor,
        home,
        current: null,
        closing: null,
        dirty: false, // showed a frozen frame not yet painted over (installFreeze)
        inert: false, // takes no input (setInert)
        passClicks: false, // ghosted for a capture: clicks go through (ghost)
        pill: null, // the control pill, on the home overlay
    };
    const win = new Gtk.ApplicationWindow({ application: app, title: 'Screenshot' });
    win.add_css_class('theshell-shot');
    if (layered) {
        LayerShell.init_for_window(win);
        // The overview's capture path leaves this namespace out of the picture
        // (overview.rs), so every overlay must carry it.
        LayerShell.set_namespace(win, 'theshell-shot');
        LayerShell.set_layer(win, LayerShell.Layer.OVERLAY);
        for (const e of ['TOP', 'BOTTOM', 'LEFT', 'RIGHT']) {
            LayerShell.set_anchor(win, LayerShell.Edge[e], true);
        }
        // Only the home overlay asks for the keyboard. The Core gives it to the
        // topmost EXCLUSIVE layer, the pointer's screen first, and picks again
        // whenever a layer maps (handlers.rs, refresh_layer_keyboard_focus). With
        // every overlay EXCLUSIVE, the keyboard would end up on whichever screen
        // the pointer was on when the last overlay mapped. EXCLUSIVE, not
        // ON_DEMAND, for the home overlay: this is a modal overlay (typing goes to
        // it, Esc closes it), and the compositor treats only exclusive layers as
        // modal owners of the keyboard. The others take NONE. Clicks still reach
        // them: a press goes to the surface under the pointer, whoever holds the
        // keyboard.
        LayerShell.set_keyboard_mode(
            win,
            home ? LayerShell.KeyboardMode.EXCLUSIVE : LayerShell.KeyboardMode.NONE
        );
        LayerShell.set_exclusive_zone(win, -1);
        if (monitor) LayerShell.set_monitor(win, monitor);
    }

    const root = new Gtk.Overlay();
    // Base layer: the frozen frame (hidden until it lands). COVER keeps it
    // pixel-aligned with the screen it replaces; input passes through.
    const picture = new Gtk.Picture({
        visible: false,
        can_target: false,
        content_fit: Gtk.ContentFit.COVER,
    });
    root.set_child(picture);
    // Screen mode with several screens: a veil over the screens not chosen.
    const veil = new Gtk.Box({ visible: false, can_target: false });
    veil.add_css_class('shot-veil');
    root.add_overlay(veil);
    // A Fixed so the region rectangle can be positioned freely. It also takes the
    // presses: choose this screen, or drag a region on it.
    const canvas = new Gtk.Fixed();
    root.add_overlay(canvas);
    const rubber = new Gtk.Box({ visible: false });
    rubber.add_css_class('shot-region');
    canvas.put(rubber, 0, 0);
    // Screen mode with several screens: an accent frame around the chosen one.
    const frame = new Gtk.Box({ visible: false, can_target: false });
    frame.add_css_class('shot-chosen');
    root.add_overlay(frame);
    // The screen's number, as Settings → Displays shows it. It is part of the
    // overlay, which is transparent when a freeze renders and has painted an empty
    // frame before any live capture (clearForLive), so it is never in a picture.
    const badge = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 2,
        halign: Gtk.Align.CENTER,
        valign: Gtk.Align.CENTER,
        visible: false,
        can_target: false,
    });
    badge.add_css_class('identify-badge');
    const badgeNumber = new Gtk.Label({ label: '' });
    badgeNumber.add_css_class('identify-number');
    badge.append(badgeNumber);
    const badgeName = new Gtk.Label({ label: '' });
    badgeName.add_css_class('identify-name');
    badge.append(badgeName);
    root.add_overlay(badge);
    if (home) {
        ov.pill = buildPill();
        root.add_overlay(ov.pill.box);
    }
    win.set_child(root);
    // GTK may set the input region again when it lays the window out; a closing or
    // ghosted overlay's stays empty.
    win.connect('realize', () => {
        const surface = win.get_surface();
        surface?.connect_after('layout', () => {
            if (ov.inert || ov.passClicks) surface.set_input_region(new Cairo.Region());
        });
    });
    Object.assign(ov, { win, root, picture, veil, canvas, rubber, frame, badge, badgeNumber, badgeName });

    // The state of the current opening for this screen, or null.
    const current = () => {
        const s = ov.current;
        return s && s.opening === open && visible ? s : null;
    };

    // Screen mode: a press anywhere on this screen chooses it. Region mode: a drag
    // draws the region here, clamped to this screen.
    const drag = new Gtk.GestureDrag();
    let sx = 0;
    let sy = 0;
    const rectFor = (dx, dy) =>
        dragRect(sx, sy, dx, dy, canvas.get_width(), canvas.get_height());
    drag.connect('drag-begin', (_g, x, y) => {
        const s = current();
        if (!s) return;
        if (mode === 'screen') {
            chooseScreen(s.connector, true);
            return;
        }
        if (mode !== 'region') return;
        sx = x;
        sy = y;
        region = null;
        dragS = s;
        refreshUi();
        canvas.move(rubber, x, y);
        rubber.set_size_request(1, 1);
        rubber.set_visible(true);
    });
    drag.connect('drag-update', (_g, dx, dy) => {
        const s = ov.current;
        if (!s || s.opening !== open || mode !== 'region' || dragS !== s) return;
        const r = rectFor(dx, dy);
        canvas.move(rubber, r.x, r.y);
        rubber.set_size_request(Math.max(1, r.w), Math.max(1, r.h));
    });
    drag.connect('drag-end', (_g, dx, dy) => {
        const s = ov.current;
        if (!s || s.opening !== open || mode !== 'region' || dragS !== s) return;
        dragS = null;
        const r = rectFor(dx, dy);
        region = r.w < 4 || r.h < 4 ? null : { s, ...r };
        refreshUi();
    });
    canvas.add_controller(drag);

    // The first screen the pointer turns up on is the default choice, until the
    // user picks one. Only the first: moving over to the pill on another screen
    // must not change it.
    const motion = new Gtk.EventControllerMotion();
    motion.connect('enter', () => {
        const s = current();
        if (!s || open.pointerSeen) return;
        open.pointerSeen = true;
        chooseScreen(s.connector, false);
    });
    win.add_controller(motion);

    const keys = new Gtk.EventControllerKey();
    keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
    keys.connect('key-pressed', (_c, keyval) => onKey(keyval));
    win.add_controller(keys);
    // A capture under way finishes, as with Escape and activation (onKey, activate):
    // it closes the tool itself once it has landed or given up. A layer surface gets
    // no close-request when the compositor closes it (gtk4-layer-shell 1.3 forwards
    // that only with set_respect_close, and the screen change that causes it closes
    // the tool anyway), so this is mostly the ordinary window used without
    // layer-shell, closed by the user.
    win.connect('close-request', () => {
        if (!(open && !visible)) hide();
        return true;
    });

    if (layered && !ov.connector) {
        // Without a name from the output list, the surface says which screen it
        // landed on once it maps (screenState).
        win.connect('realize', () => {
            win.get_surface()?.connect('enter-monitor', (_surface, mon) => {
                const s = ov.current;
                if (!s || s.opening !== open) return;
                learnMonitor(s, mon);
                refreshUi();
            });
        });
    }
    return ov;
}

/** The control pill, for the home overlay: its widgets, the box first. */
function buildPill() {
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 10,
        halign: Gtk.Align.CENTER,
        valign: Gtk.Align.END,
        margin_bottom: 48,
    });
    box.add_css_class('shot-pill');

    const header = new Gtk.CenterBox();
    const modes = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER });
    header.set_center_widget(modes);
    const closeBtn = new Gtk.Button({ icon_name: 'window-close-symbolic', valign: Gtk.Align.START });
    closeBtn.add_css_class('shot-close');
    closeBtn.set_tooltip_text('Close (Esc)');
    closeBtn.update_property([Gtk.AccessibleProperty.LABEL], ['Close']);
    closeBtn.connect('clicked', () => hide());
    header.set_end_widget(closeBtn);
    box.append(header);
    const windowRow = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER });
    box.append(windowRow);
    const hint = new Gtk.Label({ label: '' });
    hint.add_css_class('shot-hint');
    box.append(hint);

    const actions = new Gtk.Box({ spacing: 8, halign: Gtk.Align.CENTER });
    box.append(actions);
    const cursorToggle = new Gtk.ToggleButton({
        icon_name: 'input-mouse-symbolic',
        sensitive: false,
    });
    cursorToggle.add_css_class('shot-icon');
    cursorToggle.set_tooltip_text(
        'Show the cursor. Arrives with the TTY cursor plane; the nested compositor never draws it'
    );
    cursorToggle.update_property([Gtk.AccessibleProperty.LABEL], ['Show cursor']);
    actions.append(cursorToggle);
    // The GNOME shutter: an unlabeled white circle — the affordance IS the shape.
    const snap = new Gtk.Button();
    snap.add_css_class('shot-shutter');
    snap.set_tooltip_text('Capture (Enter)');
    snap.update_property([Gtk.AccessibleProperty.LABEL], ['Capture']);
    snap.connect('clicked', () => captureNow(open));
    actions.append(snap);
    const videoBtn = new Gtk.Button({ icon_name: 'media-record-symbolic', sensitive: false });
    videoBtn.add_css_class('shot-icon');
    videoBtn.set_tooltip_text('Recording lands with wlr-screencopy (a real capture stream)');
    videoBtn.update_property([Gtk.AccessibleProperty.LABEL], ['Record']);
    actions.append(videoBtn);

    return { box, modes, windowRow, hint, snap };
}

/** Bring the pill and every overlay in line with the current opening. */
function refreshUi() {
    const o = open;
    if (!o || !pill) return;
    const { modes, windowRow, hint, snap } = pill;
    // A pick from a previous open (or a since-closed / off-workspace window)
    // must not silently arm Capture: the Core rejects stashed ids, so a
    // stale pick would click through to nothing.
    if (
        pickedWindow !== null &&
        !windowsList.some((w) => w.id === pickedWindow && w.workspace === activeWs)
    ) {
        pickedWindow = null;
    }
    for (let c = modes.get_first_child(); c; c = modes.get_first_child()) modes.remove(c);
    for (const [label, icon, m] of [
        ['Screen', 'video-display-symbolic', 'screen'],
        ['Window', 'focus-windows-symbolic', 'window'],
        ['Region', 'edit-select-all-symbolic', 'region'],
    ]) {
        const b = new Gtk.Button();
        const hb = new Gtk.Box({ spacing: 6 });
        hb.append(new Gtk.Image({ icon_name: icon, pixel_size: 14 }));
        hb.append(new Gtk.Label({ label }));
        b.set_child(hb);
        if (mode === m) b.add_css_class('suggested-action');
        b.connect('clicked', () => {
            mode = m;
            region = null;
            dragS = null;
            refreshUi();
        });
        modes.append(b);
    }
    for (let c = windowRow.get_first_child(); c; c = windowRow.get_first_child())
        windowRow.remove(c);
    const several = targets.length > 1;
    if (mode === 'screen' && several) {
        // A screen picker only when there is a choice to make. On one monitor the
        // row would be a single button that changes nothing. The number comes
        // first: it is what the badge on each screen shows.
        for (const t of targets) {
            const b = new Gtk.Button();
            const hb = new Gtk.Box({ spacing: 8 });
            const num = new Gtk.Label({ label: `${t.number}` });
            num.add_css_class('shot-screen-number');
            hb.append(num);
            hb.append(new Gtk.Label({
                label: t.label,
                ellipsize: Pango.EllipsizeMode.END,
                max_width_chars: 24,
            }));
            b.set_child(hb);
            b.set_tooltip_text(`${t.name}${t.primary ? ' (primary)' : ''}`);
            b.update_property([Gtk.AccessibleProperty.LABEL], [`Screen ${t.number}, ${t.label}`]);
            if (chosen === t.name) b.add_css_class('suggested-action');
            b.connect('clicked', () => chooseScreen(t.name, true));
            windowRow.append(b);
        }
    }
    if (mode === 'window') {
        // Only active-workspace windows are on screen to capture (the Core
        // rejects stashed ids — no file would appear).
        const here = windowsList.filter((w) => w.workspace === activeWs);
        if (!here.length) windowRow.append(new Gtk.Label({ label: 'No windows' }));
        for (const w of here.slice(0, 6)) {
            const b = new Gtk.Button({ label: w.title.slice(0, 22) });
            if (pickedWindow === w.id) b.add_css_class('suggested-action');
            b.connect('clicked', () => {
                pickedWindow = w.id;
                refreshUi();
            });
            windowRow.append(b);
        }
    }
    const chosenTarget = targets.find((t) => t.name === chosen);
    hint.set_label(
        mode === 'region'
            ? region
                ? `Region: ${region.w}×${region.h}`
                : 'Drag on any screen to select a region'
            : mode === 'window'
              ? 'Pick a window (active workspace only), then Capture'
              : several && chosenTarget
                ? `Captures screen ${chosenTarget.number}. Click a screen to choose another.`
                : 'Captures the whole screen'
    );
    snap.set_sensitive(
        mode === 'screen' ||
            (mode === 'window' && pickedWindow !== null) ||
            (mode === 'region' && region !== null)
    );
    // The overlays. Badges, frame and veil only in Screen mode and only with a
    // choice to make: in Region and Window mode they would cover what is being
    // selected.
    const marks = mode === 'screen' && several;
    for (const s of o.screens) {
        const ov = s.ov;
        const isChosen = s.connector !== null && s.connector === chosen;
        ov.badge.set_visible(marks && s.target !== null);
        if (isChosen) ov.badge.add_css_class('shot-badge-chosen');
        else ov.badge.remove_css_class('shot-badge-chosen');
        ov.frame.set_visible(marks && isChosen);
        ov.veil.set_visible(marks && !isChosen);
        // The rubber band shows only where the region is or is being drawn, so
        // no uncapturable selection lingers on another screen.
        ov.rubber.set_visible(dragS === s || region?.s === s);
    }
}

app.connect('activate', () => {
    if (started) {
        // A resident instance that came up without a control channel (e.g. a manual
        // launch before the Core) can't capture; retry now in case the environment is
        // present on this activation.
        if (!channel.ready) channel.open();
        // Ghosted: a capture is landing and closes the tool itself when it has.
        if (open && !visible) return;
        // Still unmapping after a close: this toggle decides whether it opens again
        // once that is done.
        if (!open && closing) {
            reopenWanted = !reopenWanted;
            return;
        }
        if (open) hide();
        else show();
        return;
    }
    started = true;
    app.hold();

    if (!channel.open()) {
        // No control fd means the Core didn't spawn us (a stray manual launch), so we
        // can't capture. The window picker / UI still shows; captures just report the
        // missing channel.
        log('the-shot: THESHELL_CONTROL_FD unset, so captures are unavailable.');
    }
    workspaces = WorkspacesProxy(Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Workspaces');
    // A screen that comes or goes while the tool is open would leave an overlay on a
    // screen that is gone (perhaps the one with the pill and the keyboard) or a screen
    // without one. Close: the next opening reads the screens again.
    Gdk.Display.get_default()?.get_monitors()?.connect('items-changed', () => closeForScreens());
    Gio.DBus.session.signal_subscribe('org.theshell.Core', 'org.theshell.Outputs1', 'Changed',
        '/org/theshell/Outputs', null, Gio.DBusSignalFlags.NONE, () => closeForScreens());

    const css = new Gtk.CssProvider();
    css.load_from_string(`
        window.theshell-shot { background: rgba(10, 12, 16, 0.45); }
        /* The empty frame an overlay paints before it unmaps (closeOverlay). */
        window.theshell-shot.shot-closing { background: none; box-shadow: none; }
        .shot-pill { background: rgba(28, 28, 34, 0.97); border-radius: 18px; padding: 14px 16px;
                     border: 1px solid rgba(255, 255, 255, 0.09);
                     box-shadow: 0 8px 28px rgba(0, 0, 0, 0.45); }
        .shot-pill label { color: #eceaf0; }
        /* The tool's buttons were stock GTK (light grey on the dark pill —
         * unreadable). Same dark pill-button language as the shell popovers:
         * capsule shapes, real contrast, accent on the chosen mode/action,
         * and disabled states that read as disabled rather than broken. */
        .shot-pill button { background: alpha(currentColor, 0.1); color: #eceaf0; border: none;
                            box-shadow: none; border-radius: 99px; padding: 6px 14px;
                            min-height: 0; text-shadow: none; }
        .shot-pill button:hover { background: alpha(currentColor, 0.18); }
        .shot-pill button:checked, .shot-pill button.suggested-action { background: #3584e4; color: #ffffff; }
        .shot-pill button.suggested-action:hover { background: #4a90e8; }
        .shot-pill button:disabled { background: alpha(#eceaf0, 0.04); color: alpha(#eceaf0, 0.35); }
        /* GNOME-style shutter: a plain white circle in a soft ring. */
        .shot-pill button.shot-shutter { min-width: 40px; min-height: 40px; padding: 0;
                       background: #ffffff; border-radius: 99px;
                       box-shadow: 0 0 0 3px rgba(255, 255, 255, 0.30); margin: 2px 10px; }
        .shot-pill button.shot-shutter:hover { background: #e8e8ea; }
        .shot-pill button.shot-shutter:disabled { background: alpha(#ffffff, 0.25);
                       box-shadow: 0 0 0 3px rgba(255, 255, 255, 0.12); }
        /* Small round icon buttons (close, cursor, record). */
        .shot-pill button.shot-icon { min-width: 28px; min-height: 28px; padding: 5px;
                       background: alpha(currentColor, 0.08); }
        .shot-pill button.shot-icon:hover { background: alpha(currentColor, 0.16); }
        .shot-pill button.shot-close { background: transparent; padding: 4px; margin: 0; }
        .shot-pill button.shot-close:hover { background: alpha(currentColor, 0.14); }
        .shot-pill .shot-screen-number { font-weight: 800; font-feature-settings: "tnum"; }
        .shot-hint { color: rgba(230, 230, 234, 0.7); font-size: 12px; }
        .shot-region { border: 2px solid rgba(80, 110, 255, 0.95);
                       background: rgba(80, 110, 255, 0.15); }
        /* Screen mode on several screens: the chosen one is framed in the accent,
         * the others sit under a veil. */
        .shot-chosen { border: 4px solid #3584e4; }
        .shot-veil { background-color: rgba(0, 0, 0, 0.45); }
        /* The number badges, drawn like the identify badges in Settings → Displays
         * (identify-* in the-settings/style.css), with the chosen screen's in the
         * accent. */
        .identify-badge { background-color: rgba(0, 0, 0, 0.82); color: #ffffff;
                          border-radius: 28px; padding: 26px 40px;
                          border: 2px solid alpha(#ffffff, 0.16); }
        .identify-badge.shot-badge-chosen { background-color: rgba(53, 132, 228, 0.92);
                          border-color: alpha(#ffffff, 0.32); }
        .identify-number { font-size: 5.5em; font-weight: 800; font-feature-settings: "tnum";
                           line-height: 1.0; }
        .identify-name { font-size: 1.05em; font-weight: 600; opacity: 0.78; padding-top: 6px; }
    `);
    const display = Gdk.Display.get_default();
    if (display) {
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib });

    if (!ARGV.includes('--start-hidden')) show();
});

app.run([system.programInvocationName]);
