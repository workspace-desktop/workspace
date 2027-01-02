#!/usr/bin/env -S gjs -m
//
// workspace-shot: the shell's screenshot UI, GNOME-style.
//
// One overlay per screen and a small control pill on the primary: capture a whole
// SCREEN (click a screen to choose it), a WINDOW (picked from the live Windows1
// list), or a REGION (drag a rectangle on any screen). Photos land in the
// screenshots folder (config.json `screenshots`, default ~/Pictures/Screenshots)
// with timestamped names, and on the clipboard. The pointer toggle (P) puts the
// mouse pointer in the picture where it was when the tool opened; it is remembered
// between runs and off by default. The record toggle (V) makes the shutter start a
// screen recording of the same selection instead: the Core streams frames to
// run-recorder.sh, which encodes them into ~/Videos/Screencasts/. In video mode a
// sound button (A) next to the record toggle picks no audio, desktop audio, or
// desktop audio and microphone (audio.js); the pick is remembered, and no audio is
// the default. A small stop
// button stays on screen while it records; it or the screenshot key ends it. The
// Core runs that stop button as a process of its own (rec-indicator.js), and this
// one exits while it records.
//
// Capture flow: the Core renders offscreen into its PRIVATE screenshot dir and
// answers with the path the file will have. workspace-shot polls for the file, copies
// it into the screenshots folder (save.js) and deletes it. While the Core renders,
// the overlays are fully transparent, so the tool is never in its own picture.
//
// Process model: unique GApplication (org.workspacedesktop.Shot). The first spawn shows,
// later spawns (PrintScreen in the Core, the system-control camera button) activate
// the resident instance: that opens the tool, or takes the shot while it is open.
// While a recording runs, the Core stops it instead of starting this tool.

import Gtk from 'gi://Gtk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import GObject from 'gi://GObject';
import Graphene from 'gi://Graphene';
import Gsk from 'gi://Gsk';
import Pango from 'gi://Pango';
import Cairo from 'cairo';
import { installUserTheme } from '../workspace-theme/theme.js';
import { rememberFiles } from '../workspace-theme/recent.js';
import { captureNotice, readShotOptions, saveInto, saveTarget } from './save.js';
import { ControlChannel, ControlQueue, awaitCapture, captureName, reapLater, reaping } from './control.js';
import { INDICATOR_CSS, buildIndicator, recClock, watchRecording } from './indicator.js';
import {
    AUDIO_CHOICES,
    AUDIO_UNCHECKED,
    audioChoice,
    audioFlag,
    cleanAudio,
    effectiveAudio,
    encoderFlag,
    parseAudioProbe,
} from './audio.js';
import {
    captureTargets,
    desktopBox,
    dragRect,
    droppedNotice,
    homeTarget,
    numberKey,
    planOverlays,
    regionParts,
    regionToGlobal,
    regionToPixels,
    screenCapture,
    shiftRegion,
    sortOverlays,
    targetByNumber,
} from './screens.js';
import {
    bigEnough,
    defaultRegion,
    defaultWindow,
    dragRegion,
    fitRegion,
    grabCursor,
    handlePoints,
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
    tooSmallToRecord,
    windowAt,
    windowsOnScreen,
} from './selection.js';
import { stitch } from './stitch.js';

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
<node><interface name="org.workspacedesktop.Workspaces1">
  <property name="ActiveWorkspace" type="u" access="read"/>
</interface></node>`);

const app = new Gtk.Application({ application_id: 'org.workspacedesktop.Shot' });

// What the tool remembers between runs: the last region (GNOME keeps it too) and,
// later, the pointer setting. A small JSON file in the user's state dir;
// WORKSPACE_SHOT_STATE overrides the path (tests).
const STATE_PATH = GLib.getenv('WORKSPACE_SHOT_STATE') ||
    GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'shot.json']);
let settings = { pointer: false, audio: 'none', region: null, regions: {} };

function loadSettings() {
    try {
        const [ok, bytes] = GLib.file_get_contents(STATE_PATH);
        settings = parseSettings(ok ? new TextDecoder().decode(bytes) : '');
    } catch (e) {
        settings = parseSettings('');
    }
}

function saveSettings() {
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(STATE_PATH), 0o700);
        GLib.file_set_contents(STATE_PATH, JSON.stringify(settings));
    } catch (e) {
        logError(e, 'workspace-shot: could not save its settings');
    }
}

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
// { s, x, y, w, h } in the coordinates of screen `s`, the one with most of it. The
// rest can be on other screens: x and y can be negative, and it can end past `s`.
let region = null;
let dragS = null; // the screen state a region drag is running on
// What the running region drag does: { grab, base, from }. `grab` is a handle or side
// ('nw', 'n', 'ne', 'e', 'se', 's', 'sw', 'w'), 'move', or null for a new selection;
// `base` is the selection the drag started from, which a click without a drag gives
// back, and `from` the same in the coordinates of the drag's screen (selection.js).
let regionDrag = null;
let videoMode = false; // the shutter records instead of taking a screenshot
// Whether a recording runs: from the Core's OK until REC_STATE says idle.
let recording = false;
let recordingWatch = null; // the REC_STATE poll while recording (watchRecording)
let indicator = null; // { win, time }: the stop control, see showIndicator
// The recorder's encoder check (run-recorder.sh --probe), once per process:
// { state: 'unknown' | 'probing' | 'ok' | 'none', detail, min }. `min` is the smallest
// picture in pixels that any working encoder takes (--probe-min).
const recorderProbe = { state: 'unknown', detail: '', min: parseMinimum('') };
// Which sound choices can work (run-recorder.sh --probe-audio), checked when video
// mode is active for an opening, since a microphone can come and go: choice id ->
// null or the reason it cannot. Until the check answers, every choice is offered;
// the recorder checks again.
let audioAvail = AUDIO_UNCHECKED;
// Every sound menu still parented to a button, to unparent before its window goes.
const audioMenus = new Set();
let audioProbeGen = 0;
let audioProbedOpening = null;
const HERE = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
let pickedWindow = null;
let windowsList = []; // the windows on screen, the topmost first (windowsOnScreen)
let hoverWindow = null; // the window under the pointer in Window mode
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

// FREEZE-AT-OPEN: the moment the tool opens, every screen is captured, and the
// frame becomes its overlay's background as soon as it lands. The Core leaves this
// tool's overlays out of the captures it asks for (take_screenshot_on), so they do
// not wait for that: all of them show at once (revealAll). The screens the user
// reacted to are the screens they shoot, even if reality moves on (user report:
// "freeze immediately so you don't miss something"). Screen and region captures
// serve from the frozen frames. Window capture stays live (it re-renders the chosen
// window on demand).

// Freezes handed to the control queue at once. The queue sends one capture at a
// time, each after the last has landed (control.js), so this only keeps a Capture
// asked for meanwhile from queueing behind every screen's freeze.
const MAX_PENDING_FREEZES = 2;

function dropFile(path) {
    try {
        Gio.File.new_for_path(path).delete(null);
    } catch (e) { /* not there yet / already gone */ }
}

/** Delete a screen's frozen frames, except `keep` (the one a capture took). */
function dropFrozen(s, keep = null) {
    for (const p of [s.freezePath, s.freezePointerPath]) {
        if (p && p !== keep) dropFile(p);
    }
    s.freezePath = null;
    s.freezePointerPath = null;
}

/** The screen stops waiting for its frozen frame and shows the live screen, dimmed. */
function showLive(s) {
    s.state = 'live';
}

/**
 * The Core's twin of a capture with the pointer drawn in (`+pointer-also`, see
 * pointer_path in workspace-core's screenshot.rs).
 */
function pointerPathFor(path) {
    return path.replace(/\.png$/, '') + '-pointer.png';
}

/** The frozen frame of `s` the pointer toggle asks for. */
function frozenFile(s) {
    return settings.pointer && s.freezePointerPath ? s.freezePointerPath : s.freezePath;
}

/** The pointer flag for a live capture request. */
function pointerFlag() {
    return settings.pointer ? '+pointer ' : '';
}

function installFreeze(s, path) {
    s.freezePath = path;
    // The Core writes the copy with the pointer before the plain frame, so it is
    // there by now if it was made at all (only on the pointer's screen).
    const withPointer = pointerPathFor(path);
    s.freezePointerPath = GLib.file_test(withPointer, GLib.FileTest.EXISTS) ? withPointer : null;
    s.state = 'frozen';
    // From now on the window may paint this frame, and until a close has painted an
    // empty one over it, the window must not be destroyed (closeOverlay).
    s.ov.dirty = true;
    try {
        s.ov.picture.set_filename(frozenFile(s));
        s.ov.picture.set_visible(true);
    } catch (e) {
        logError(e, 'workspace-shot: could not display the frozen frame');
    }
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
    const name = captureName('freeze');
    // Always with the pointer copy: the toggle can change while the tool is open.
    controlRequest(`FULL +pointer-also ${s.connector} ${name}`, (path, err) => {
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
                if (s.takenPath !== path) {
                    reapLater(path);
                    reapLater(pointerPathFor(path));
                }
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
                reapLater(pointerPathFor(path));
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
        const pb = GdkPixbuf.Pixbuf.new_from_file(frozenFile(s));
        const c = regionToPixels(
            r,
            { w: s.ov.win.get_width(), h: s.ov.win.get_height() },
            { w: pb.get_width(), h: pb.get_height() }
        );
        const out = GLib.build_filenamev([
            GLib.path_get_dirname(s.freezePath),
            `${captureName('area')}.png`,
        ]);
        pb.new_subpixbuf(c.x, c.y, c.w, c.h).savev(out, 'png', [], []);
        // The crop is saved: the big full-frame source must not linger in the
        // private dir (one per region shot adds up; Sol review).
        dropFrozen(s);
        ghost();
        collect(o, out, s.target);
        return true;
    } catch (e) {
        logError(e, 'workspace-shot: frozen-region crop failed; falling back to live capture');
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
        freezePointerPath: null, // the same frame with the pointer, on the pointer's screen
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

// Release resident GTK and GL memory once the screenshot tool stays closed for
// a full minute and no longer owns the Wayland clipboard selection. Back-to-back
// captures within the window stay instant, and copied screenshots remain
// pasteable until another app claims the clipboard.
const IDLE_EXIT_MS = 60_000;
let idleExitId = 0;
let clipboardWatched = false;

function ownsClipboard() {
    return Gdk.Display.get_default()?.get_clipboard()?.is_local() === true;
}

function ensureClipboardWatch() {
    if (clipboardWatched) return;
    const clipboard = Gdk.Display.get_default()?.get_clipboard();
    if (!clipboard) return;
    clipboardWatched = true;
    clipboard.connect('changed', () => {
        if (ownsClipboard()) {
            cancelIdleExit();
        } else if (!idleExitId && !open && !closing && !reopenWanted && !recording) {
            // Without a channel the closed tool cannot capture again, and the next
            // PrintScreen only activates this instance, so end it as hide() does.
            if (channel.ready) scheduleIdleExit();
            else quitSoon();
        }
    });
}

function cancelIdleExit() {
    if (idleExitId) {
        GLib.source_remove(idleExitId);
        idleExitId = 0;
    }
}

function scheduleIdleExit() {
    ensureClipboardWatch();
    cancelIdleExit();
    if (open || closing || reopenWanted || recording || ownsClipboard()) return;
    if (!channel.ready) {
        quitSoon(); // it can do nothing more (see there)
        return;
    }
    idleExitId = GLib.timeout_add(GLib.PRIORITY_DEFAULT, IDLE_EXIT_MS, () => {
        idleExitId = 0;
        if (open || closing || reopenWanted || recording) return GLib.SOURCE_REMOVE;
        // A channel that went down while the timer ran stays down, so end now as
        // hide() does through quitSoon(). A live channel waits while this process
        // owns the clipboard.
        if (channel.ready && ownsClipboard()) return GLib.SOURCE_REMOVE;
        try {
            Gio.DBus.session.flush_sync(null);
        } catch (e) { /* best-effort */ }
        app.quit();
        return GLib.SOURCE_REMOVE;
    });
}

function show() {
    if (open || !started) return;
    cancelIdleExit();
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
        logError(e, 'workspace-shot: could not build the overlays');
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
    hoverWindow = null;
    refreshWindows(() => {
        if (o === open) refreshUi();
    });
    probeRecorder();
    if (videoMode) probeAudio();
    refreshUi();
    // Transparent until every screen's overlay is there, so they all show together
    // instead of one after the other.
    for (const ov of overlays) {
        ov.win.set_opacity(0);
        ov.win.present();
    }
    revealAll(o);
    startFreezes(o);
}

/** How long the overlays that are ready wait for one that is not. */
const REVEAL_MS = 250;

/** Show every overlay at once, when the last one has its size. */
function revealAll(o) {
    const until = GLib.get_monotonic_time() + REVEAL_MS * 1000;
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 5, () => {
        if (o !== open || !visible) return GLib.SOURCE_REMOVE;
        const ready = o.screens.every((s) => s.ov.win.get_mapped() && s.ov.canvas.get_width() > 0);
        if (!ready && GLib.get_monotonic_time() < until) return GLib.SOURCE_CONTINUE;
        for (const s of o.screens) s.ov.win.set_opacity(1);
        return GLib.SOURCE_REMOVE;
    });
}

function hide() {
    const o = open;
    if (!o) return;
    open = null;
    visible = false;
    pill?.audio.menu.popdown();
    flushRegion();
    region = null;
    dragS = null;
    regionDrag = null;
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
    for (const s of o.screens) dropFrozen(s);
    // A crop's pixbuf is a JS-owned object and lives until the next garbage
    // collection, which an idle resident process may not run for a long time.
    GLib.idle_add(GLib.PRIORITY_LOW, () => {
        system.gc();
        return GLib.SOURCE_REMOVE;
    });
    if (!channel.ready) quitSoon();
    else scheduleIdleExit();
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
        if (open || recording) return GLib.SOURCE_REMOVE;
        // Pictures nobody wants can still be on their way (reapLater, at most 5 s).
        if (reaping()) return GLib.SOURCE_CONTINUE;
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
        if (closing === 0) {
            if (reopenWanted) {
                reopenWanted = false;
                show();
            } else if (!open) {
                scheduleIdleExit();
            }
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
    showRubber(ov, false);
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
    // Which window is on top comes over the private channel, where everything else
    // about them comes from Windows1. Both answers, in any order, then done().
    let windows = null;
    let stack = channel.ready ? undefined : null;
    const settle = () => {
        if (!windows || stack === undefined) return;
        windowsList = windowsOnScreen(windows, activeWs, stack);
        done();
    };
    if (channel.ready) {
        controlRequest('WINDOWS', (reply) => {
            const words = `${reply ?? ''}`.split(' ');
            stack = words[0] === 'windows' ? words.slice(1).map(Number) : null;
            settle();
        }, { landing: false });
    }
    Gio.DBus.session.call(
        'org.workspacedesktop.Core',
        '/org/workspacedesktop/Windows',
        'org.freedesktop.DBus.Properties',
        'Get',
        new GLib.Variant('(ss)', ['org.workspacedesktop.Windows1', 'Windows']),
        null,
        Gio.DBusCallFlags.NONE,
        -1,
        null,
        (conn, res) => {
            try {
                const [value] = conn.call_finish(res).deepUnpack();
                windows = value.deepUnpack().map((entry) => {
                    const get = (k) => (entry[k] !== undefined ? entry[k].deepUnpack() : undefined);
                    const [x, y, w, h] = get('geometry') ?? [];
                    return {
                        id: get('id'),
                        title: get('title') || get('app_id') || `window ${get('id')}`,
                        workspace: get('workspace'),
                        focused: get('focused') === true,
                        minimized: (get('states') ?? []).includes('minimized'),
                        rect: w > 0 && h > 0 ? { x, y, w, h } : null,
                    };
                });
            } catch (e) {
                windows = [];
            }
            settle();
        }
    );
}

// Put the capture on the clipboard. Best-effort: a clipboard hiccup only logs.
// Returns whether the clipboard took it. The resident process keeps the
// selection alive after the window hides.
function copyToClipboard(path) {
    try {
        // Raw PNG bytes with an explicit mime type: a GValue provider only
        // advertises its GType, which crosses process boundaries as nothing.
        const [, data] = GLib.file_get_contents(path);
        const clipboard = Gdk.Display.get_default()?.get_clipboard();
        if (!clipboard) return false;
        const ok = clipboard.set_content(
            Gdk.ContentProvider.new_for_bytes('image/png', GLib.Bytes.new(data))
        );
        if (ok) {
            ensureClipboardWatch();
            cancelIdleExit();
        } else {
            log('workspace-shot: could not claim the clipboard (set_content returned false)');
        }
        return ok;
    } catch (e) {
        logError(e, 'workspace-shot: could not copy to the clipboard');
        return false;
    }
}

// Saved files by the id of the notification that announced them, so a click on
// the notification opens the file. An id leaves the map when its notification
// closes, and the whole map goes when the notification daemon changes owner (a
// restarted daemon counts ids from 1 again), so a reused id never opens an old
// file. At most a few: older notices have scrolled out of view. The path comes
// from this map, never from the signal.
const openOnClick = new Map();
const MAX_CLICKABLE = 8;
let clickWatch = false;

function watchNotificationClicks() {
    if (clickWatch) return;
    clickWatch = true;
    const bus = Gio.DBus.session;
    const fdo = 'org.freedesktop.Notifications';
    const on = (signal, cb) => {
        try {
            // Only the owner of org.freedesktop.Notifications can send these
            // (GDBus matches the sender against the name's current owner).
            bus.signal_subscribe(fdo, fdo, signal, '/org/freedesktop/Notifications', null,
                Gio.DBusSignalFlags.NONE, (_c, _s, _p, _i, _sig, params) => cb(params.deep_unpack()));
        } catch (e) {
            logError(e, `workspace-shot: cannot watch ${signal}`);
        }
    };
    on('ActionInvoked', ([id, key]) => {
        const file = openOnClick.get(id);
        if (key === 'default' && file) openSaved(file);
    });
    on('NotificationClosed', ([id]) => openOnClick.delete(id));
    try {
        bus.signal_subscribe('org.freedesktop.DBus', 'org.freedesktop.DBus', 'NameOwnerChanged',
            '/org/freedesktop/DBus', fdo, Gio.DBusSignalFlags.NONE, () => openOnClick.clear());
    } catch (e) {
        logError(e, 'workspace-shot: cannot watch the notification daemon');
    }
}

// Open a saved screenshot with the default image viewer. apps.js starts it in the
// app slice without this process's layer-shell preload; it is imported on the
// first click only, so the resident tool does not carry the launcher code.
function openSaved(file) {
    if (!GLib.file_test(file, GLib.FileTest.IS_REGULAR)) return;
    import('../workspace-launcher/apps.js')
        .then(({ openUriOnCore }) => openUriOnCore(Gio.File.new_for_path(file).get_uri(), { contentType: 'image/png' }))
        .catch((e) => logError(e, 'workspace-shot: could not open the screenshot'));
}

/**
 * A desktop notification, so a failure is visible without a terminal open.
 * `image`: a picture file the notification shows. `opens`: a saved file a click
 * on the notification opens.
 */
function notify(summary, body, { image = null, icon = 'camera-photo-symbolic', opens = null } = {}) {
    try {
        // image-path: the notification shows the capture itself as its picture.
        const hints = image ? { 'image-path': new GLib.Variant('s', image) } : {};
        // The "default" action is a click on the notification itself, no button.
        const actions = opens ? ['default', 'Open'] : [];
        if (opens) watchNotificationClicks();
        Gio.DBus.session.call(
            'org.freedesktop.Notifications', '/org/freedesktop/Notifications',
            'org.freedesktop.Notifications', 'Notify',
            new GLib.Variant('(susssasa{sv}i)', [
                'Screenshot', 0, icon, summary, body, actions, hints, 5000,
            ]),
            null, Gio.DBusCallFlags.NONE, -1, null,
            (c, r) => {
                try {
                    const [id] = c.call_finish(r).deep_unpack();
                    if (!opens) return;
                    openOnClick.set(id, opens);
                    while (openOnClick.size > MAX_CLICKABLE) openOnClick.delete(openOnClick.keys().next().value);
                } catch (e) { /* no daemon: the log stands */ }
            }
        );
    } catch (e) { /* never let feedback break the tool */ }
}

// How long collect() waits for a capture to land: the Core renders it, then encodes
// the PNG on another thread, which on a slow machine with a 4K screen takes a few
// seconds.
const COLLECT_TICKS = 34; // of 150 ms, about 5 s

// Deliver the Core's private capture once it appears: to the screenshots folder
// and the clipboard, as config.json `screenshots` says (deliver). The request is
// fire-and-forget; poll briefly. Failure means no file, reason in the
// Core's log). `screen` is the target captured, for the failure notice, or null.
// Once a screen change has closed the opening (closeForScreens), the capture is
// dropped, not saved: a live AREA runs at the Core's global coordinates when the
// Core gets to it, and a changed layout can put another screen there.
function collect(o, privatePath, screen) {
    // Seconds + a monotonic suffix: two captures in the same calendar second must
    // not overwrite each other.
    const stamp = GLib.DateTime.new_now_local().format('%Y-%m-%d-%H%M%S');
    const uniq = `${GLib.get_monotonic_time() % 1000000}`;
    const base = `Screenshot-${stamp}-${uniq}`;
    awaitCapture(privatePath, {
        tickMs: 150,
        maxTicks: COLLECT_TICKS,
        current: () => o === open,
        dropped: () => notifyDropped(o),
        landed: () => {
            deliver(privatePath, base);
            if (o === open) hide();
        },
        gaveUp: () => {
            // Say so on screen, not only in a log nobody has open. Capture is
            // fire-and-forget — the control channel answers with where the file WILL
            // land, so a request that cannot be served (the named screen was unplugged
            // between choosing it and pressing Capture) can only be noticed here, by the
            // file never arriving. Closing silently leaves neither an image nor a reason.
            // (awaitCapture deletes the file should it land after all.)
            log('workspace-shot: capture never appeared (see the Core log)');
            notify(
                'Screenshot failed',
                screen
                    ? `Nothing was captured. Screen ${screen.number}, ${screen.label}, may have disconnected.`
                    : 'Nothing was captured. Check the session log for details.'
            );
            if (o === open) hide();
        },
    });
}

// How long a capture kept only on the clipboard stays in the private dir: the
// notification daemon reads its picture from the file after Notify returns.
const NOTICE_IMAGE_MS = 10_000;

/**
 * Save the capture at `privatePath` as `<base>.png` and copy it to the clipboard,
 * as the config in use says (read now, so a change in Settings applies to the
 * next shot), then say where it went. A folder that cannot be used falls back to
 * the default; a save that fails puts the shot on the clipboard even when that is
 * off, so it is not lost. The private file is deleted afterwards.
 */
function deliver(privatePath, base) {
    const options = readShotOptions();
    let saved = null;
    let fallback = null;
    let error = null;
    if (options.save) {
        try {
            const target = saveTarget(options);
            fallback = target.fallback;
            saved = saveInto(target.dir, privatePath, base);
            print(`workspace-shot: saved ${saved}`);
            rememberFiles([Gio.File.new_for_path(saved).get_uri()], 'workspace-shot');
        } catch (e) {
            logError(e, 'workspace-shot: could not save the capture');
            error = e.message;
        }
    }
    const copied = (options.clipboard || !saved) ? copyToClipboard(privatePath) : false;
    const { summary, body } = captureNotice({ saved, copied, fallback, error });
    // Every shot says so, with the picture, so there is never a doubt whether one
    // was taken.
    notify(summary, body, { image: saved ?? (copied ? privatePath : null), opens: saved });
    if (saved || !copied) {
        dropFile(privatePath);
    } else {
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, NOTICE_IMAGE_MS, () => {
            dropFile(privatePath);
            return GLib.SOURCE_REMOVE;
        });
    }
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
            'org.workspacedesktop.Core', '/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1', null);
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
        // An overlay that did not repaint in time still stays out of the picture:
        // the Core leaves this tool's surfaces out of the captures it asks for
        // (is_shot_surface). Giving up here would drop the shot for a cosmetic wait.
        if (!clear) log('workspace-shot: the overlays did not repaint in time; capturing anyway');
        const name = captureName('shot');
        controlRequest(request(name), (path, err) => {
            if (o !== open) {
                if (path) reapLater(path);
                notifyDropped(o);
                return;
            }
            if (err) {
                logError(new Error(err), 'workspace-shot: capture failed');
                notify('Screenshot failed', channel.ready
                    ? `Nothing was captured. ${err}`
                    : 'Nothing was captured. Lost connection to the display server. Try taking another screenshot.');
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
    const { summary, body } = droppedNotice(o.closedBy);
    notify(summary, body);
}

/** A screen came or went: close the tool, and let a capture under way say why. */
function closeForScreens() {
    if (!open) return;
    open.closedBy = 'screens';
    hide();
}

/**
 * Take every overlay out of the picture before a live capture. ghost() only makes
 * them transparent, and a fully transparent GTK window paints no new frame. The Core
 * leaves this tool's surfaces out of the captures it asks for (is_shot_surface in
 * workspace-core), which is what keeps the dim, the badge, the frame and the pill out of
 * the saved file: this empty frame alone did not, the Core still drew the last one.
 * It stays so the screen looks clear while the capture is under way. Each overlay
 * paints the empty look (emptyLook, not inert, so the home overlay keeps the
 * keyboard). cb(true) once every mapped overlay has painted it twice, cb(false) if
 * one has not in CLOSE_GIVE_UP_MS or the tool closed. An overlay that is not mapped
 * is on no screen, so it is in no picture either.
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

/**
 * Capture the current selection. Every mode always has one (ensureRegion,
 * defaultWindow), so Enter, Space, the shutter and the screenshot key never do
 * nothing while the tool is open, unless the mouse button is down on a drag.
 */
function captureNow(o) {
    if (!o || o !== open || !visible) return;
    if (dragS) return; // the selection is still being drawn, so there is none yet
    if (videoMode) startRecording(o);
    else if (mode === 'screen') captureScreenMode(o);
    else captureSelection(o);
}

/** Screen mode's capture: the chosen screen, from its frozen frame when there is one. */
function captureScreenMode(o) {
    const screen = targets.find((t) => t.name === chosen) ?? null;
    const src = screenCapture(o.screens, chosen);
    if (src.freeze) {
        // The chosen screen's frozen frame IS the capture: collect it directly.
        const p = frozenFile(src.freeze);
        dropFrozen(src.freeze, p); // collect() moves p; hide must not delete it
        ghost();
        collect(o, p, screen);
    } else if (src.pending) {
        // Its frame is on the way (Enter right after opening): wait for that one.
        // It was rendered while the overlays were transparent, and a new capture
        // would only queue behind the freezes. If it never lands (the Core could
        // not run that capture), capture the screen live instead of failing.
        const s = src.pending;
        takePending(s, (p) => {
            if (o !== open) {
                if (p) dropFile(p);
                notifyDropped(o);
            } else if (p) {
                collect(o, p, screen);
            } else {
                capture(o, (name) => `FULL ${pointerFlag()}${s.connector} ${name}`, screen);
            }
        });
        ghost();
    } else {
        // No frame of that screen (it never landed, or GTK had no monitor to put
        // an overlay on): a live capture, of that screen by name.
        const flag = pointerFlag();
        capture(o, (name) => (src.live ? `FULL ${flag}${src.live} ${name}` : `FULL ${flag}${name}`), screen);
    }
}

/**
 * Take over the frozen frame of `s` that is still on its way: cb(its file) once it is
 * there, or cb(null) if it never lands (the Core could not run that capture).
 */
function takePending(s, cb) {
    const p = s.pendingPath;
    const pp = pointerPathFor(p);
    s.pendingPath = null;
    s.takenPath = p; // the freeze poll leaves this file alone
    whenLanded(p, PENDING_WAIT_MS, (landed) => {
        if (!landed) {
            reapLater(p);
            reapLater(pp);
            cb(null);
            return;
        }
        // The pointer copy, if any, landed before it (installFreeze).
        const take = settings.pointer && GLib.file_test(pp, GLib.FileTest.EXISTS) ? pp : p;
        dropFile(take === p ? pp : p);
        cb(take);
    });
}

/**
 * A capture of a region that covers several screens: one picture made of a frame of
 * each. Those are the frozen ones, also the ones still on their way; a screen that has
 * none is captured now. `parts` as regionParts gives them.
 */
function captureAcross(o, r, parts) {
    const files = new Map(); // screen state -> its frame, which this capture deletes
    const missing = [];
    let waiting = 1;
    const dropFiles = () => {
        for (const p of files.values()) dropFile(p);
        files.clear();
    };
    const closed = () => {
        if (o === open) return false;
        dropFiles();
        notifyDropped(o);
        return true;
    };
    const fail = (why) => {
        logError(new Error(why), 'workspace-shot: capture across screens failed');
        dropFiles();
        notify('Screenshot failed', channel.ready
            ? `Nothing was captured. ${why}`
            : 'Nothing was captured. Lost connection to the display server. Try taking another screenshot.');
        hide();
    };
    const finish = () => {
        let out;
        try {
            const frames = parts.map((p) => ({ ...p, file: files.get(p.on.s) }));
            out = GLib.build_filenamev([GLib.path_get_dirname(frames[0].file), `${captureName('area')}.png`]);
            stitch(r, frames, out);
        } catch (e) {
            fail(e.message);
            return;
        }
        dropFiles();
        collect(o, out, null);
    };
    const nextLive = () => {
        if (closed()) return;
        const s = missing.shift();
        if (!s) {
            finish();
            return;
        }
        const line = `FULL ${pointerFlag()}${s.connector} ${captureName('shot')}`;
        controlRequest(line, (path, err) => {
            if (o !== open && path) reapLater(path);
            if (closed()) return;
            if (err || !path) {
                fail(err || 'The display server gave no answer.');
                return;
            }
            awaitCapture(path, {
                maxTicks: COLLECT_TICKS,
                current: () => o === open,
                dropped: closed,
                landed: () => {
                    files.set(s, path);
                    nextLive();
                },
                gaveUp: () => fail(`Screen ${s.target?.number ?? s.connector} may have disconnected.`),
            });
        }, { wanted: () => o === open });
    };
    const ready = () => {
        if (--waiting || closed()) return;
        if (missing.length) clearForLive(o, nextLive);
        else finish();
    };
    for (const { on: { s } } of parts) {
        if (s.freezePath) {
            const p = frozenFile(s);
            dropFrozen(s, p); // hide must not delete it
            files.set(s, p);
        } else if (s.pendingPath) {
            waiting += 1;
            takePending(s, (p) => {
                if (p) files.set(s, p);
                else missing.push(s);
                ready();
            });
        } else {
            missing.push(s);
        }
    }
    ghost();
    ready();
}

/** Window and Region mode's capture. */
function captureSelection(o) {
    if (mode === 'window') {
        if (pickedWindow === null) pickedWindow = defaultWindow(windowsList);
        const id = pickedWindow;
        if (id === null) {
            // No window on this workspace (the list came back empty after the mode
            // was chosen): the screen, rather than nothing at all.
            captureScreenMode(o);
            return;
        }
        // Live: the pointer is drawn where it is now (gnome-shell takes windows
        // from the picture it froze; this tool renders them again).
        const flag = pointerFlag();
        capture(o, (name) => `WINDOW ${flag}${id} ${name}`, null);
    } else if (mode === 'region') {
        const r = ensureRegion(o);
        if (!r) {
            // No screen has a size yet, so there is nothing to select on.
            captureScreenMode(o);
            return;
        }
        // The selection a shot took is the one the next opening starts with.
        rememberRegion();
        const parts = partsOf(o, r, r.s);
        if (!onOneScreen(r, parts)) {
            captureAcross(o, r, parts);
        } else if (!(r.s.freezePath && cropFromFreeze(o, r))) {
            // Live AREA takes global layout coordinates: this screen's origin plus
            // the offset on it.
            const g = regionToGlobal(r.s.origin, r);
            const flag = pointerFlag();
            capture(o, (name) => `AREA ${flag}${g.x} ${g.y} ${g.w} ${g.h} ${name}`, r.s.target);
        }
    }
}

/**
 * The size of a screen's overlay in logical pixels: the canvas the selection is drawn
 * on and dragged on, else (before its first layout) its monitor's.
 */
function screenSize(s) {
    const w = s.ov.canvas.get_width();
    const h = s.ov.canvas.get_height();
    if (w > 0 && h > 0) return { w, h };
    const g = s.ov.monitor?.get_geometry?.();
    return g && g.width > 0 && g.height > 0 ? { w: g.width, h: g.height } : null;
}

/**
 * The screens a selection that starts on `s` can cover, as desktopBox and regionParts
 * take them. Only `s` itself while recording, because the Core records one screen, and
 * when nobody knows where the screens are.
 */
function screensFor(o, s) {
    const alone = videoMode || !overlaysLayered || !s.origin;
    const out = [];
    for (const t of alone ? [s] : o.screens) {
        const size = t.origin || alone ? screenSize(t) : null;
        if (size) out.push({ s: t, origin: t.origin ?? { x: 0, y: 0 }, size });
    }
    return out;
}

/** What `r`, in the coordinates of screen `s`, covers of which screen (regionParts). */
function partsOf(o, r, s) {
    return regionParts(r, s.origin ?? { x: 0, y: 0 }, screensFor(o, s));
}

/** The area a selection on screen `s` can be dragged in, or null before it has a size. */
function dragBox(o, s) {
    const screens = screensFor(o, s);
    return screens.length ? desktopBox(s.origin ?? { x: 0, y: 0 }, screens) : null;
}

/** Whether all of `r` is on one screen. `parts` as partsOf gives them. */
function onOneScreen(r, parts) {
    return parts.length === 1 && parts[0].w === r.w && parts[0].h === r.h;
}

/**
 * `r`, in the coordinates of screen `s`, as a selection: kept with the screen that has
 * most of it. Null when none of it is on a screen.
 */
function selection(o, r, s) {
    const on = partsOf(o, r, s)[0]?.on.s;
    if (!on) return null;
    return on === s ? { s, x: r.x, y: r.y, w: r.w, h: r.h } : { s: on, ...shiftRegion(r, s.origin, on.origin) };
}

/** The selection in the coordinates of screen `s`, or null when none of it is there. */
function regionOn(o, s) {
    if (!region) return null;
    if (region.s === s) return region;
    if (!partsOf(o, region, region.s).some((p) => p.on.s === s)) return null;
    return shiftRegion(region, region.s.origin, s.origin);
}

/** Draw the rectangle `r`, in the coordinates of screen `s`, on every screen it is on. */
function showRect(o, r, s, handles) {
    const on = new Set(partsOf(o, r, s).map((p) => p.on.s));
    for (const t of o.screens) {
        if (on.has(t)) placeRubber(t.ov, t === s ? r : shiftRegion(r, s.origin, t.origin));
        showRubber(t.ov, on.has(t), handles);
    }
    // A press that has not dragged yet is no area, and does not turn red.
    const need = bigEnough(r) ? recordNeeds(r, s) : null;
    for (const t of o.screens) showRecordLimit(t.ov, t === s ? need : null, r);
    showShutter(need);
}

/** The physical pixels per logical pixel of screen `s`. */
function scaleOf(s) {
    return s.target?.output?.scale || s.ov.monitor?.get_scale?.() || 1;
}

/** What an area `r` on screen `s` needs to be recorded, or null when it is fine. */
function recordNeeds(r, s) {
    return videoMode ? tooSmallToRecord(r, scaleOf(s), recorderProbe.min) : null;
}

function noteText(need) {
    return `At least ${need.w} × ${need.h} pixels`;
}

/**
 * The frame of a selection too small to record: red, with a note beside it that says
 * how large it has to be. `need` null takes both away. A screen reader hears the note
 * when it appears.
 */
function showRecordLimit(ov, need, r = null) {
    const was = ov.note.get_visible();
    if (!need) {
        if (!was) return;
        ov.note.set_visible(false);
        ov.canvas.remove_css_class('shot-too-small');
        return;
    }
    ov.canvas.add_css_class('shot-too-small');
    const text = noteText(need);
    const changed = !was || ov.note.get_label() !== text;
    ov.note.set_label(text);
    ov.note.set_visible(true);
    const natural = (o) => ov.note.measure(o, -1)[1];
    // The margins count into the measured size.
    const size = {
        w: natural(Gtk.Orientation.HORIZONTAL) - ov.note.margin_start,
        h: natural(Gtk.Orientation.VERTICAL) - ov.note.margin_top,
    };
    const [has, b] = ov.pill ? ov.pill.box.compute_bounds(ov.root) : [false, null];
    const avoid = has ? { x: b.get_x(), y: b.get_y(), w: b.get_width(), h: b.get_height() } : null;
    const at = notePlace(r, size, { w: ov.canvas.get_width(), h: ov.canvas.get_height() }, avoid);
    ov.note.set_margin_start(at.x);
    ov.note.set_margin_top(at.y);
    if (changed) announce(ov.note, text);
}

/** Have a screen reader say `text` now (GTK 4.14). */
function announce(widget, text) {
    widget.announce?.(text, Gtk.AccessibleAnnouncementPriority.MEDIUM);
}

/** The shutter cannot start a recording of an area that is too small (`need`). */
function showShutter(need) {
    if (!pill || !videoMode) return;
    const { snap, hint } = pill;
    // Only a selection can be too small, so this is the hint of Region mode.
    hint.set_label(hintText('region', true, null, null, !!need));
    snap.set_sensitive(!need);
    snap.set_tooltip_text(need ? noteText(need) : 'Start recording (Enter)');
    if (need) snap.update_property([Gtk.AccessibleProperty.DESCRIPTION], [noteText(need)]);
    else snap.reset_property(Gtk.AccessibleProperty.DESCRIPTION);
}

/**
 * Region mode always has a selection, as in GNOME: the last one if its screen is
 * still there and it still fits, else a quarter-size rectangle in the middle of the
 * home screen. Null only when no screen has a size yet.
 */
function ensureRegion(o) {
    // Not while a new selection is being drawn: that one replaces it.
    if (region || !o || dragS) return region;
    const saved = pickSavedRegion(settings, o.screens.map((s) => ({
        connector: s.connector,
        size: screenSize(s),
        box: dragBox(o, s),
    })));
    const on = saved ? o.screens.find((s) => s.connector === saved.connector) : null;
    if (on) {
        const { x, y, w, h } = saved;
        region = { s: on, x, y, w, h };
        return region;
    }
    const home = o.screens.find((x) => x.ov.home) ?? o.screens[0];
    const size = home ? screenSize(home) : null;
    if (!size) return null;
    region = { s: home, ...defaultRegion(size.w, size.h) };
    return region;
}

let saveRegionTimer = 0;

/**
 * Keep the selection for the next opening and the next run. `soon`: write the file
 * after a short pause instead of now, so a held arrow key does not write it on every
 * repeat (flushRegion writes a pending one at once).
 */
function rememberRegion(soon = false) {
    if (!region?.s?.connector) return;
    const across = !!open && !onOneScreen(region, partsOf(open, region, region.s));
    settings = rememberRegionIn(settings, region.s.connector, region, across);
    if (saveRegionTimer) GLib.source_remove(saveRegionTimer);
    saveRegionTimer = 0;
    if (!soon) {
        saveSettings();
        return;
    }
    saveRegionTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 400, () => {
        saveRegionTimer = 0;
        saveSettings();
        return GLib.SOURCE_REMOVE;
    });
}

/** Write a region rememberRegion is still holding back. */
function flushRegion() {
    if (!saveRegionTimer) return;
    GLib.source_remove(saveRegionTimer);
    saveRegionTimer = 0;
    saveSettings();
}

// The selection's look (drawSelection): handles are white dots ringed in the accent,
// and Region mode dims everything outside the selection, as in GNOME.
const HANDLE_RADIUS = 6;
const REGION_DIM = 0.45;

/** Draw the selection `r` on overlay `ov`. The handles follow (showRubber). */
function placeRubber(ov, r) {
    ov.sel = { x: r.x, y: r.y, w: r.w, h: r.h };
    ov.canvas.queue_draw();
}

/** Show or hide the selection on `ov`, and its handles. */
function showRubber(ov, on, handles = on) {
    if (!on) showRecordLimit(ov, null);
    if (ov.selOn === on && ov.selHandles === (on && handles)) return;
    ov.selOn = on;
    ov.selHandles = on && handles;
    ov.canvas.queue_draw();
}

/**
 * Paint Region mode on one overlay's canvas: the dim outside the selection, its
 * outline and its eight handles, all from the one rectangle in `ov.sel` and in the
 * canvas's own coordinates, the ones its presses arrive in. A selection across screens
 * reaches past the canvas, which cuts it off. A screen without the selection is dimmed
 * whole. Nothing in the other modes.
 */
function drawSelection(ov, snapshot, width, height) {
    const all = grect(0, 0, width, height);
    if (mode === 'window') {
        const cr = snapshot.append_cairo(all);
        try {
            drawWindows(ov, cr, width, height);
        } finally {
            cr.$dispose();
        }
    }
    if (mode !== 'region') return;
    const dim = new Gdk.RGBA({ red: 0, green: 0, blue: 0, alpha: REGION_DIM });
    const r = ov.selOn ? ov.sel : null;
    if (!r) {
        snapshot.append_color(dim, all);
        return;
    }
    // The dim is one thick border around the selection.
    const within = (v, most) => Math.min(Math.max(v, 0), most);
    const x0 = within(r.x, width);
    const y0 = within(r.y, height);
    const x1 = within(r.x + r.w, width);
    const y1 = within(r.y + r.h, height);
    snapshot.append_border(rounded(all, 0), [y0, width - x1, height - y1, x0], Array(4).fill(dim));
    const accent = ov.canvas.get_color();
    snapshot.append_border(rounded(grect(r.x - 1, r.y - 1, r.w + 2, r.h + 2), 0), Array(4).fill(2), Array(4).fill(accent));
    if (!ov.selHandles) return;
    const white = new Gdk.RGBA({ red: 1, green: 1, blue: 1, alpha: 1 });
    for (const [, hx, hy] of handlePoints(r)) {
        for (const [radius, color] of [[HANDLE_RADIUS + 1, accent], [HANDLE_RADIUS - 1, white]]) {
            const box = grect(hx - radius, hy - radius, 2 * radius, 2 * radius);
            snapshot.push_rounded_clip(rounded(box, radius));
            snapshot.append_color(color, box);
            snapshot.pop();
        }
    }
}

const grect = (x, y, w, h) => new Graphene.Rect().init(x, y, w, h);
const rounded = (rect, radius) => new Gsk.RoundedRect().init_from_rect(rect, radius);

/**
 * The canvas of an overlay. Region mode is drawn with GTK's own rectangles, which the
 * graphics card fills. With Cairo each step of a drag painted the whole screen on the
 * processor and copied it over: 16 ms at 2560x1440.
 */
const ShotCanvas = GObject.registerClass(class ShotCanvas extends Gtk.DrawingArea {
    vfunc_snapshot(snapshot) {
        try {
            drawSelection(this.ov, snapshot, this.get_width(), this.get_height());
        } catch (e) {
            logError(e, 'workspace-shot: could not draw the selection');
        }
    }
});

const WINDOW_CORNER = 12;

/** Window mode: dim everything but the chosen window, less under the pointer, and frame both. */
function drawWindows(ov, cr, width, height) {
    const s = ov.current;
    const place = (id) => {
        const r = id === null ? null : windowsList.find((w) => w.id === id)?.rect;
        return r && s?.origin ? { x: r.x - s.origin.x, y: r.y - s.origin.y, w: r.w, h: r.h } : null;
    };
    // Half the frame outside a window that fills the screen would be cut off.
    const path = (r, inset = 0) => {
        const x = Math.max(r.x, 0) + inset;
        const y = Math.max(r.y, 0) + inset;
        const x2 = Math.min(r.x + r.w, width) - inset;
        const y2 = Math.min(r.y + r.h, height) - inset;
        if (x2 - x < 1 || y2 - y < 1) return false;
        const c = Math.min(WINDOW_CORNER, (x2 - x) / 2, (y2 - y) / 2);
        cr.newSubPath();
        cr.arc(x2 - c, y + c, c, -Math.PI / 2, 0);
        cr.arc(x2 - c, y2 - c, c, 0, Math.PI / 2);
        cr.arc(x + c, y2 - c, c, Math.PI / 2, Math.PI);
        cr.arc(x + c, y + c, c, Math.PI, 1.5 * Math.PI);
        cr.closePath();
        return true;
    };
    const picked = place(pickedWindow);
    const hover = hoverWindow === pickedWindow ? null : place(hoverWindow);
    cr.save();
    cr.setFillRule(Cairo.FillRule.EVEN_ODD);
    cr.setSourceRGBA(0, 0, 0, REGION_DIM);
    cr.rectangle(0, 0, width, height);
    if (picked) path(picked);
    cr.fill();
    cr.restore();
    const accent = ov.canvas.get_color();
    if (hover && path(hover)) {
        cr.setSourceRGBA(accent.red, accent.green, accent.blue, 0.28);
        cr.fill();
    }
    for (const [r, line, alpha] of [[hover, 2, 0.9], [picked, 4, 1]]) {
        if (!r || !path(r, line / 2)) continue;
        cr.setSourceRGBA(accent.red, accent.green, accent.blue, alpha);
        cr.setLineWidth(line);
        cr.stroke();
    }
}

/** Show a changed selection without rebuilding the pill: the rectangle and the hint. */
function showRegion() {
    if (!region || !open) return;
    showRect(open, region, region.s, true);
    if (pill && mode === 'region' && !videoMode) pill.hint.set_label(hintText('region', false, region));
}

/**
 * Show or hide the pointer in the pictures, and remember it. The frozen frames
 * switch to the copy with or without it at once.
 */
function setPointer(on) {
    if (settings.pointer === on) return;
    settings.pointer = on;
    saveSettings();
    if (!open) return;
    for (const s of open.screens) {
        if (s.state === 'frozen' && s.freezePath) {
            try {
                s.ov.picture.set_filename(frozenFile(s));
            } catch (e) {
                logError(e, 'workspace-shot: could not show the frozen frame');
            }
        }
    }
}

/** Switch the capture mode. The selection and the picked window stay. */
function setMode(m) {
    if (!open || mode === m) return;
    if (m === 'window' && !windowsList.length) return;
    mode = m;
    dragS = null;
    regionDrag = null;
    if (m === 'window' && pickedWindow === null) pickedWindow = defaultWindow(windowsList);
    refreshUi();
}

/** The window under a point of overlay `s`, or null. */
function windowUnder(s, x, y) {
    return s.origin ? windowAt(windowsList, s.origin.x + x, s.origin.y + y) : null;
}

/** The pointer is over window `id`, or over none. */
function setHover(id) {
    if (hoverWindow === id) return;
    hoverWindow = id;
    for (const s of open?.screens ?? []) s.ov.canvas.queue_draw();
}

/** Choose a window. The panel and the marks on every screen follow. */
function pickWindow(id) {
    if (id === null || pickedWindow === id) return;
    pickedWindow = id;
    refreshUi();
}

// --- Screen recording ----------------------------------------------------------------
//
// The Core records (workspace-core/src/recording.rs): it renders the chosen area into the
// recorder's pipe and starts the recorder itself, so no other process can ask for or
// read the frames. This tool only says what to record. The Core then starts the
// stop control (rec-indicator.js) and hands it the recording, and this process
// exits. Only when that fails does this tool show the stop control itself and ask
// the Core every second whether the recording still runs.

function runRecorderProbe(flag, onResult) {
    try {
        const proc = Gio.Subprocess.new(
            [GLib.build_filenamev([HERE, 'run-recorder.sh']), flag],
            Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_SILENCE);
        proc.communicate_utf8_async(null, null, (p, res) => {
            let out = '';
            try {
                [, out] = p.communicate_utf8_finish(res);
            } catch (e) { /* caller handles empty output */ }
            onResult(p.get_successful(), out ?? '');
        });
    } catch (e) {
        onResult(false, '');
    }
}

/** Check once per process which encoder the recorder would use. */
function probeRecorder() {
    if (recorderProbe.state !== 'unknown') return;
    recorderProbe.state = 'probing';
    runRecorderProbe('--probe', (ok, raw) => {
        const out = raw.trim();
        if (ok && out) {
            recorderProbe.state = 'ok';
            recorderProbe.detail = out;
            // Only the graphics card's encoder has a smallest size above the Core's.
            if (out === 'vah264enc') {
                runRecorderProbe('--probe-min', (_ok, min) => {
                    recorderProbe.min = parseMinimum(min);
                    if (open) refreshUi();
                });
            }
        } else {
            recorderProbe.state = 'none';
            recorderProbe.detail = out.replace(/^none:\s*/, '') || 'the recorder could not run';
        }
        if (open) refreshUi();
    });
}

/**
 * Check which sound choices can work now. It reads the sound server's defaults and
 * opens no device, so the microphone stays untouched until a recording with it starts.
 */
function probeAudio() {
    audioProbedOpening = open;
    const gen = ++audioProbeGen;
    runRecorderProbe('--probe-audio', (_ok, out) => {
        if (gen !== audioProbeGen) return;
        audioAvail = parseAudioProbe(out);
        if (open) refreshAudio();
    });
}

/** Remember a sound choice the user picked in the menu. */
function setAudio(id) {
    id = cleanAudio(id);
    if (settings.audio !== id) {
        settings.audio = id;
        saveSettings();
    }
    refreshAudio();
}

/** The REC request for the current mode and selection, or an error for the user. */
function recordRequest(o) {
    // The sound flag only for what the user picked, less what cannot work now.
    // The probed encoder lets run-recorder.sh skip its start-up test encode.
    const flag = (settings.pointer ? '+pointer ' : '')
        + audioFlag(effectiveAudio(settings.audio, audioAvail))
        + encoderFlag(recorderProbe.state === 'ok' ? recorderProbe.detail : '');
    if (mode === 'window') {
        if (pickedWindow === null) pickedWindow = defaultWindow(windowsList);
        if (pickedWindow !== null) return { line: `REC ${flag}WINDOW ${pickedWindow}` };
    }
    if (mode === 'region') {
        const r = ensureRegion(o);
        if (r) {
            const need = recordNeeds(r, r.s);
            if (need) return { error: `Select an area of at least ${need.w} × ${need.h} pixels to record.` };
            rememberRegion();
            const g = regionToGlobal(r.s.origin, r);
            return { line: `REC ${flag}AREA ${g.x} ${g.y} ${g.w} ${g.h}` };
        }
    }
    const screen = chosen ?? homeTarget(targets)?.name ?? null;
    if (!screen) return { error: 'No screen to record.' };
    return { line: `REC ${flag}FULL ${screen}` };
}

function startRecording(o) {
    const req = recordRequest(o);
    if (req.error) {
        notify('Screen recording not started', req.error, { icon: 'media-record-symbolic' });
        return;
    }
    if (!channel.ready) {
        notify('Screen recording failed', 'Lost connection to the display server. Open the tool again.');
        hide();
        return;
    }
    // The tool closes first; the Core leaves its surfaces out of the video anyway.
    recording = true;
    hide();
    controlRequest(req.line, (reply, err) => {
        if (err) {
            recording = false;
            notify('Screen recording failed', `Nothing was recorded. ${err}`, { icon: 'dialog-error-symbolic' });
            scheduleIdleExit();
            return;
        }
        if (reply === 'recording indicator') {
            // The Core started the stop control in a process of its own
            // (rec-indicator.js), and the recording belongs to that one now. This
            // process, with its GL renderer by far the bigger one, ends, unless it
            // still owns the clipboard (a screenshot copied before), which would go
            // with it. The screenshot key stops the recording in the Core.
            recording = false;
            if (ownsClipboard()) scheduleIdleExit();
            else quitSoon();
            return;
        }
        // Stopped before this answer came: the Core has the stop already.
        if (recording) showIndicator();
    }, { landing: false });
}

function stopRecording() {
    if (!recording) return;
    controlRequest('REC_STOP', () => {}, { landing: false });
    endRecording();
}

/** The recording is over (stopped, or ended on its own): the stop control goes. */
function endRecording() {
    recording = false;
    recordingWatch?.stop();
    recordingWatch = null;
    indicator?.win.set_visible(false);
    scheduleIdleExit();
}

/**
 * The stop control in this process (indicator.js), for when the Core could not start
 * rec-indicator.js. It stays built between recordings, hidden.
 */
function showIndicator() {
    if (!indicator) {
        const home = overlaysLayered ? overlays.find((ov) => ov.home)?.monitor : null;
        indicator = buildIndicator({
            Gtk,
            LayerShell: overlaysLayered ? LayerShell : null,
            app,
            monitor: home ?? null,
            onStop: () => stopRecording(),
        });
    }
    indicator.time.set_label('0:00');
    indicator.win.present();
    recordingWatch?.stop();
    recordingWatch = watchRecording({
        request: (line, cb) => controlRequest(line, cb, { landing: false }),
        onTime: (ms) => indicator.time.set_label(recClock(ms)),
        onEnd: (err) => {
            // The Core ended it (the recorder stopped, the screen went away) or the
            // channel is down: nothing records any more.
            recordingWatch = null;
            if (!recording) return;
            endRecording();
            if (err) notify('Screen recording stopped', 'Lost connection to the display server.');
        },
    });
}

/** Make `name` the screen Screen mode captures. The pointer only sets the default. */
function chooseScreen(name, byUser) {
    if (!name || !open) return;
    if (byUser) chosenByUser = true;
    else if (chosenByUser) return;
    chosen = name;
    refreshUi();
}

function onKey(keyval, state) {
    // A ghosted overlay still holds the keyboard mid-capture; a stray Enter must
    // not fire a second capture into the same flow.
    if (!open || !visible) return false;
    // In the capture phase, before any widget sees it: Enter and Space capture even
    // when a mode button has the keyboard focus (they would press that button).
    const ctrl = (state & Gdk.ModifierType.CONTROL_MASK) !== 0;
    const action = keyAction(keyval, Gdk, ctrl);
    if (action === 'cancel') {
        hide();
        return true;
    }
    if (action === 'capture') {
        captureNow(open);
        return true;
    }
    if (action?.startsWith('mode:')) {
        setMode(action.slice(5));
        return true;
    }
    if (action === 'video' && pill) {
        if (pill.videoToggle.get_sensitive()) pill.videoToggle.set_active(!pill.videoToggle.get_active());
        return true;
    }
    if (action === 'pointer' && pill) {
        pill.pointerToggle.set_active(!pill.pointerToggle.get_active());
        return true;
    }
    if (action === 'audio' && pill) {
        if (videoMode) pill.audio.menu.popup();
        return true;
    }
    // Tab and the arrow keys go through the windows.
    if (mode === 'window') {
        const back = [Gdk.KEY_Left, Gdk.KEY_Up, Gdk.KEY_ISO_Left_Tab].includes(keyval);
        if (back || [Gdk.KEY_Right, Gdk.KEY_Down, Gdk.KEY_Tab].includes(keyval)) {
            pickWindow(nextWindow(windowsList, pickedWindow, back ? -1 : 1));
            return true;
        }
    }
    // The arrow keys move the selection, Shift for bigger steps. Not while a drag
    // runs: that one decides where the selection goes.
    if (mode === 'region' && !dragS) {
        const d = nudgeKey(keyval, Gdk, (state & Gdk.ModifierType.SHIFT_MASK) !== 0);
        if (d) {
            const r = ensureRegion(open);
            const box = r ? dragBox(open, r.s) : null;
            if (r && box) {
                region = selection(open, dragRegion(r, 'move', d.dx, d.dy, box), r.s) ?? r;
                rememberRegion(true);
                showRegion();
            }
            return true;
        }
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
    // The sound menu hangs off its button with set_parent, which the button does not
    // undo itself.
    if (ov.pill) {
        ov.pill.audio.menu.unparent();
        audioMenus.delete(ov.pill.audio.menu);
    }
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
        if (tracked.has(w)) continue;
        // A half-built home overlay may carry a sound menu (see destroyOverlay).
        for (const m of audioMenus) {
            if (m.get_parent()?.get_root() === w) {
                m.unparent();
                audioMenus.delete(m);
            }
        }
        w.destroy();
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
    win.add_css_class('workspace-shot');
    if (layered) {
        LayerShell.init_for_window(win);
        // The overview's capture path leaves this namespace out of the picture
        // (overview.rs), so every overlay must carry it.
        LayerShell.set_namespace(win, 'workspace-shot');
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
    // The canvas draws Region mode (drawSelection) and takes the presses: choose
    // this screen, or drag a region on it. One widget for both, so the selection is
    // drawn in the coordinates its presses arrive in. (A sized Gtk.Box here kept its
    // old size when it was resized while hidden, and drew past the handles.)
    const canvas = new ShotCanvas();
    canvas.ov = ov;
    canvas.add_css_class('shot-canvas');
    root.add_overlay(canvas);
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
    // Says why a selection cannot be recorded (showRecordLimit). Under the pill, so it
    // never covers a control.
    const note = new Gtk.Label({
        halign: Gtk.Align.START,
        valign: Gtk.Align.START,
        visible: false,
        can_target: false,
    });
    note.add_css_class('shot-limit');
    root.add_overlay(note);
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
    Object.assign(ov, {
        win, root, picture, veil, canvas, frame, badge, badgeNumber, badgeName, note,
        sel: null, // the selection drawn here (placeRubber)
        selOn: false,
        selHandles: false,
        cursorName: null,
    });

    // The state of the current opening for this screen, or null.
    const current = () => {
        const s = ov.current;
        return s && s.opening === open && visible ? s : null;
    };

    // Screen mode: a press anywhere on this screen chooses it. Region mode: a drag
    // draws the region from here, also onto the other screens.
    const drag = new Gtk.GestureDrag();
    let sx = 0;
    let sy = 0;
    // The selection while a drag runs, in this screen's coordinates: a new rectangle,
    // or the one the drag started from with a handle, a side or the whole of it moved
    // (selection.js).
    const dragged = (s, dx, dy) => {
        const d = regionDrag;
        const box = dragBox(open, s) ?? { x: 0, y: 0, w: canvas.get_width(), h: canvas.get_height() };
        return d?.grab ? dragRegion(d.from, d.grab, dx, dy, box) : dragRect(sx, sy, dx, dy, box);
    };
    drag.connect('drag-begin', (_g, x, y) => {
        const s = current();
        if (!s) return;
        if (mode === 'screen') {
            chooseScreen(s.connector, true);
            return;
        }
        if (mode === 'window') {
            pickWindow(windowUnder(s, x, y)?.id ?? null);
            return;
        }
        if (mode !== 'region') return;
        sx = x;
        sy = y;
        const base = region;
        const from = regionOn(open, s);
        const grab = from ? regionHit(from, x, y) : null;
        regionDrag = { grab, base, from };
        dragS = s;
        if (!grab) {
            // A new selection. The old one comes back if this turns out to be a
            // click without a drag (drag-end), so a stray click never loses it.
            region = null;
            refreshUi();
            showRect(open, { x, y, w: 1, h: 1 }, s, false);
        }
    });
    drag.connect('drag-update', (_g, dx, dy) => {
        const s = ov.current;
        if (!s || s.opening !== open || mode !== 'region' || dragS !== s) return;
        const r = dragged(s, dx, dy);
        showRect(open, r, s, !!regionDrag?.grab);
        // The size follows the drag. The pill's width does not (fitPill).
        if (pill && !videoMode) pill.hint.set_label(hintText('region', false, r));
    });
    drag.connect('drag-end', (_g, dx, dy) => {
        const s = ov.current;
        if (!s || s.opening !== open || mode !== 'region' || dragS !== s) return;
        dragS = null;
        const r = dragged(s, dx, dy);
        const base = regionDrag?.base ?? null;
        regionDrag = null;
        // The old one after a click, or a rectangle too small to keep.
        region = (bigEnough(r) ? selection(open, r, s) : null) ?? base;
        rememberRegion();
        refreshUi();
    });
    canvas.add_controller(drag);
    // Two clicks on a window take it, without the way to the shutter.
    const twice = new Gtk.GestureClick();
    twice.connect('pressed', (_g, n, x, y) => {
        const s = current();
        if (n === 2 && s && mode === 'window' && windowUnder(s, x, y)?.id === pickedWindow) captureNow(open);
    });
    canvas.add_controller(twice);

    // The pointer shows what a press would do: resize, move, or a new selection.
    const hover = new Gtk.EventControllerMotion();
    const setCursor = (name) => {
        if (ov.cursorName === name) return;
        ov.cursorName = name;
        canvas.set_cursor_from_name(name);
    };
    hover.connect('motion', (_c, x, y) => {
        const s = current();
        if (s && mode === 'window') {
            const w = windowUnder(s, x, y);
            setCursor(w ? 'pointer' : null);
            setHover(w?.id ?? null);
            return;
        }
        if (!s || mode !== 'region') {
            setCursor(null);
            return;
        }
        if (regionDrag) return; // a drag keeps its pointer
        const here = regionOn(open, s);
        setCursor(grabCursor(here ? regionHit(here, x, y) : null));
    });
    hover.connect('leave', () => setHover(null));
    canvas.add_controller(hover);

    // A selection that no longer fits this screen's canvas is pulled back onto it:
    // it is drawn, dragged and captured in these coordinates. One that goes on on
    // another screen stays.
    canvas.connect('resize', (_a, width, height) => {
        const s = ov.current;
        if (!s || s.opening !== open || region?.s !== s || width <= 0 || height <= 0) return;
        // The note beside a too small selection has its place once everything has a size.
        if (ov.note.get_visible()) {
            GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
                if (ov.current === s && s.opening === open) showRegion();
                return GLib.SOURCE_REMOVE;
            });
        }
        if (region.x + region.w <= width && region.y + region.h <= height) return;
        if (partsOf(open, region, s).length > 1) return;
        region = { s, ...fitRegion(region, width, height) };
        showRegion();
    });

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
    keys.connect('key-pressed', (_c, keyval, _code, state) => onKey(keyval, state));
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

/**
 * Give the pill one size in every mode. Its width is the widest of the mode buttons,
 * the capture buttons and every hint the tool can show (hintSamples), measured in
 * the hint's own font with tabular figures, so neither a mode switch nor a region
 * being dragged moves it. The picker row stays one button high, buttons or not.
 */
function fitPill() {
    if (!pill) return;
    const { header, actions, hint, modes } = pill;
    const H = Gtk.Orientation.HORIZONTAL;
    const natural = (w, o) => w.measure(o, -1)[1];
    const layout = hint.create_pango_layout(null);
    const attrs = new Pango.AttrList();
    attrs.insert(Pango.attr_font_features_new('tnum'));
    layout.set_attributes(attrs);
    let width = Math.max(natural(header, H), natural(actions, H));
    for (const text of hintSamples()) {
        layout.set_text(text, -1);
        width = Math.max(width, layout.get_pixel_size()[0]);
    }
    // Slack for glyph widths that round differently once drawn.
    width = Math.ceil(width) + 4;
    if (hint.width_request !== width) hint.set_size_request(width, -1);
    const rowHeight = natural(modes, Gtk.Orientation.VERTICAL);
    // On the row itself: the scrolled window ignores a minimum height on an axis
    // that never scrolls.
    if (rowHeight > 0 && pill.windowRow.height_request !== rowHeight) pill.windowRow.set_size_request(-1, rowHeight);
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
    // The pill keeps one size in every mode (fitPill). The screen and window pickers
    // get a row of their own that is always there, one button high, and scrolls
    // sideways when the buttons do not fit.
    const windowRow = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER });
    const pickers = new Gtk.ScrolledWindow({
        hscrollbar_policy: Gtk.PolicyType.AUTOMATIC,
        vscrollbar_policy: Gtk.PolicyType.NEVER,
        propagate_natural_height: true,
        child: windowRow,
    });
    box.append(pickers);
    // One line, never wider than the pill: fitPill sizes it for the longest hint,
    // and the low max_width_chars keeps the label from asking for more.
    const hint = new Gtk.Label({
        label: '',
        ellipsize: Pango.EllipsizeMode.END,
        max_width_chars: 1,
        single_line_mode: true,
    });
    hint.add_css_class('shot-hint');
    box.append(hint);

    // The capture row: the toggles and the shutter are circles (.shot-round). Each
    // keeps its own size in the middle of the row; filling the row's height would
    // stretch the smaller toggles into ovals next to the bigger shutter. The shutter
    // sits in the middle, the pointer toggle left of it, the record toggle and the
    // sound button right of it. The sound button keeps its place in screenshot mode,
    // only invisible, so switching modes neither widens the pill nor moves the shutter.
    const actions = new Gtk.CenterBox({ halign: Gtk.Align.CENTER });
    // Each side fills its half (hexpand) and keeps its buttons next to the shutter.
    const before = new Gtk.Box({ spacing: 8, hexpand: true, halign: Gtk.Align.END, valign: Gtk.Align.CENTER });
    const after = new Gtk.Box({ spacing: 8, hexpand: true, halign: Gtk.Align.START, valign: Gtk.Align.CENTER });
    actions.set_start_widget(before);
    actions.set_end_widget(after);
    const round = (b) => {
        b.add_css_class('shot-round');
        b.set_halign(Gtk.Align.CENTER);
        b.set_valign(Gtk.Align.CENTER);
        return b;
    };
    box.append(actions);
    const pointerToggle = new Gtk.ToggleButton({
        icon_name: 'input-mouse-symbolic',
        active: settings.pointer,
    });
    pointerToggle.add_css_class('shot-icon');
    // The accessible name stays put; screen readers get on and off from the toggle's
    // pressed state. The tooltip says what a click does now.
    pointerToggle.update_property([Gtk.AccessibleProperty.LABEL], ['Show pointer']);
    const pointerTip = () =>
        pointerToggle.set_tooltip_text(pointerToggle.get_active() ? 'Hide pointer (P)' : 'Show pointer (P)');
    pointerTip();
    pointerToggle.connect('toggled', () => {
        pointerTip();
        setPointer(pointerToggle.get_active());
    });
    before.append(round(pointerToggle));
    // The GNOME shutter: an unlabeled white circle — the affordance IS the shape.
    const snap = new Gtk.Button();
    snap.add_css_class('shot-shutter');
    snap.set_tooltip_text('Capture (Enter)');
    snap.update_property([Gtk.AccessibleProperty.LABEL], ['Capture']);
    snap.connect('clicked', () => captureNow(open));
    actions.set_center_widget(round(snap));
    // A video camera, as GNOME's screenshot UI uses. The record dot is the fallback
    // for an icon theme without the camera.
    const iconDisplay = Gdk.Display.get_default();
    const theme = iconDisplay ? Gtk.IconTheme.get_for_display(iconDisplay) : null;
    const videoIcon = theme?.has_icon('camera-video-symbolic') ? 'camera-video-symbolic' : 'media-record-symbolic';
    const videoToggle = new Gtk.ToggleButton({ icon_name: videoIcon, sensitive: false });
    videoToggle.add_css_class('shot-icon');
    videoToggle.update_property([Gtk.AccessibleProperty.LABEL], ['Record video']);
    videoToggle.connect('toggled', () => {
        videoMode = videoToggle.get_active();
        if (videoMode && audioProbedOpening !== open) probeAudio();
        refreshUi();
    });
    after.append(round(videoToggle));
    const audio = buildAudioButton();
    after.append(round(audio.button));

    return { box, header, modes, pickers, windowRow, hint, actions, snap, pointerToggle, videoToggle, audio };
}

/**
 * The sound button and its menu: one round button that shows the current choice
 * (in the accent while it records sound) and opens a menu of the three choices,
 * with the reason under a choice that cannot work.
 */
function buildAudioButton() {
    const button = new Gtk.Button({ icon_name: AUDIO_CHOICES[0].icon });
    button.add_css_class('shot-icon');
    button.update_property([Gtk.AccessibleProperty.LABEL], ['Sound']);
    const menu = new Gtk.Popover({ position: Gtk.PositionType.TOP });
    menu.add_css_class('shot-audio-menu');
    menu.set_parent(button);
    audioMenus.add(menu);
    button.connect('clicked', () => menu.popup());
    const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2 });
    menu.set_child(list);
    // The arrows walk through the choices and leave the menu open. Enter and Space
    // close it, also on the choice that is set already, and so does a click.
    let walking = false;
    const keys = new Gtk.EventControllerKey();
    keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
    keys.connect('key-pressed', (_c, keyval) => {
        walking = keyAction(keyval, Gdk) !== 'capture';
        if (walking) return false;
        const focus = menu.get_root()?.get_focus();
        if (focus instanceof Gtk.CheckButton && focus.is_ancestor(menu)) focus.set_active(true);
        menu.popdown();
        return true;
    });
    keys.connect('key-released', () => { walking = false; });
    menu.add_controller(keys);
    menu.connect('closed', () => { walking = false; }); // Escape's release goes elsewhere
    const rows = new Map(); // choice id -> { check, why }
    let syncing = false; // show() sets the checks; that is not a pick
    let group = null;
    for (const c of AUDIO_CHOICES) {
        const row = new Gtk.Box({ spacing: 10 });
        row.append(new Gtk.Image({ icon_name: c.icon, pixel_size: 16, valign: Gtk.Align.CENTER }));
        const text = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, valign: Gtk.Align.CENTER });
        text.append(new Gtk.Label({ label: c.label, xalign: 0 }));
        const why = new Gtk.Label({ xalign: 0, visible: false });
        why.add_css_class('shot-audio-why');
        text.append(why);
        row.append(text);
        const check = new Gtk.CheckButton({ child: row });
        if (group) check.set_group(group);
        else group = check;
        check.connect('toggled', () => {
            if (syncing || !check.get_active()) return;
            setAudio(c.id);
            if (!walking) menu.popdown();
        });
        list.append(check);
        rows.set(c.id, { check, why });
    }
    /** Show `chosen` (the choice a recording would use) and what `avail` allows. */
    const show = (chosen, saved, avail, inVideo) => {
        const c = audioChoice(chosen);
        button.set_icon_name(c.icon);
        if (chosen !== 'none') button.add_css_class('shot-on');
        else button.remove_css_class('shot-on');
        let tip = `${c.label} (A)`;
        if (chosen !== saved) tip += `\n${audioChoice(saved).label} is not available: ${avail[saved]}`;
        button.set_tooltip_text(tip);
        // Screenshot mode: in its place, but invisible and out of reach.
        button.set_opacity(inVideo ? 1 : 0);
        button.set_can_target(inVideo);
        button.set_can_focus(inVideo);
        button.set_sensitive(inVideo);
        if (!inVideo) menu.popdown();
        syncing = true;
        for (const [id, r] of rows) {
            const reason = avail[id];
            r.check.set_sensitive(!reason);
            r.why.set_label(reason ? capitalize(reason) : '');
            r.why.set_visible(!!reason);
            if (id === chosen && !r.check.get_active()) r.check.set_active(true);
        }
        syncing = false;
    };
    return { button, menu, show };
}

function capitalize(text) {
    return text ? text[0].toUpperCase() + text.slice(1) : text;
}

/** Bring the sound button in line with the saved choice and the last check. */
function refreshAudio() {
    if (!pill) return;
    pill.audio.show(effectiveAudio(settings.audio, audioAvail), cleanAudio(settings.audio), audioAvail, videoMode);
}

/** Bring the pill and every overlay in line with the current opening. */
function refreshUi() {
    const o = open;
    if (!o || !pill) return;
    const { modes, windowRow, hint, snap, videoToggle } = pill;
    // A pick from a previous open (or a since-closed / off-workspace window)
    // must not silently arm Capture: the Core rejects stashed ids, so a
    // stale pick would click through to nothing.
    if (
        pickedWindow !== null &&
        !windowsList.some((w) => w.id === pickedWindow)
    ) {
        pickedWindow = null;
    }
    // Window mode always has a window while there is one; with none left, the tool
    // goes back to Screen mode instead of showing a mode that cannot capture.
    if (mode === 'window') {
        if (!windowsList.length) mode = 'screen';
        else if (pickedWindow === null) pickedWindow = defaultWindow(windowsList);
    }
    if (mode === 'region') ensureRegion(o);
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
        if (mode === m) b.add_css_class('shot-on');
        // GNOME greys Window out when there is no window to take.
        if (m === 'window' && !windowsList.length) {
            b.set_sensitive(false);
            b.set_tooltip_text('No windows on this workspace');
        }
        b.connect('clicked', () => setMode(m));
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
            if (chosen === t.name) b.add_css_class('shot-on');
            b.connect('clicked', () => chooseScreen(t.name, true));
            windowRow.append(b);
        }
    }
    if (mode === 'window') {
        // The windows themselves are the picker (drawWindows). The row names the
        // one that is chosen.
        const name = new Gtk.Label({
            label: windowsList.find((w) => w.id === pickedWindow)?.title ?? '',
            ellipsize: Pango.EllipsizeMode.END,
            max_width_chars: 48,
        });
        name.add_css_class('shot-window-name');
        windowRow.append(name);
    }
    const chosenTarget = targets.find((t) => t.name === chosen);
    // Every mode always has something to capture (captureNow). A recording of a region
    // can be too small (showRect).
    snap.set_sensitive(true);
    snap.reset_property(Gtk.AccessibleProperty.DESCRIPTION);
    // Recording: only with an encoder (run-recorder.sh --probe), else the button
    // says what is missing.
    const canRecord = recorderProbe.state === 'ok';
    if (!canRecord && videoMode) videoMode = false;
    videoToggle.set_sensitive(canRecord);
    if (videoToggle.get_active() !== videoMode) videoToggle.set_active(videoMode);
    videoToggle.set_tooltip_text(
        canRecord
            ? (videoMode ? 'Take a screenshot instead (V)' : 'Record video (V)')
            : recorderProbe.state === 'none'
              ? `Screen recording is not available: ${recorderProbe.detail}`
              : 'Looking for a video encoder');
    if (videoMode) {
        snap.add_css_class('shot-record');
        snap.set_tooltip_text('Start recording (Enter)');
        snap.update_property([Gtk.AccessibleProperty.LABEL], ['Start recording']);
    } else {
        snap.remove_css_class('shot-record');
        snap.set_tooltip_text('Capture (Enter)');
        snap.update_property([Gtk.AccessibleProperty.LABEL], ['Capture']);
    }
    refreshAudio();
    // The Core records one screen, so what is left of a selection across screens is
    // the part on the screen that has most of it.
    if (videoMode && region) {
        const p = partsOf(o, region, region.s)[0];
        if (p) region = { s: region.s, x: p.x, y: p.y, w: p.w, h: p.h };
    }
    hint.set_label(hintText(mode, videoMode, region, several && chosenTarget ? chosenTarget.number : null));
    fitPill();
    // The overlays. Badges, frame and veil only in Screen mode and only with a
    // choice to make: in Region and Window mode they would cover what is being
    // selected.
    const marks = mode === 'screen' && several;
    // A running drag draws its own rectangle (drag-update).
    if (mode === 'region' && region && !dragS) showRect(o, region, region.s, true);
    for (const s of o.screens) {
        const ov = s.ov;
        const isChosen = s.connector !== null && s.connector === chosen;
        ov.badge.set_visible(marks && s.target !== null);
        if (isChosen) ov.badge.add_css_class('shot-badge-chosen');
        else ov.badge.remove_css_class('shot-badge-chosen');
        ov.frame.set_visible(marks && isChosen);
        ov.veil.set_visible(marks && !isChosen);
        if (mode !== 'region' || !region && !dragS) showRubber(ov, false);
        // Region and Window mode draw their own dim, clear inside what is chosen.
        if (mode !== 'screen') ov.win.add_css_class('shot-canvas-dim');
        else ov.win.remove_css_class('shot-canvas-dim');
        ov.canvas.queue_draw();
    }
}

app.connect('activate', () => {
    if (started) {
        // A resident instance that came up without a control channel (e.g. a manual
        // launch before the Core) can't capture; retry now in case the environment is
        // present on this activation.
        if (!channel.ready) channel.open();
        // While recording, the screenshot key stops the recording.
        if (recording) {
            stopRecording();
            return;
        }
        // Ghosted: a capture is landing and closes the tool itself when it has.
        if (open && !visible) return;
        // Still unmapping after a close: this toggle decides whether it opens again
        // once that is done.
        if (!open && closing) {
            reopenWanted = !reopenWanted;
            return;
        }
        // The screenshot key while the tool is open takes the shot, like Enter.
        // Escape and the close button are the ways to cancel.
        if (open) captureNow(open);
        else show();
        return;
    }
    started = true;
    app.hold();
    loadSettings();

    if (!channel.open()) {
        // No control fd means the Core didn't spawn us (a stray manual launch), so we
        // can't capture. The window picker / UI still shows; captures just report the
        // missing channel.
        log('workspace-shot: WORKSPACE_CONTROL_FD unset, so captures are unavailable.');
    }
    workspaces = WorkspacesProxy(Gio.DBus.session, 'org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces');
    // A screen that comes or goes while the tool is open would leave an overlay on a
    // screen that is gone (perhaps the one with the pill and the keyboard) or a screen
    // without one. Close: the next opening reads the screens again.
    Gdk.Display.get_default()?.get_monitors()?.connect('items-changed', () => closeForScreens());
    Gio.DBus.session.signal_subscribe('org.workspacedesktop.Core', 'org.workspacedesktop.Outputs1', 'Changed',
        '/org/workspacedesktop/Outputs', null, Gio.DBusSignalFlags.NONE, () => closeForScreens());

    const css = new Gtk.CssProvider();
    css.load_from_string(`
        window.workspace-shot { background: rgba(10, 12, 16, 0.45); }
        /* The empty frame an overlay paints before it unmaps (closeOverlay). */
        window.workspace-shot.shot-closing { background: none; box-shadow: none; }
        .shot-pill { background: rgba(28, 28, 34, 0.97); border-radius: 18px; padding: 14px 16px;
                     border: 1px solid rgba(255, 255, 255, 0.09);
                     box-shadow: 0 8px 28px rgba(0, 0, 0, 0.45); }
        .shot-pill label { color: #eceaf0; }
        /* The tool's buttons were stock GTK (light grey on the dark pill,
         * unreadable). Same dark pill-button language as the shell popovers:
         * capsule shapes, real contrast, accent on the chosen mode/action,
         * and disabled states that read as disabled rather than broken. */
        .shot-pill button { background: alpha(currentColor, 0.1); color: #eceaf0; border: none;
                            box-shadow: none; border-radius: 99px; padding: 6px 14px;
                            min-height: 0; text-shadow: none; }
        .shot-pill button:hover { background: alpha(currentColor, 0.18); }
        /* The chosen mode, screen and window, and toggles that are on, in the
         * shell's accent (@workspace_accent from workspace-theme), with text that reads
         * on it (@workspace_accent_fg: black on a pale accent). Its own class, not
         * .suggested-action: workspace-theme's accent rule for that class sits at a
         * higher priority and would hide the hover state. */
        .shot-pill button:checked, .shot-pill button.shot-on {
                       background: @workspace_accent; color: @workspace_accent_fg; }
        .shot-pill button:checked label, .shot-pill button.shot-on label { color: @workspace_accent_fg; }
        .shot-pill button:checked:hover, .shot-pill button.shot-on:hover {
                       background: mix(@workspace_accent, #ffffff, 0.12); }
        .shot-pill button:disabled { background: alpha(#eceaf0, 0.04); color: alpha(#eceaf0, 0.35); }
        /* GNOME-style shutter: a white circle in a ring of the accent. */
        .shot-pill button.shot-shutter { min-width: 40px; min-height: 40px; padding: 0;
                       background: #ffffff; border-radius: 99px;
                       box-shadow: 0 0 0 3px @workspace_accent; margin: 2px 10px; }
        .shot-pill button.shot-shutter:hover { background: mix(#ffffff, @workspace_accent, 0.18); }
        .shot-pill button.shot-shutter:focus-visible { outline: 2px solid @workspace_accent; outline-offset: 4px; }
        /* Record mode: GNOME's red shutter. */
        .shot-pill button.shot-shutter.shot-record { background: #e01b24;
                       box-shadow: 0 0 0 3px rgba(224, 27, 36, 0.35); }
        .shot-pill button.shot-shutter.shot-record:hover { background: #f02b34; }
        .shot-pill button.shot-shutter:disabled { background: alpha(#ffffff, 0.25);
                       box-shadow: 0 0 0 3px rgba(255, 255, 255, 0.12); }
        /* Small round icon buttons (close, cursor, record). */
        .shot-pill button.shot-icon { min-width: 28px; min-height: 28px; padding: 5px;
                       background: alpha(currentColor, 0.08); }
        .shot-pill button.shot-icon:hover { background: alpha(currentColor, 0.16); }
        /* Icon toggles that are on. The rule above would otherwise keep the grey
         * background under the accent's text colour. */
        .shot-pill button.shot-icon:checked { background: @workspace_accent; color: @workspace_accent_fg; }
        .shot-pill button.shot-icon:checked:hover { background: mix(@workspace_accent, #ffffff, 0.12); }
        /* The capture row's circles: width and height set here, with no padding
         * and no border, so no state and no theme rule can make them uneven. The
         * shutter is the bigger circle. */
        .shot-pill button.shot-round { padding: 0; border: none; border-radius: 50%;
                       min-width: 34px; min-height: 34px; -gtk-icon-size: 16px; }
        .shot-pill button.shot-round.shot-shutter { min-width: 42px; min-height: 42px; }
        /* The sound button while it records sound: the accent, like a toggle that is on. */
        .shot-pill button.shot-icon.shot-on { background: @workspace_accent; color: @workspace_accent_fg; }
        .shot-pill button.shot-icon.shot-on:hover { background: mix(@workspace_accent, #ffffff, 0.12); }
        /* The sound menu, in the pill's colours. */
        .shot-pill popover.shot-audio-menu > contents { background: rgba(28, 28, 34, 0.98);
                       border-radius: 14px; padding: 6px; border: 1px solid rgba(255, 255, 255, 0.09);
                       box-shadow: 0 8px 28px rgba(0, 0, 0, 0.45); }
        .shot-pill popover.shot-audio-menu > arrow { background: rgba(28, 28, 34, 0.98);
                       border: 1px solid rgba(255, 255, 255, 0.09); }
        .shot-audio-menu checkbutton { padding: 7px 12px 7px 8px; border-radius: 10px; }
        .shot-audio-menu checkbutton:hover { background: alpha(#eceaf0, 0.08); }
        .shot-audio-menu checkbutton check { background: alpha(#eceaf0, 0.1); color: transparent;
                       border: none; box-shadow: none; }
        .shot-audio-menu checkbutton check:checked { background: @workspace_accent; color: @workspace_accent_fg; }
        .shot-audio-menu checkbutton:disabled { opacity: 0.5; }
        .shot-audio-menu image { color: #eceaf0; }
        .shot-pill .shot-audio-menu label.shot-audio-why { font-size: 11px; color: alpha(#eceaf0, 0.6); }
        .shot-pill button.shot-close { background: transparent; padding: 4px; margin: 0; }
        .shot-pill button.shot-close:hover { background: alpha(currentColor, 0.14); }
        .shot-pill .shot-screen-number { font-weight: 800; font-feature-settings: "tnum"; }
        .shot-hint { color: rgba(230, 230, 234, 0.7); font-size: 12px; font-feature-settings: "tnum"; }
        .shot-pill .shot-window-name { font-weight: 600; }
        /* Region and Window mode: the canvas draws the dim and the selection in the accent
         * (drawSelection reads this colour), so the window's own dim is off. */
        .shot-canvas { color: @workspace_accent; }
        /* A selection too small to record, and the note that says so, in the red the
         * GTK theme has for errors. */
        .shot-canvas.shot-too-small { color: @error_color; }
        .shot-limit { background: @error_color; color: #ffffff; border-radius: 99px;
                      padding: 4px 12px; font-size: 12px; font-weight: 700;
                      font-feature-settings: "tnum"; }
        window.workspace-shot.shot-canvas-dim { background: none; }
        /* Screen mode on several screens: the chosen one is framed in the accent,
         * the others sit under a veil. */
        .shot-chosen { border: 4px solid @workspace_accent; }
        .shot-veil { background-color: rgba(0, 0, 0, 0.45); }
        /* The number badges, drawn like the identify badges in Settings > Displays
         * (identify-* in workspace-settings/style.css), with the chosen screen's in the
         * accent. */
        .identify-badge { background-color: rgba(0, 0, 0, 0.82); color: #ffffff;
                          border-radius: 28px; padding: 26px 40px;
                          border: 2px solid alpha(#ffffff, 0.16); }
        .identify-badge.shot-badge-chosen { background-color: alpha(@workspace_accent, 0.92);
                          color: @workspace_accent_fg; border-color: alpha(#ffffff, 0.32); }
        .identify-number { font-size: 5.5em; font-weight: 800; font-feature-settings: "tnum";
                           line-height: 1.0; }
        .identify-name { font-size: 1.05em; font-weight: 600; opacity: 0.78; padding-top: 6px; }
        /* The stop control while recording (indicator.js). */
        ${INDICATOR_CSS}
    `);
    const display = Gdk.Display.get_default();
    if (display) {
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib }, { translucent: true, unblurred: true });

    if (!ARGV.includes('--start-hidden')) show();
});

// runAsync, not run: this module has a top-level await, and under a blocking run()
// no promise would ever settle. openSaved() imports a module with one.
await app.runAsync([system.programInvocationName]);
