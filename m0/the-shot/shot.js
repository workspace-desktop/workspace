#!/usr/bin/env -S gjs -m
//
// the-shot — the shell's screenshot UI, GNOME-style.
//
// A fullscreen overlay with a small control pill: capture the whole SCREEN, a
// WINDOW (picked from the live Windows1 list), or a REGION (drag a rectangle on the
// dimmed screen). Photos land in ~/Pictures/Screenshots/ with timestamped names.
// The cursor toggle is a stub for now: the nested Core never composites a cursor
// (the host draws it), so captures are cursor-less until the TTY backend's cursor
// plane lands. VIDEO is deferred to wlr-screencopy (a real capture stream).
//
// Capture flow: the Core renders offscreen into its PRIVATE screenshot dir
// (Core1.Screenshot / ScreenshotArea / ScreenshotWindow — fire-and-forget, path
// returned up front), the-shot hides itself first (it must not be in the picture!),
// polls for the file and MOVES it to ~/Pictures/Screenshots.
//
// Process model: unique GApplication (org.theshell.Shot) — first spawn shows, later
// spawns (PrintScreen in the Core, the system-control camera button) toggle the
// resident instance.

import Gtk from 'gi://Gtk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { installUserTheme } from '../the-theme/theme.js';

let _themeMonitor = null; // keeps the theme file watch alive
import system from 'system';

const LayerShell = await import('gi://Gtk4LayerShell')
    .then((m) => m.default)
    .catch(() => null);

// Screenshots go over the PRIVATE control channel (a socket the Core hands us at spawn
// by fd inheritance, THESHELL_CONTROL_FD), never the session bus — so no other app can
// reach the compositor's captures. Line protocol (see the-core/src/control.rs):
//   FULL <name> | AREA <x> <y> <w> <h> <name> | WINDOW <id> <name>  ->  OK <path> | ERR <msg>
let controlOut = null; // Gio.OutputStream
let controlIn = null; // Gio.DataInputStream
let controlConn = null; // kept alive
function initControl() {
    const fdStr = GLib.getenv('THESHELL_CONTROL_FD');
    if (!fdStr) return false;
    const fd = parseInt(fdStr, 10);
    // Guard NaN / stdio: GJS coerces NaN to 0 crossing into C, so an unguarded value
    // would wrap stdin (fd 0) as the "control socket". The Core passes fd 3.
    if (!Number.isInteger(fd) || fd < 3) {
        logError(new Error(`invalid THESHELL_CONTROL_FD: ${fdStr}`), 'the-shot');
        return false;
    }
    try {
        const sock = Gio.Socket.new_from_fd(fd);
        controlConn = sock.connection_factory_create_connection();
        controlOut = controlConn.get_output_stream();
        controlIn = new Gio.DataInputStream({ base_stream: controlConn.get_input_stream() });
        return true;
    } catch (e) {
        logError(e, 'the-shot: control channel unavailable');
        return false;
    }
}
// Tear down the control channel after a fault. The fd is inherited from the Core
// (single fd, not reconnectable), so the streams are simply closed and nulled;
// the next capture then reports "no control channel" and hides cleanly instead
// of reading a stale, desynced reply off a reused stream.
function poisonControl() {
    try { controlConn?.close(null); } catch (e) { /* already gone */ }
    controlConn = null;
    controlOut = null;
    controlIn = null;
}

// One request → one reply. Captures are strictly sequential (user acts, waits), so a
// single outstanding request is fine. cb(path, null) on OK, cb(null, message) on error.
function controlRequest(line, cb) {
    if (!controlOut) return cb(null, 'no control channel');
    // Fire the callback EXACTLY ONCE, and cap the wait: without a deadline, a
    // Core that never replies (wedged serve thread, dropped reply) leaves the
    // capture caller's `hide()` unreached, so the invisible fullscreen ghost
    // overlay keeps blocking ALL input with no recovery (resilience audit).
    let done = false;
    const cancel = new Gio.Cancellable();
    let timeoutId = 0;
    const finish = (path, err) => {
        if (done) return;
        done = true;
        if (timeoutId) { GLib.source_remove(timeoutId); timeoutId = 0; }
        cb(path, err);
    };
    timeoutId = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 10, () => {
        timeoutId = 0;
        cancel.cancel();
        poisonControl(); // prevent a late reply from desyncing the next request
        finish(null, 'control request timed out');
        return GLib.SOURCE_REMOVE;
    });
    try {
        controlOut.write_all(new TextEncoder().encode(`${line}\n`), null);
        controlIn.read_line_async(GLib.PRIORITY_DEFAULT, cancel, (stream, res) => {
            try {
                const [reply] = stream.read_line_finish_utf8(res);
                if (reply === null) return finish(null, 'control channel closed');
                if (reply.startsWith('OK ')) return finish(reply.slice(3), null);
                return finish(null, reply.startsWith('ERR ') ? reply.slice(4) : reply);
            } catch (e) {
                finish(null, e.message);
            }
        });
    } catch (e) {
        finish(null, e.message);
    }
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

let win = null;
let visible = false;
let mode = 'screen'; // screen | window | region
let screens = []; // the outputs we can capture, from Outputs1.GetState
let pickedScreen = null; // connector name, or null for "the screen this tool is on"
let surfaceScreen = null; // connector our surface is on (wl_surface.enter), or null
let freezeWanted = false; // show() asked for a freeze; armed once the screen is known
let showGen = 0; // bumps per show(): a previous opening's fallback timer must stay inert
let region = null; // {x, y, w, h} from the drag
let windowsList = []; // Windows1 snapshot for the window picker
let activeWs = 0; // only active-workspace windows are on screen to capture
let workspaces = null;
let refreshUi = () => {};

// FREEZE-AT-OPEN: the moment the tool opens, a full capture is taken while the
// overlay is still transparent, then displayed as the overlay's background — the
// screen the user reacted to is the screen they shoot, even if reality moves on
// (user report: "freeze immediately so you don't miss something"). Screen and
// region captures serve from the frozen frame; window capture stays live (it
// re-renders the chosen window on demand).
let freezePath = null;
let freezePicture = null; // set once the widget tree exists
let freezeGen = 0; // bumps every show/hide — a reply from an older opening is stale

function discardFreeze() {
    if (freezePath) {
        try {
            Gio.File.new_for_path(freezePath).delete(null);
        } catch (e) { /* already collected/moved */ }
        freezePath = null;
    }
    if (freezePicture) {
        freezePicture.set_visible(false);
        // Hiding keeps the texture; dropping the paintable is what frees the
        // last frozen frame (a full-screen texture, ~14 MB per screen at 1440p)
        // while the tool sits hidden between captures.
        freezePicture.set_paintable(null);
    }
}

function armFreeze() {
    discardFreeze();
    if (!controlOut) {
        win.set_opacity(1); // no channel — show the live/dimmed UI as before
        return;
    }
    // Generation guard: a close+reopen before this reply lands must not let the
    // OLD opening's frame (or its file poll) install itself into the new one —
    // the control stream is strictly one-request-at-a-time, so a stale callback
    // could also consume the new opening's reply (Sol review).
    const gen = ++freezeGen;
    const name = `freeze-${GLib.get_monotonic_time()}`;
    // Reply watchdog: if the Core never answers (channel open but wedged), the
    // overlay must not sit mapped-but-invisible forever — show the live UI
    // (bot review). Gen-guarded so it can't fire into a later opening.
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1500, () => {
        if (gen === freezeGen && visible && !freezePath) win.set_opacity(1);
        return GLib.SOURCE_REMOVE;
    });
    const dropFile = (p) => {
        try {
            Gio.File.new_for_path(p).delete(null);
        } catch (e) { /* not there yet / already gone */ }
    };
    controlRequest(surfaceScreen ? `FULL ${surfaceScreen} ${name}` : `FULL ${name}`, (path, err) => {
        if (gen !== freezeGen) {
            // A newer opening owns the stream; this opening's capture file must
            // not linger in the private dir (bot review).
            if (!err && path) dropFile(path);
            return;
        }
        if (err) {
            if (visible) win.set_opacity(1);
            return;
        }
        let tries = 0;
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 100, () => {
            if (gen !== freezeGen || !visible) {
                dropFile(path); // canceled opening: reap the orphan capture
                return GLib.SOURCE_REMOVE;
            }
            if (GLib.file_test(path, GLib.FileTest.EXISTS)) {
                freezePath = path;
                try {
                    freezePicture?.set_filename(path);
                    freezePicture?.set_visible(true);
                } catch (e) {
                    logError(e, 'the-shot: could not display the frozen frame');
                }
                win.set_opacity(1);
                return GLib.SOURCE_REMOVE;
            }
            if (++tries > 20) {
                win.set_opacity(1); // freeze never landed — degrade to the live UI
                return GLib.SOURCE_REMOVE;
            }
            return GLib.SOURCE_CONTINUE;
        });
    });
}

// A region capture cropped CLIENT-SIDE from the frozen frame (physical-pixel
// exact: scale window-logical coords by the capture's actual dimensions).
function captureRegionFromFreeze(r) {
    try {
        const pb = GdkPixbuf.Pixbuf.new_from_file(freezePath);
        const lw = Math.max(1, win.get_width());
        const lh = Math.max(1, win.get_height());
        const sx = pb.get_width() / lw;
        const sy = pb.get_height() / lh;
        let x = Math.round(r.x * sx);
        let y = Math.round(r.y * sy);
        let w = Math.max(1, Math.round(r.w * sx));
        let h = Math.max(1, Math.round(r.h * sy));
        x = Math.min(Math.max(0, x), pb.get_width() - 1);
        y = Math.min(Math.max(0, y), pb.get_height() - 1);
        w = Math.min(w, pb.get_width() - x);
        h = Math.min(h, pb.get_height() - y);
        const sub = pb.new_subpixbuf(x, y, w, h);
        const out = GLib.build_filenamev([
            GLib.path_get_dirname(freezePath),
            `area-${GLib.get_monotonic_time()}.png`,
        ]);
        sub.savev(out, 'png', [], []);
        // The crop is saved — the big full-frame source must not leak in the
        // private dir (one per region shot adds up; Sol review).
        try {
            Gio.File.new_for_path(freezePath).delete(null);
        } catch (e) { /* already gone */ }
        freezePath = null;
        ghost();
        collect(out);
        return true;
    } catch (e) {
        logError(e, 'the-shot: frozen-region crop failed; falling back to live capture');
        return false;
    }
}

function show() {
    if (!win) return;
    region = null;
    try {
        activeWs = workspaces?.ActiveWorkspace ?? 0;
    } catch (e) {
        activeWs = 0;
    }
    // Re-read the screens on every open: a monitor can arrive or leave while the tool
    // is idle in the background, and a picker offering a screen that is gone would
    // capture nothing at all.
    loadScreens();
    if (pickedScreen && !screens.some((o) => o.name === pickedScreen)) pickedScreen = null;
    refreshWindows(() => refreshUi());
    visible = true;
    // Present TRANSPARENT first: the freeze capture renders while our surface is
    // a no-op buffer, so the tool never photobombs its own frozen frame.
    win.set_opacity(0);
    win.set_sensitive(true);
    win.set_visible(true);
    win.present();
    // Freeze once the screen is known (enter-monitor follows the map). A Core that
    // never says which — no wl_surface.enter — gets the unnamed request after 300ms.
    freezeWanted = true;
    if (surfaceScreen) {
        freezeWanted = false;
        armFreeze();
    } else {
        // Per-show generation: a hide + reshow inside these 300ms must not let THIS
        // opening's timer arm the next opening's freeze early — unnamed, and so of
        // the pointer's screen again (review).
        const gen = ++showGen;
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 300, () => {
            if (gen === showGen && freezeWanted && visible) {
                freezeWanted = false;
                armFreeze();
            }
            return GLib.SOURCE_REMOVE;
        });
    }
}
function hide() {
    if (!win) return;
    visible = false;
    freezeWanted = false;
    freezeGen += 1; // invalidate any in-flight freeze reply/poll
    discardFreeze();
    win.set_visible(false);
    win.set_opacity(1);
    win.set_sensitive(true);
}
// Invisible but still mapped: the compositor denies set_selection from a
// non-focused client, so the layer surface must keep its keyboard focus until
// the capture lands on the clipboard. Fully transparent, so it can't photobomb.
function ghost() {
    if (!win) return;
    visible = false;
    win.set_opacity(0);
    win.set_sensitive(false);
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

// Move the Core's private capture to ~/Pictures/Screenshots once it appears (the
// call is fire-and-forget; poll briefly — failure means no file, reason in the
// Core's log).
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

function collect(privatePath) {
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
            hide();
            return GLib.SOURCE_REMOVE;
        }
        if (tries > 20) {
            // Say so on screen, not only in a log nobody has open. Capture is
            // fire-and-forget — the control channel answers with where the file WILL
            // land, so a request that cannot be served (the named screen was unplugged
            // between choosing it and pressing Capture) can only be noticed here, by the
            // file never arriving. Closing silently leaves neither an image nor a reason.
            log('the-shot: capture never appeared (see the Core log)');
            notify(
                'Screenshot failed',
                pickedScreen
                    ? `Nothing was captured. ${pickedScreen} may have been disconnected.`
                    : 'Nothing was captured. The Core log has the reason.'
            );
            hide();
            return GLib.SOURCE_REMOVE;
        }
        return GLib.SOURCE_CONTINUE;
    });
}

// Capture with the UI ghosted first (transparent, still mapped): the overlay
// must not photobomb, but unmapping would drop keyboard focus and the
// compositor denies clipboard writes from a non-focused client. collect()
// finishes the hide once the clipboard is set. The Core renders on demand, so
// a short settle delay is enough.
/**
 * The screens that can be captured, in layout order.
 *
 * Read from the Core's own Outputs1.GetState, the same ungated read path the display
 * settings page uses. Mirrored outputs are dropped: capturing one is capturing the
 * screen it mirrors, under a name that is not on anybody's desk.
 */
function loadScreens() {
    try {
        const proxy = Gio.DBusProxy.new_for_bus_sync(
            Gio.BusType.SESSION, Gio.DBusProxyFlags.NONE, null,
            'org.theshell.Core', '/org/theshell/Outputs', 'org.theshell.Outputs1', null);
        const reply = proxy.call_sync('GetState', null, Gio.DBusCallFlags.NONE, 3000, null);
        const state = JSON.parse(reply.deep_unpack()[0]);
        screens = (state.outputs || [])
            .filter((o) => o && o.name && o.enabled !== false && !o.mirror_of)
            .sort((a, b) => (a.x || 0) - (b.x || 0) || (a.y || 0) - (b.y || 0));
    } catch (e) {
        // No output list: fall back to the single unnamed capture, which is what this
        // tool did before it could name a screen at all.
        screens = [];
    }
}

function capture(kind, arg) {
    ghost();
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 200, () => {
        const name = `shot-${GLib.get_monotonic_time()}`;
        const req =
            kind === 'screen'
                ? // A NAMED screen: the one picked, else the one this tool is on — the
                  // frozen picture the user is looking at. Only a Core that never said
                  // which screen we are on gets the unnamed request (the one under the
                  // pointer — which this tool holds, so it was always the tool's screen
                  // at best and the wrong one at worst).
                  ((pickedScreen ?? surfaceScreen)
                      ? `FULL ${pickedScreen ?? surfaceScreen} ${name}`
                      : `FULL ${name}`)
                : kind === 'window'
                  ? `WINDOW ${arg} ${name}`
                  : `AREA ${arg.x} ${arg.y} ${arg.w} ${arg.h} ${name}`;
        controlRequest(req, (path, err) => {
            if (err) {
                logError(new Error(err), 'the-shot: capture failed');
                hide();
                return;
            }
            collect(path);
        });
        return GLib.SOURCE_REMOVE;
    });
}

app.connect('activate', () => {
    if (win) {
        // A resident instance that came up without a control channel (e.g. a manual
        // launch before the Core) can't capture; retry now in case the environment is
        // present on this activation.
        if (!controlOut) initControl();
        if (visible) hide();
        else show();
        return;
    }
    app.hold();

    if (!initControl()) {
        // No control fd means the Core didn't spawn us (a stray manual launch), so we
        // can't capture. The window picker / UI still shows; captures just report the
        // missing channel.
        log('the-shot: THESHELL_CONTROL_FD unset, so captures are unavailable.');
    }
    workspaces = WorkspacesProxy(Gio.DBus.session, 'org.theshell.Core', '/org/theshell/Workspaces');

    win = new Gtk.ApplicationWindow({ application: app, title: 'Screenshot' });
    if (LayerShell && LayerShell.is_supported()) {
        LayerShell.init_for_window(win);
        LayerShell.set_namespace(win, 'theshell-shot');
        LayerShell.set_layer(win, LayerShell.Layer.OVERLAY);
        for (const e of ['TOP', 'BOTTOM', 'LEFT', 'RIGHT']) {
            LayerShell.set_anchor(win, LayerShell.Edge[e], true);
        }
        // EXCLUSIVE, not ON_DEMAND: this is a modal overlay (typing goes to it,
        // Esc closes it), and the compositor treats only exclusive layers as
        // modal owners of the keyboard. An on-demand layer gets the keyboard when
        // it maps or is clicked and gives it back when a window is clicked — right
        // for a bar or the wallpaper's edit HUD, wrong for a full-screen overlay.
        LayerShell.set_keyboard_mode(win, LayerShell.KeyboardMode.EXCLUSIVE);
        LayerShell.set_exclusive_zone(win, -1);
    }
    // Which screen the surface actually lands on — the Core chooses (the primary),
    // and wl_surface.enter says so after the map. The freeze and the default
    // full-screen capture are of THAT screen: "the screen under the pointer" froze
    // the left portrait monitor while the tool sat on the main one, and showed it
    // there sideways (report).
    win.connect('realize', () => {
        const surface = win.get_surface();
        if (!surface) return;
        surface.connect('enter-monitor', (_s, monitor) => {
            surfaceScreen = monitor.connector ?? null;
            if (freezeWanted && visible) {
                freezeWanted = false;
                armFreeze();
            }
        });
        surface.connect('leave-monitor', () => {
            surfaceScreen = null;
        });
    });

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
        .shot-hint { color: rgba(230, 230, 234, 0.7); font-size: 12px; }
        .shot-region { border: 2px solid rgba(80, 110, 255, 0.95);
                       background: rgba(80, 110, 255, 0.15); }
    `);
    const display = Gdk.Display.get_default();
    if (display) {
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib });
    win.add_css_class('theshell-shot');

    // A Fixed root so the region rectangle can be positioned freely; the pill floats
    // bottom-centre via an overlay.
    const overlay = new Gtk.Overlay();
    // Base layer: the frozen frame (hidden until armFreeze lands it). COVER keeps
    // it pixel-aligned with the screen it replaces; input passes through.
    freezePicture = new Gtk.Picture({
        visible: false,
        can_target: false,
        content_fit: Gtk.ContentFit.COVER,
    });
    const canvas = new Gtk.Fixed();
    overlay.set_child(freezePicture);
    overlay.add_overlay(canvas);
    win.set_child(overlay);

    // The visible drag rectangle (region mode).
    const rubber = new Gtk.Box();
    rubber.add_css_class('shot-region');
    rubber.set_visible(false);
    canvas.put(rubber, 0, 0);

    // --- the control pill --------------------------------------------------------
    const pill = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 10,
        halign: Gtk.Align.CENTER,
        valign: Gtk.Align.END,
        margin_bottom: 48,
    });
    pill.add_css_class('shot-pill');
    overlay.add_overlay(pill);

    const header = new Gtk.CenterBox();
    const modes = new Gtk.Box({ spacing: 6, halign: Gtk.Align.CENTER });
    header.set_center_widget(modes);
    const closeBtn = new Gtk.Button({ icon_name: 'window-close-symbolic', valign: Gtk.Align.START });
    closeBtn.add_css_class('shot-close');
    closeBtn.set_tooltip_text('Close (Esc)');
    closeBtn.update_property([Gtk.AccessibleProperty.LABEL], ['Close']);
    closeBtn.connect('clicked', () => hide());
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
    actions.append(snap);
    const videoBtn = new Gtk.Button({ icon_name: 'media-record-symbolic', sensitive: false });
    videoBtn.add_css_class('shot-icon');
    videoBtn.set_tooltip_text('Recording lands with wlr-screencopy (a real capture stream)');
    videoBtn.update_property([Gtk.AccessibleProperty.LABEL], ['Record']);
    actions.append(videoBtn);

    let pickedWindow = null;
    refreshUi = () => {
        // A pick from a previous open (or a since-closed / off-workspace window)
        // must not silently arm Capture: the Core rejects stashed ids, so a
        // stale pick would click through to nothing.
        if (
            pickedWindow !== null &&
            !windowsList.some((w) => w.id === pickedWindow && w.workspace === activeWs)
        ) {
            pickedWindow = null;
        }
        // Every path that clears region re-enters here — keep the rubber band
        // in sync so no uncapturable selection box lingers on screen.
        if (region === null) rubber.set_visible(false);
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
                rubber.set_visible(false);
                refreshUi();
            });
            modes.append(b);
        }
        for (let c = windowRow.get_first_child(); c; c = windowRow.get_first_child())
            windowRow.remove(c);
        if (mode === 'screen' && screens.length > 1) {
            // A screen picker only when there is a choice to make. On one monitor the
            // row would be a single button that changes nothing.
            for (const o of screens) {
                const make = [o.make, o.model].filter(Boolean).join(' ').trim();
                const b = new Gtk.Button({ label: make || o.name });
                b.set_tooltip_text(`${o.name}${o.primary ? ' (primary)' : ''}`);
                if (pickedScreen === o.name) b.add_css_class('suggested-action');
                b.connect('clicked', () => {
                    // Clicking the chosen screen again clears it, which hands the choice
                    // back to the Core (the screen under the pointer).
                    pickedScreen = pickedScreen === o.name ? null : o.name;
                    refreshUi();
                });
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
        hint.set_label(
            mode === 'region'
                ? region
                    ? `Region: ${region.w}×${region.h}`
                    : 'Drag anywhere on the screen to select a region'
                : mode === 'window'
                  ? 'Pick a window (active workspace only), then Capture'
                  : screens.length > 1
                    ? pickedScreen
                        ? `Captures ${pickedScreen}`
                        : surfaceScreen
                          ? 'Captures this screen — or pick one'
                          : 'Captures the screen under the pointer — or pick one'
                    : 'Captures the whole screen'
        );
        snap.set_sensitive(
            mode === 'screen' ||
                (mode === 'window' && pickedWindow !== null) ||
                (mode === 'region' && region !== null)
        );
    };
    refreshUi();

    snap.connect('clicked', () => {
        if (mode === 'screen') {
            // The frozen frame IS the screen capture — collect it directly.
            if (freezePath) {
                const p = freezePath;
                freezePath = null; // collect() moves it; don't double-delete on hide
                ghost();
                collect(p);
            } else {
                capture('screen');
            }
        } else if (mode === 'window' && pickedWindow !== null) {
            capture('window', pickedWindow);
        } else if (mode === 'region' && region) {
            if (!(freezePath && captureRegionFromFreeze(region))) capture('region', region);
        }
    });

    // --- region drag on the dimmed screen ------------------------------------------
    const drag = new Gtk.GestureDrag();
    let sx = 0;
    let sy = 0;
    drag.connect('drag-begin', (_g, x, y) => {
        if (mode !== 'region') return;
        sx = x;
        sy = y;
        rubber.set_visible(true);
        canvas.move(rubber, x, y);
        rubber.set_size_request(1, 1);
    });
    drag.connect('drag-update', (_g, dx, dy) => {
        if (mode !== 'region') return;
        const x = Math.min(sx, sx + dx);
        const y = Math.min(sy, sy + dy);
        canvas.move(rubber, x, y);
        rubber.set_size_request(Math.max(1, Math.abs(dx)), Math.max(1, Math.abs(dy)));
    });
    drag.connect('drag-end', (_g, dx, dy) => {
        if (mode !== 'region') return;
        region = {
            x: Math.round(Math.min(sx, sx + dx)),
            y: Math.round(Math.min(sy, sy + dy)),
            w: Math.round(Math.abs(dx)),
            h: Math.round(Math.abs(dy)),
        };
        if (region.w < 4 || region.h < 4) region = null;
        refreshUi();
    });
    canvas.add_controller(drag);

    const keys = new Gtk.EventControllerKey();
    keys.set_propagation_phase(Gtk.PropagationPhase.CAPTURE);
    keys.connect('key-pressed', (_c, keyval) => {
        // The ghost window still holds keyboard focus mid-capture; a stray
        // Enter must not fire a second capture into the same flow.
        if (!visible) return false;
        if (keyval === Gdk.KEY_Escape) {
            hide();
            return true;
        }
        if (keyval === Gdk.KEY_Return && snap.get_sensitive()) {
            snap.activate();
            return true;
        }
        return false;
    });
    win.add_controller(keys);
    win.connect('close-request', () => {
        hide();
        return true;
    });

    if (!ARGV.includes('--start-hidden')) show();
});

app.run([system.programInvocationName]);
