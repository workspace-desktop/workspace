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
import { installUserTheme } from '../the-theme/theme.js';
import { ControlChannel, ControlQueue } from './control.js';
import {
    captureTargets,
    dragRect,
    homeTarget,
    planOverlays,
    regionToGlobal,
    regionToPixels,
    screenCapture,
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
function controlRequest(line, cb, wanted) {
    control.request(line, cb, wanted);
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
// The current opening, from show() to hide(), or null while the tool is closed.
// It holds the overlays and acts as the generation guard: every timer and reply
// that belongs to an opening compares its own against this one and does nothing
// once a different opening (or none) is current.
let open = null;
let visible = false; // open and taking input; false while ghosted for a capture
let mode = 'screen'; // screen | window | region
let targets = []; // the screens that can be captured, numbered, from Outputs1.GetState
let chosen = null; // connector of the screen Screen mode captures
let chosenByUser = false; // a click or a key chose it, so the pointer no longer does
let region = null; // { ov, x, y, w, h } in the overlay's window coordinates
let dragOv = null; // the overlay a region drag is running on
let pickedWindow = null;
let windowsList = []; // Windows1 snapshot for the window picker
let activeWs = 0; // only active-workspace windows are on screen to capture
let workspaces = null;

// FREEZE-AT-OPEN: the moment the tool opens, every screen is captured while its
// overlay is still transparent, and the frame is shown as that overlay's
// background. The screens the user reacted to are the screens they shoot, even if
// reality moves on (user report: "freeze immediately so you don't miss
// something"). Screen and region captures serve from the frozen frames; window
// capture stays live (it re-renders the chosen window on demand).

// Freezes that may be on their way at once. The Core's PNG writer queues two
// frames and drops any more (screenshot.rs, write_png), so a third screen waits
// until one of the first two has landed or been given up.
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

/** The overlay stops waiting for its frozen frame and shows the live screen, dimmed. */
function showLive(ov) {
    ov.state = 'live';
    if (ov.opening === open && visible) ov.win.set_opacity(1);
}

function installFreeze(ov, path) {
    ov.freezePath = path;
    ov.state = 'frozen';
    try {
        ov.picture.set_filename(path);
        ov.picture.set_visible(true);
    } catch (e) {
        logError(e, 'the-shot: could not display the frozen frame');
    }
    ov.win.set_opacity(1);
}

function startFreezes(o) {
    // An overlay that cannot freeze (see makeOverlay) shows the live screen now.
    for (const ov of o.overlays) if (ov.state === 'live') showLive(ov);
    o.freezeQueue = o.overlays.filter((ov) => ov.state === 'pending');
    if (!channel.ready) {
        // No channel: show the live, dimmed UI as before.
        for (const ov of o.freezeQueue) showLive(ov);
        o.freezeQueue = [];
        return;
    }
    pumpFreezes(o);
}

function pumpFreezes(o) {
    while (o === open && visible && o.freezesPending < MAX_PENDING_FREEZES && o.freezeQueue.length) {
        const ov = o.freezeQueue.shift();
        if (ov.state !== 'pending') continue;
        o.freezesPending += 1;
        requestFreeze(o, ov);
    }
}

function requestFreeze(o, ov) {
    // Still wanted: this opening is current, not ghosted, and the overlay has not
    // given up on its frame.
    const wanted = () => o === open && visible && ov.state === 'pending';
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
    // clicks, until the control request timed out.
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => {
        if (!replied && wanted()) {
            showLive(ov);
            settle();
        }
        return GLib.SOURCE_REMOVE;
    });
    const name = `freeze-${GLib.get_monotonic_time()}`;
    controlRequest(`FULL ${ov.connector} ${name}`, (path, err) => {
        replied = true;
        if (err || !path) {
            if (wanted()) showLive(ov);
            settle();
            return;
        }
        // On its way: Capture may take it from here (captureNow, screenCapture).
        if (wanted()) ov.pendingPath = path;
        let ticks = 0;
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 100, () => {
            if (!wanted()) {
                // Closed, ghosted for a capture, or gone live meanwhile. A frame
                // Capture took is collect()'s to move; any other is not wanted.
                if (ov.takenPath !== path) reapLater(path);
                if (ov.pendingPath === path) ov.pendingPath = null;
                settle();
                return GLib.SOURCE_REMOVE;
            }
            if (GLib.file_test(path, GLib.FileTest.EXISTS)) {
                ov.pendingPath = null;
                installFreeze(ov, path);
                settle();
                return GLib.SOURCE_REMOVE;
            }
            if (++ticks > 20) {
                ov.pendingPath = null;
                showLive(ov); // 2 s without a frame: degrade to the live UI
                reapLater(path);
                settle();
                return GLib.SOURCE_REMOVE;
            }
            return GLib.SOURCE_CONTINUE;
        });
    }, wanted);
}

// A region capture cropped CLIENT-SIDE from that screen's frozen frame
// (physical-pixel exact: regionToPixels scales by the frame's size over the window's).
function cropFromFreeze(o, r) {
    const ov = r.ov;
    try {
        const pb = GdkPixbuf.Pixbuf.new_from_file(ov.freezePath);
        const c = regionToPixels(
            r,
            { w: ov.win.get_width(), h: ov.win.get_height() },
            { w: pb.get_width(), h: pb.get_height() }
        );
        const out = GLib.build_filenamev([
            GLib.path_get_dirname(ov.freezePath),
            `area-${GLib.get_monotonic_time()}.png`,
        ]);
        pb.new_subpixbuf(c.x, c.y, c.w, c.h).savev(out, 'png', [], []);
        // The crop is saved: the big full-frame source must not linger in the
        // private dir (one per region shot adds up; Sol review).
        dropFile(ov.freezePath);
        ov.freezePath = null;
        ghost();
        collect(o, out, ov.target);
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

function show() {
    if (open || !started) return;
    region = null;
    dragOv = null;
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
    const o = {
        overlays: [],
        freezeQueue: [],
        freezesPending: 0,
        pointerSeen: false,
        refresh: () => {},
        snap: null,
    };
    open = o;
    visible = true;
    try {
        buildOverlays(o);
    } catch (e) {
        // Half an opening (no pill, no keyboard) would only block input.
        logError(e, 'the-shot: could not build the overlays');
        hide();
        return;
    }
    refreshWindows(() => {
        if (o === open) o.refresh();
    });
    o.refresh();
    // Present TRANSPARENT: the freeze captures render while each overlay is a
    // no-op buffer, so the tool never photobombs its own frozen frames. An overlay
    // turns opaque when its frame lands, or when it gives up and shows live.
    for (const ov of o.overlays) {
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
    dragOv = null;
    for (const ov of o.overlays) {
        if (ov.freezePath) {
            dropFile(ov.freezePath);
            ov.freezePath = null;
        }
        // Dropping the paintable frees the frozen frame (a full-screen texture,
        // ~14 MB per screen at 1440p) now, whatever still holds the widget.
        ov.picture.set_paintable(null);
        ov.win.destroy();
    }
    o.overlays = [];
    o.freezeQueue = [];
    // A crop's pixbuf is a JS-owned object and lives until the next garbage
    // collection, which an idle resident process may not run for a long time.
    GLib.idle_add(GLib.PRIORITY_LOW, () => {
        system.gc();
        return GLib.SOURCE_REMOVE;
    });
}

// Invisible but still mapped: the compositor denies set_selection from a
// non-focused client, so the home overlay must keep its keyboard focus until the
// capture lands on the clipboard. Fully transparent, so it can't photobomb.
function ghost() {
    if (!open) return;
    visible = false;
    for (const ov of open.overlays) {
        ov.win.set_opacity(0);
        ov.win.set_sensitive(false);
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

// How long collect() waits for a capture to land. The Core's PNG writer works
// through its queue in order, so a capture asked for right after opening waits for
// up to two freezes to be written first: on a slow machine with 4K screens that is
// a few seconds.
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

// Capture with the UI ghosted first (transparent, still mapped): the overlays
// must not photobomb, but unmapping would drop keyboard focus and the
// compositor denies clipboard writes from a non-focused client. collect()
// finishes the hide once the clipboard is set. The Core renders on demand, so
// a short settle delay is enough. `request(name)` builds the control line.
function capture(o, request, screen) {
    ghost();
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 200, () => {
        if (o !== open) return GLib.SOURCE_REMOVE;
        const name = `shot-${GLib.get_monotonic_time()}`;
        controlRequest(request(name), (path, err) => {
            if (o !== open) {
                if (path) reapLater(path);
                return;
            }
            if (err) {
                logError(new Error(err), 'the-shot: capture failed');
                hide();
                return;
            }
            collect(o, path, screen);
        });
        return GLib.SOURCE_REMOVE;
    });
}

function captureNow(o) {
    if (o !== open || !visible) return;
    if (mode === 'screen') {
        const screen = targets.find((t) => t.name === chosen) ?? null;
        const src = screenCapture(o.overlays, chosen);
        if (src.freeze) {
            // The chosen screen's frozen frame IS the capture: collect it directly.
            const p = src.freeze.freezePath;
            src.freeze.freezePath = null; // collect() moves it; hide must not delete it
            ghost();
            collect(o, p, screen);
        } else if (src.pending) {
            // Its frame is on the way (Enter right after opening): wait for that one.
            // It was rendered while the overlays were transparent, and a new capture
            // would only queue behind the freezes in the Core's PNG writer.
            const p = src.pending.pendingPath;
            src.pending.pendingPath = null;
            src.pending.takenPath = p; // the freeze poll leaves this file alone
            ghost();
            collect(o, p, screen);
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
        if (!(r.ov.freezePath && cropFromFreeze(o, r))) {
            // Live AREA takes global layout coordinates: this screen's origin plus
            // the offset on it.
            const g = regionToGlobal(r.ov.origin, r);
            capture(o, (name) => `AREA ${g.x} ${g.y} ${g.w} ${g.h} ${name}`, r.ov.target);
        }
    }
}

/** Make `name` the screen Screen mode captures. The pointer only sets the default. */
function chooseScreen(name, byUser) {
    if (!name || !open) return;
    if (byUser) chosenByUser = true;
    else if (chosenByUser) return;
    chosen = name;
    open.refresh();
}

function onKey(o, keyval) {
    // A ghosted overlay still holds the keyboard mid-capture; a stray Enter must
    // not fire a second capture into the same flow.
    if (o !== open || !visible) return false;
    if (keyval === Gdk.KEY_Escape) {
        hide();
        return true;
    }
    if (keyval === Gdk.KEY_Return && o.snap?.get_sensitive()) {
        captureNow(o);
        return true;
    }
    // 1 to 9 choose the screen with that number on its badge.
    if (mode === 'screen' && targets.length > 1 && keyval >= Gdk.KEY_1 && keyval <= Gdk.KEY_9) {
        const t = targetByNumber(targets, keyval - Gdk.KEY_0);
        if (t) {
            chooseScreen(t.name, true);
            return true;
        }
    }
    return false;
}

/**
 * The overlay for one screen: a fullscreen layer surface pinned to `monitor`,
 * showing that screen's frozen frame, its number badge, and in Screen mode a frame
 * or a veil saying whether it is the chosen one. The home overlay also carries the
 * control pill. With no monitor (GTK named none of them, or the output list did not
 * load) the Core places it, on the primary.
 */
function makeOverlay(o, target, monitor, home, layered) {
    const ov = {
        opening: o,
        target,
        home,
        connector: target?.name ?? null,
        origin: target ? { x: target.x, y: target.y } : null,
        state: 'pending', // pending | frozen | live
        freezePath: null, // the frozen frame, once it has landed
        pendingPath: null, // the frozen frame while the Core is still writing it
        takenPath: null, // a pending frame Capture took over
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

    const overlay = new Gtk.Overlay();
    // Base layer: the frozen frame (hidden until it lands). COVER keeps it
    // pixel-aligned with the screen it replaces; input passes through.
    const picture = new Gtk.Picture({
        visible: false,
        can_target: false,
        content_fit: Gtk.ContentFit.COVER,
    });
    overlay.set_child(picture);
    // Screen mode with several screens: a veil over the screens not chosen.
    const veil = new Gtk.Box({ visible: false, can_target: false });
    veil.add_css_class('shot-veil');
    overlay.add_overlay(veil);
    // A Fixed so the region rectangle can be positioned freely. It also takes the
    // presses: choose this screen, or drag a region on it.
    const canvas = new Gtk.Fixed();
    overlay.add_overlay(canvas);
    const rubber = new Gtk.Box({ visible: false });
    rubber.add_css_class('shot-region');
    canvas.put(rubber, 0, 0);
    // Screen mode with several screens: an accent frame around the chosen one.
    const frame = new Gtk.Box({ visible: false, can_target: false });
    frame.add_css_class('shot-chosen');
    overlay.add_overlay(frame);
    // The screen's number, as Settings → Displays shows it. It is part of the
    // overlay, so it is transparent whenever a capture renders and never in a
    // picture.
    let badge = null;
    if (target) {
        badge = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 2,
            halign: Gtk.Align.CENTER,
            valign: Gtk.Align.CENTER,
            visible: false,
            can_target: false,
        });
        badge.add_css_class('identify-badge');
        const num = new Gtk.Label({ label: `${target.number}` });
        num.add_css_class('identify-number');
        badge.append(num);
        const name = new Gtk.Label({ label: target.label });
        name.add_css_class('identify-name');
        badge.append(name);
        overlay.add_overlay(badge);
    }
    if (home) overlay.add_overlay(buildPill(o));
    win.set_child(overlay);
    Object.assign(ov, { win, picture, veil, canvas, rubber, frame, badge });

    // Screen mode: a press anywhere on this screen chooses it. Region mode: a drag
    // draws the region here, clamped to this screen.
    const drag = new Gtk.GestureDrag();
    let sx = 0;
    let sy = 0;
    const rectFor = (dx, dy) =>
        dragRect(sx, sy, dx, dy, canvas.get_width(), canvas.get_height());
    drag.connect('drag-begin', (_g, x, y) => {
        if (o !== open || !visible) return;
        if (mode === 'screen') {
            chooseScreen(ov.connector, true);
            return;
        }
        if (mode !== 'region') return;
        sx = x;
        sy = y;
        region = null;
        dragOv = ov;
        o.refresh();
        canvas.move(rubber, x, y);
        rubber.set_size_request(1, 1);
        rubber.set_visible(true);
    });
    drag.connect('drag-update', (_g, dx, dy) => {
        if (o !== open || mode !== 'region' || dragOv !== ov) return;
        const r = rectFor(dx, dy);
        canvas.move(rubber, r.x, r.y);
        rubber.set_size_request(Math.max(1, r.w), Math.max(1, r.h));
    });
    drag.connect('drag-end', (_g, dx, dy) => {
        if (o !== open || mode !== 'region' || dragOv !== ov) return;
        dragOv = null;
        const r = rectFor(dx, dy);
        region = r.w < 4 || r.h < 4 ? null : { ov, ...r };
        o.refresh();
    });
    canvas.add_controller(drag);

    // The first screen the pointer turns up on is the default choice, until the
    // user picks one. Only the first: moving over to the pill on another screen
    // must not change it.
    const motion = new Gtk.EventControllerMotion();
    motion.connect('enter', () => {
        if (o !== open || !visible || o.pointerSeen) return;
        o.pointerSeen = true;
        chooseScreen(ov.connector, false);
    });
    win.add_controller(motion);

    const keys = new Gtk.EventControllerKey();
    keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
    keys.connect('key-pressed', (_c, keyval) => onKey(o, keyval));
    win.add_controller(keys);
    win.connect('close-request', () => {
        if (o === open) hide();
        return true;
    });

    if (!layered) {
        // An ordinary window, not a fullscreen overlay: a frozen frame would not
        // line up with anything, so it shows the live screen.
        ov.state = 'live';
    } else if (!ov.connector) {
        // No output list, so no name for this screen yet. The surface learns it once
        // mapped. Without a name a freeze could be of the wrong screen (the one under
        // the pointer, shown here sideways if it is a portrait one), so this overlay
        // stays live and only learns where it is, for the captures.
        ov.state = 'live';
        win.connect('realize', () => {
            win.get_surface()?.connect('enter-monitor', (_s, mon) => {
                if (o !== open) return;
                ov.connector = mon.get_connector() ?? null;
                const g = mon.get_geometry();
                ov.origin = { x: g.x, y: g.y };
                if (ov.connector && !chosen) chosen = ov.connector;
                o.refresh();
            });
        });
    }
    return ov;
}

function buildOverlays(o) {
    let layered = false;
    try {
        layered = !!LayerShell && LayerShell.is_supported();
    } catch (e) {
        layered = false;
    }
    const plans = layered ? planOverlays(targets, gdkMonitors()) : [];
    if (plans.length) {
        for (const p of plans) o.overlays.push(makeOverlay(o, p.target, p.monitor, p.home, true));
    } else {
        o.overlays.push(makeOverlay(o, homeTarget(targets), null, true, layered));
    }
}

/** The control pill on the home overlay. Sets o.refresh and o.snap. */
function buildPill(o) {
    const pill = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 10,
        halign: Gtk.Align.CENTER,
        valign: Gtk.Align.END,
        margin_bottom: 48,
    });
    pill.add_css_class('shot-pill');

    const header = new Gtk.CenterBox();
    const modes = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER });
    header.set_center_widget(modes);
    const closeBtn = new Gtk.Button({ icon_name: 'window-close-symbolic', valign: Gtk.Align.START });
    closeBtn.add_css_class('shot-close');
    closeBtn.set_tooltip_text('Close (Esc)');
    closeBtn.update_property([Gtk.AccessibleProperty.LABEL], ['Close']);
    closeBtn.connect('clicked', () => {
        if (o === open) hide();
    });
    header.set_end_widget(closeBtn);
    pill.append(header);
    const windowRow = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER });
    pill.append(windowRow);
    const hint = new Gtk.Label({ label: '' });
    hint.add_css_class('shot-hint');
    pill.append(hint);

    const actions = new Gtk.Box({ spacing: 8, halign: Gtk.Align.CENTER });
    pill.append(actions);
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
    snap.connect('clicked', () => captureNow(o));
    actions.append(snap);
    o.snap = snap;
    const videoBtn = new Gtk.Button({ icon_name: 'media-record-symbolic', sensitive: false });
    videoBtn.add_css_class('shot-icon');
    videoBtn.set_tooltip_text('Recording lands with wlr-screencopy (a real capture stream)');
    videoBtn.update_property([Gtk.AccessibleProperty.LABEL], ['Record']);
    actions.append(videoBtn);

    o.refresh = () => {
        if (o !== open) return;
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
                dragOv = null;
                o.refresh();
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
                    o.refresh();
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
        for (const ov of o.overlays) {
            const isChosen = ov.connector !== null && ov.connector === chosen;
            if (ov.badge) {
                ov.badge.set_visible(marks);
                if (isChosen) ov.badge.add_css_class('shot-badge-chosen');
                else ov.badge.remove_css_class('shot-badge-chosen');
            }
            ov.frame.set_visible(marks && isChosen);
            ov.veil.set_visible(marks && !isChosen);
            // The rubber band shows only where the region is or is being drawn, so
            // no uncapturable selection lingers on another screen.
            ov.rubber.set_visible(dragOv === ov || region?.ov === ov);
        }
    };
    return pill;
}

app.connect('activate', () => {
    if (started) {
        // A resident instance that came up without a control channel (e.g. a manual
        // launch before the Core) can't capture; retry now in case the environment is
        // present on this activation.
        if (!channel.ready) channel.open();
        // Ghosted: a capture is landing and closes the tool itself when it has.
        if (open && !visible) return;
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

    const css = new Gtk.CssProvider();
    css.load_from_string(`
        window.theshell-shot { background: rgba(10, 12, 16, 0.45); }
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
