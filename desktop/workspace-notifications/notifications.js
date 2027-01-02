#!/usr/bin/env -S gjs -m
//
// workspace-notifications — the shell's notification daemon (fd.o Desktop
// Notifications spec v1.2 subset), component-isolated like everything else:
// its own process, supervised, crash = respawn with no other casualty.
//
//  - Owns org.freedesktop.Notifications: Notify / CloseNotification /
//    GetCapabilities / GetServerInformation, signals NotificationClosed +
//    ActionInvoked. Accepts the deprecated image_path/icon_data spellings.
//  - Toasts: a layer surface anchored top-right, up to 3 stacked; each
//    slides in, expires (5s default; critical never expires), click invokes
//    the default action (else dismisses), per-toast close button. Toasts are
//    on the OVERLAY layer, which shows over a fullscreen window. With
//    notifications.overFullscreen off, normal toasts are on the TOP layer,
//    which a fullscreen window covers, and they play no sound while it does
//    (fullscreen.js). Critical toasts have their own surface, always on
//    OVERLAY, and the other toasts stack below it. Only as many normal
//    toasts show as fit above the bottom of the screen; the rest wait, with
//    their expiry clock stopped, and show as room frees up (fitToasts).
//  - History + DND live here and are served to the shell (the bar's bell
//    widget, the settings page) over org.workspacedesktop.Notifications1: History()
//    (JSON), Dismiss(id), ClearHistory(), DND get/set, signal Changed.
//    DND suppresses toasts (critical breaks through); everything still lands
//    in history. That interface is on its OWN bus name and path
//    (org.workspacedesktop.Notifications, /org/workspacedesktop/Notifications) and refuses
//    callers that are not shell components (authz.js): the fd.o name is
//    public by design — any app that can post a notification can call every
//    method on it — and the history is not.
//
// Layer-surface lifecycle: the toast window is CREATED when the first toast
// appears and DESTROYED when the last one goes, and so is the fit probe. A
// mapped wlr-layer surface must never be set_visible(false): it tears down
// the process's Wayland connection (see workspace-bar's dash notes). A toast window
// can exist unpresented while a fit measures its toasts.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import LayerShell from 'gi://Gtk4LayerShell';
import Cairo from 'cairo';
import { installUserTheme } from '../workspace-theme/theme.js';
import { isShellCaller } from './authz.js';
import { spawnArgvOnCore } from '../workspace-launcher/apps.js';
import {
    MAX_APP_NAME, MAX_SUMMARY, MAX_BODY, clampText, stripTags, iconText, parseActions, IdAllocator,
} from './limits.js';
import { mayReplace, mayClose, IdentityCache } from './identity.js';
import { normalToastsToShow } from './fit.js';
import {
    notificationApp, ruleFor, showsCards, showsOverFullscreen, soundsEnabled, deliveryFor,
} from './rules.js';
import { askCovered } from './fullscreen.js';
import { SeenApps } from './seen-apps.js';
import { SoundPlayer, soundRequest } from './sound.js';

const FDO_XML = `
<node>
  <interface name="org.freedesktop.Notifications">
    <method name="Notify">
      <arg type="s" direction="in" name="app_name"/>
      <arg type="u" direction="in" name="replaces_id"/>
      <arg type="s" direction="in" name="app_icon"/>
      <arg type="s" direction="in" name="summary"/>
      <arg type="s" direction="in" name="body"/>
      <arg type="as" direction="in" name="actions"/>
      <arg type="a{sv}" direction="in" name="hints"/>
      <arg type="i" direction="in" name="expire_timeout"/>
      <arg type="u" direction="out" name="id"/>
    </method>
    <method name="CloseNotification"><arg type="u" direction="in" name="id"/></method>
    <method name="GetCapabilities"><arg type="as" direction="out" name="caps"/></method>
    <method name="GetServerInformation">
      <arg type="s" direction="out" name="name"/>
      <arg type="s" direction="out" name="vendor"/>
      <arg type="s" direction="out" name="version"/>
      <arg type="s" direction="out" name="spec_version"/>
    </method>
    <signal name="NotificationClosed"><arg type="u" name="id"/><arg type="u" name="reason"/></signal>
    <signal name="ActionInvoked"><arg type="u" name="id"/><arg type="s" name="action_key"/></signal>
  </interface>
</node>`;

const SHELL_XML = `
<node>
  <interface name="org.workspacedesktop.Notifications1">
    <method name="History"><arg type="s" direction="out" name="json"/></method>
    <method name="Dismiss"><arg type="u" direction="in" name="id"/></method>
    <method name="MarkRead"/>
    <method name="ClearHistory"/>
    <method name="SetDnd"><arg type="b" direction="in" name="enabled"/></method>
    <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
    <method name="GetApps"><arg type="s" direction="out" name="json"/></method>
    <signal name="Changed"/>
    <signal name="AppsChanged"/>
    <signal name="DndChanged"/>
    <signal name="PreferencesChanged"/>
  </interface>
</node>`;

// The shell interface's own name: a sandbox granted
// `--talk-name=org.freedesktop.Notifications` gets every interface on that
// name, so the shell's must not share it. This is the daemon's application id,
// which GApplication owns on the session bus for as long as the daemon runs —
// nothing more to claim, only an interface to export at the app's object path.
const SHELL_NAME = 'org.workspacedesktop.Notifications';
const SHELL_PATH = '/org/workspacedesktop/Notifications';

const MAX_TOASTS = 3;
// The text as one paragraph. Pango caps a label's lines per paragraph, not in
// total, so line breaks a caller put in any field would make a toast as tall
// as it likes. History keeps the text as it came. The set is every character
// Pango breaks a paragraph or a line on.
const flat = (s) => (typeof s === 'string' ? s.replace(/[\n\v\f\r\u0085\u2028\u2029]+/g, ' ') : '');
// GNOME-style fixed toast width. Without a cap, a WRAPPING GtkLabel reports
// its full unwrapped width as its natural width — a long body ballooned the
// layer surface across the whole screen and the compositor clamped it at the
// output edge, hard-clipping the text (seen on the PR screenshot).
const TOAST_WIDTH = 400;
// The icon or image beside the text, in logical pixels. Decoded at this size,
// so a bigger value costs memory per toast.
const TOAST_ICON_SIZE = 40;
// Line caps for the toast body. With Cantarell 11 and the title at its two
// lines, a toast is 154 px tall with a three-line body and no actions, and
// 191 px with a two-line body and an action row. Three stacked toasts with
// actions take about 600 px of height, so a screen that is 614 logical px
// tall (768 px at 125 %) has no room left for a bar; there the third one
// waits until one of the first two goes (fitToasts).
const BODY_LINES = 3;
const BODY_LINES_ACTIONS = 2;
const MAX_HISTORY = 50;
const DEFAULT_TIMEOUT_MS = 5000;
const URGENCY_CRITICAL = 2;

// Changed is sent at most once per this many ms: the first change starts the
// wait, and one signal at its end covers every change made during it. The bar
// re-reads the whole history on every Changed.
const CHANGED_COALESCE_MS = 100;

const ids = new IdAllocator();
// Who is calling Notify and CloseNotification: the caller's sandbox identity
// (identity.js), read once per connection.
const identities = new IdentityCache();
const history = []; // newest first: {id, app, summary, body, iconName, urgency, when, actions:[{key,label}], unread}
// id -> {sender, identity, app}: the unique bus name that last posted it, that
// caller's identity and the app_name it gave (cut to MAX_APP_NAME). Decides
// who may replace or close it (mayReplace and mayClose in identity.js). Kept
// apart from the entries so the history JSON does not carry them; pruned to
// the ids still on screen or in history. The crash notice has none, so no app
// can replace or close it.
const owners = new Map();
let dnd = false;
let notificationConfig = {};
let alertSound;
let preferencesJson;
let apps;
const soundPlayer = new SoundPlayer({
    soundTheme: () => {
        try {
            return Gtk.Settings.get_default()?.gtk_sound_theme_name || 'freedesktop';
        } catch (e) {
            return 'freedesktop';
        }
    },
});

function reloadNotificationConfig(doc) {
    const next = JSON.stringify([doc.notifications, doc.shell?.alertSound]);
    if (next === preferencesJson) return;
    preferencesJson = next;
    notificationConfig = doc.notifications ?? {};
    alertSound = doc.shell?.alertSound;
    setNormalLayer(showsOverFullscreen(notificationConfig) ? LayerShell.Layer.OVERLAY : LayerShell.Layer.TOP);
    if (!soundsEnabled(notificationConfig, alertSound)) soundPlayer.stop();
    // Cards of an app the user just turned off go too, also those that wait.
    closeToasts((t) => !showsCards(ruleFor(notificationConfig, t.appKey)), 1);
    if (shellImpl?.get_connection()) shellImpl.emit_signal('PreferencesChanged', null);
}

let fdoImpl = null;
let shellImpl = null;

// ---- toast surface ---------------------------------------------------------------------

// Two stacks, each its own layer surface, normal toasts and critical ones (see
// the header). Each surface is created with its first toast and destroyed with
// its last. The config sets the normal stack's layer.
const stacks = {
    normal: { win: null, box: null, layer: LayerShell.Layer.OVERLAY },
    critical: { win: null, box: null, layer: LayerShell.Layer.OVERLAY },
};
// id -> { widget, appKey, timer, critical, shown, remainingMs, since }, in arrival
// order. A toast is in here from Notify until it closes, whether it is on
// screen (shown) or waiting for room (see fitToasts). remainingMs is what is
// left of its expiry (0: sticky), counted only while it is shown; since is
// when its timer last started.
const liveToasts = new Map();

const TOAST_MARGIN = 12;
const TOAST_SPACING = 8;

function ensureToastWindow(stack) {
    if (stack.win) return;
    const win = new Gtk.Window({ application: app });
    LayerShell.init_for_window(win);
    LayerShell.set_namespace(win, 'workspace-notifications');
    LayerShell.set_layer(win, stack.layer);
    LayerShell.set_anchor(win, LayerShell.Edge.TOP, true);
    LayerShell.set_anchor(win, LayerShell.Edge.RIGHT, true);
    LayerShell.set_margin(win, LayerShell.Edge.TOP, TOAST_MARGIN);
    LayerShell.set_margin(win, LayerShell.Edge.RIGHT, TOAST_MARGIN);
    LayerShell.set_exclusive_zone(win, 0); // never push windows around
    win.add_css_class('workspace-toasts');
    stack.box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: TOAST_SPACING });
    win.set_child(stack.box);
    // A theme or font change makes the toasts taller or shorter.
    win.connect('realize', () => win.get_surface()?.connect('notify::height', scheduleFit));
    stack.win = win;
    // Presented by fitToasts once a toast is on it: the window is also where
    // waiting toasts are measured, and it may turn out that none fits.
}

function maybeDropToastWindow(stack) {
    const critical = stack === stacks.critical;
    if (!stack.win || [...liveToasts.values()].some((t) => t.shown && t.critical === critical)) return;
    const w = stack.win;
    stack.win = null;
    stack.box = null;
    w.destroy();
}

// A surface that a fullscreen window covers gets no frame callbacks, so GTK would
// never commit a new layer for it. The stack gets a new window instead, which the
// fit that follows fills.
function setNormalLayer(layer) {
    const stack = stacks.normal;
    if (stack.layer === layer) return;
    stack.layer = layer;
    if (!stack.win) return;
    for (let card = stack.box.get_first_child(); card; card = stack.box.get_first_child()) stack.box.remove(card);
    stack.win.destroy();
    stack.win = null;
    stack.box = null;
}

// The height the critical stack takes above the normal one, gap included.
function criticalOffset() {
    // A window whose last toast just closed is dropped later in the same fit:
    // it takes no room now.
    if (!stacks.critical.win || !stacks.critical.box?.get_first_child()) return 0;
    // The surface gets its natural width (it is anchored to one side only),
    // and its wrapped labels make the height depend on that width.
    const win = stacks.critical.win;
    const [, width] = win.measure(Gtk.Orientation.HORIZONTAL, -1);
    const [, height] = win.measure(Gtk.Orientation.VERTICAL, width);
    return height + TOAST_SPACING;
}

// The normal stack sits under the critical one, as one column.
function placeNormalStack() {
    const win = stacks.normal.win;
    if (!win) return;
    const top = TOAST_MARGIN + criticalOffset();
    if (LayerShell.get_margin(win, LayerShell.Edge.TOP) !== top) LayerShell.set_margin(win, LayerShell.Edge.TOP, top);
}

// ---- fitting the stack on screen -------------------------------------------------------
//
// A toast surface anchored to the top only never learns how much room there
// is below it, and a stack taller than that runs off the bottom of the screen
// (three toasts with actions on 1366x768 at 125 %). The probe is a second
// layer surface, 1 px wide, transparent and on the BACKGROUND layer, anchored
// to the top AND the bottom with the toasts' margins. The compositor sizes it to the
// height left between the bars' exclusive zones on the toasts' screen, minus
// those margins, and sends a new size whenever the screen or the bars change.
// It lives while any toast is shown or waiting, so it is mapped next to the
// toast surfaces and sees the same bars they do.
const fitProbe = { win: null, height: 0 };

function ensureFitProbe() {
    if (fitProbe.win) return;
    const win = new Gtk.Window({ application: app });
    LayerShell.init_for_window(win);
    LayerShell.set_namespace(win, 'workspace-notifications-fit');
    LayerShell.set_layer(win, LayerShell.Layer.BACKGROUND);
    LayerShell.set_anchor(win, LayerShell.Edge.TOP, true);
    LayerShell.set_anchor(win, LayerShell.Edge.BOTTOM, true);
    LayerShell.set_anchor(win, LayerShell.Edge.RIGHT, true);
    LayerShell.set_margin(win, LayerShell.Edge.TOP, TOAST_MARGIN);
    LayerShell.set_margin(win, LayerShell.Edge.BOTTOM, TOAST_MARGIN);
    LayerShell.set_margin(win, LayerShell.Edge.RIGHT, TOAST_MARGIN);
    LayerShell.set_exclusive_zone(win, 0); // the same zone the toasts get
    win.add_css_class('workspace-toast-fit');
    const area = new Gtk.DrawingArea({ width_request: 1, height_request: 1, can_target: false });
    // No clicks on it: the desktop under that column keeps them. Set again
    // after every layout, which runs after GTK's own allocation, because GTK
    // sets the region to the whole window there (as in workspace-shot's badges).
    win.connect('realize', () => {
        const surface = win.get_surface();
        if (!surface) return;
        const passThrough = () => surface.set_input_region(new Cairo.Region());
        passThrough();
        surface.connect_after('layout', passThrough);
    });
    area.connect('resize', (_a, _w, h) => {
        if (fitProbe.win !== win) return;
        if (h === fitProbe.height) return;
        fitProbe.height = h;
        scheduleFit();
    });
    win.set_child(area);
    fitProbe.win = win;
    win.present();
}

function dropFitProbe() {
    const w = fitProbe.win;
    if (!w) return;
    fitProbe.win = null;
    fitProbe.height = 0;
    w.destroy();
}

function startTimer(id, t) {
    if (t.timer || t.remainingMs <= 0) return;
    t.since = GLib.get_monotonic_time();
    t.timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, t.remainingMs, () => {
        t.timer = 0;
        closeToast(id, 1);
        return GLib.SOURCE_REMOVE;
    });
}

// Stops the expiry clock of a toast that goes back to waiting; it resumes
// with what was left when the toast shows again.
function pauseTimer(t) {
    if (!t.timer) return;
    GLib.source_remove(t.timer);
    t.timer = 0;
    const ranMs = (GLib.get_monotonic_time() - t.since) / 1000;
    t.remainingMs = Math.max(1, Math.round(t.remainingMs - ranMs));
}

// Puts `t`'s card into its stack's box right after `after` (null: first).
function placeCard(stack, t, after) {
    ensureToastWindow(stack);
    if (t.widget.get_parent() === stack.box) {
        if (t.widget.get_prev_sibling() !== after) stack.box.reorder_child_after(t.widget, after);
        return;
    }
    stack.box.insert_child_after(t.widget, after);
}

let fitIdle = 0;
function scheduleFit() {
    if (fitIdle) return;
    fitIdle = GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
        fitIdle = 0;
        fitToasts();
        return GLib.SOURCE_REMOVE;
    });
}

// Decides which toasts are on screen. Critical toasts always are. Normal
// toasts show from the oldest on, as many as fit between the critical stack
// and the bottom of the free height; when no critical toast is up, the first
// normal one shows even if it alone is too tall. Runs when a toast arrives or
// goes, and when the probe or a stack surface changes size.
let fitting = false;
let holdFit = false;
function fitToasts() {
    if (fitting || holdFit) return;
    fitting = true;
    try {
        fitToastsNow();
    } finally {
        fitting = false;
    }
}

function fitToastsNow() {
    const entries = [...liveToasts];
    let prev = null;
    for (const [id, t] of entries) {
        if (!t.critical) continue;
        placeCard(stacks.critical, t, prev);
        prev = t.widget;
        t.shown = true;
        startTimer(id, t);
    }
    const normals = entries.filter(([, t]) => !t.critical);
    const keepOne = normals.length === entries.length;
    const shownNow = normals.filter(([, t]) => t.shown).length;
    const free = fitProbe.height > 0 ? fitProbe.height - criticalOffset() : null;
    let heights = normals.map(() => 0);
    if (free !== null && normals.length) {
        // Measured in the stack's own box, where the theme applies.
        prev = null;
        for (const [, t] of normals) {
            placeCard(stacks.normal, t, prev);
            prev = t.widget;
        }
        const width = Math.max(...normals.map(([, t]) => t.widget.measure(Gtk.Orientation.HORIZONTAL, -1)[1]));
        heights = normals.map(([, t]) => t.widget.measure(Gtk.Orientation.VERTICAL, width)[1]);
    }
    const count = normalToastsToShow(heights, free, TOAST_SPACING, keepOne, shownNow);
    prev = null;
    normals.forEach(([id, t], i) => {
        if (i < count) {
            placeCard(stacks.normal, t, prev);
            prev = t.widget;
            t.shown = true;
            startTimer(id, t);
        } else {
            if (t.shown) pauseTimer(t);
            t.shown = false;
            if (t.widget.get_parent()) t.widget.get_parent().remove(t.widget);
        }
    });
    for (const stack of [stacks.critical, stacks.normal]) {
        maybeDropToastWindow(stack);
        if (stack.win && !stack.win.get_visible()) stack.win.present();
    }
    placeNormalStack();
    if (liveToasts.size) ensureFitProbe();
    else dropFitProbe();
}

// An image-path hint (or an absolute app_icon) is any caller's file. The
// decode is bounded before it starts: new_from_file_at_size scales JPEG while
// decoding, but PNG and the rest are decoded at full size first and scaled
// after — a 16k×16k PNG is a gigabyte of transient for a 32 px icon. Bigger
// than a 4K screenshot, or bigger than this on disk, is not an icon.
//
// Everything is checked on the ONE descriptor the decode then reads from: a
// path checked and then reopened by name could be swapped in between for a
// FIFO, a device node or a huge image. The type and size come from
// the open stream; the dimensions and the format come from the decoder's own
// header parse, where set_size also asks it to produce the icon size rather
// than the full image.
const MAX_ICON_FILE_DIM = 4096;
const MAX_ICON_FILE_BYTES = 32 * 1024 * 1024;
const ICON_LOAD_TIMEOUT_MS = 3000;
// Raster, single-frame formats only. An animated GIF or WebP decodes EVERY
// frame into memory behind get_pixbuf(), so the dimension cap would bound one
// frame and not the file; an SVG's outer size says nothing about the rasters
// it embeds or the work it takes to render, and the render runs synchronously
// in write_bytes. A notification icon has no use for either. The
// format is read from the file's own first bytes, HERE, and the loader is
// built for that one decoder: a loader left to sniff for itself has already
// chosen (and may already be running) whichever decoder is installed before
// it says which.
// The image's dimensions from its own header, before any decoder has run:
// a PNG's IHDR is at a fixed offset; a JPEG's SOFn segment is found by walking
// the marker segments in the first chunk. A file whose dimensions cannot be
// read from that chunk is refused. The decoder's size-prepared stays as a
// second opinion, but a decoder that allocates the full frame before scaling
// would already have done so by then.
function headerDims(format, bytes) {
    const b = bytes.get_data();
    const u16 = (i) => (b[i] << 8) | b[i + 1];
    const u32 = (i) => ((b[i] << 24) >>> 0) + (b[i + 1] << 16) + (b[i + 2] << 8) + b[i + 3];
    if (format === 'png') {
        if (b.length < 24 || String.fromCharCode(b[12], b[13], b[14], b[15]) !== 'IHDR') return null;
        return [u32(16), u32(20)];
    }
    // JPEG: FFD8, then segments FF xx [length(2) data]; SOF0..SOF15 minus the
    // DHT/JPG/DAC markers carry [precision(1) height(2) width(2)].
    let i = 2;
    while (i + 4 <= b.length) {
        if (b[i] !== 0xff) return null;
        const marker = b[i + 1];
        if (marker === 0xff) { i += 1; continue; } // fill byte
        if (marker === 0xd8 || (marker >= 0xd0 && marker <= 0xd7) || marker === 0x01) { i += 2; continue; }
        if (marker === 0xd9 || marker === 0xda) return null; // end, or scan data before any SOF
        const len = u16(i + 2);
        if (len < 2) return null;
        const isSof = marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc;
        if (isSof) {
            if (i + 9 > b.length) return null;
            return [u16(i + 7), u16(i + 5)];
        }
        i += 2 + len;
    }
    return null;
}

function sniffIconFormat(bytes) {
    const b = bytes.get_data();
    if (b.length >= 8 && b[0] === 0x89 && b[1] === 0x50 && b[2] === 0x4e && b[3] === 0x47
        && b[4] === 0x0d && b[5] === 0x0a && b[6] === 0x1a && b[7] === 0x0a) return 'png';
    if (b.length >= 3 && b[0] === 0xff && b[1] === 0xd8 && b[2] === 0xff) return 'jpeg';
    return null;
}
// Failed loads name a caller-controlled path in the log. Trimmed, and no more
// than a few a minute: a flood of bogus hints must not turn into a flood of
// log lines.
let iconLogBudget = 5;
let iconLogRefill = 0;
function logIconFailure(path, reason) {
    const now = GLib.get_monotonic_time();
    if (now - iconLogRefill > 60_000_000) { iconLogBudget = 5; iconLogRefill = now; }
    if (iconLogBudget <= 0) return;
    iconLogBudget -= 1;
    const shown = path.length > 120 ? `${path.slice(0, 117)}...` : path;
    log(`workspace-notifications: ignoring image ${shown}: ${reason}${iconLogBudget === 0 ? ' (further image failures muted for a minute)' : ''}`);
}
// Loads in flight, counted from the first stat to the end of the decode. Above
// this many, images are skipped outright and the notification keeps its
// generic icon. This is what bounds a flood of hostile image hints: GIO
// workers (a blocked open(2) cannot be cancelled, so a FIFO swapped in between
// the type check and the open pins one for good, and it keeps its slot), file
// descriptors, decode memory and I/O all stay within four loads' worth.
const MAX_PENDING_LOADS = 4;
let pendingLoads = 0;
Gio._promisify(Gio.File.prototype, 'query_info_async', 'query_info_finish');
Gio._promisify(Gio.File.prototype, 'read_async', 'read_finish');
Gio._promisify(Gio.FileInputStream.prototype, 'query_info_async', 'query_info_finish');
Gio._promisify(Gio.InputStream.prototype, 'read_bytes_async', 'read_bytes_finish');
// Nothing here touches the file on the main loop: a stat, an open or a read on
// a stalled network mount would otherwise hang the daemon with the deadline
// unable to fire. The deadline settles the promise; the worker that
// is stuck stays stuck, which the pending-opens cap keeps bounded.
function loadIconFile(path, size) {
    if (pendingLoads >= MAX_PENDING_LOADS) return Promise.reject(new Error(`${pendingLoads} image loads still in flight; skipping`));
    let timer = 0;
    const timeout = new Promise((_, reject) => {
        timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ICON_LOAD_TIMEOUT_MS, () => {
            timer = 0;
            reject(new Error(`not read within ${ICON_LOAD_TIMEOUT_MS} ms`));
            return GLib.SOURCE_REMOVE;
        });
    });
    return Promise.race([readIconFile(path, size), timeout]).finally(() => {
        if (timer) GLib.source_remove(timer);
    });
}
async function readIconFile(path, size) {
    pendingLoads += 1;
    const cancel = new Gio.Cancellable();
    const deadline = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ICON_LOAD_TIMEOUT_MS, () => {
        cancel.cancel();
        return GLib.SOURCE_REMOVE;
    });
    let stream = null;
    let rejected = null;
    try {
        const file = Gio.File.new_for_path(path);
        // By name first, WITHOUT opening: a FIFO named here would block the open.
        const pre = await file.query_info_async('standard::type', Gio.FileQueryInfoFlags.NONE, GLib.PRIORITY_DEFAULT, cancel);
        if (pre.get_file_type() !== Gio.FileType.REGULAR) throw new Error('not a regular file');
        stream = await file.read_async(GLib.PRIORITY_DEFAULT, cancel);
        // And again on the descriptor the decode reads from: what was opened is
        // what is checked.
        const info = await stream.query_info_async('standard::type,standard::size', GLib.PRIORITY_DEFAULT, cancel);
        if (info.get_file_type() !== Gio.FileType.REGULAR) throw new Error('not a regular file');
        if (info.get_size() > MAX_ICON_FILE_BYTES) throw new Error('larger than an icon should be');
        // The first chunk decides the decoder before any decoder sees a byte.
        const first = await stream.read_bytes_async(65536, GLib.PRIORITY_DEFAULT, cancel);
        const format = sniffIconFormat(first);
        if (!format) throw new Error('not a PNG or JPEG');
        const dims = headerDims(format, first);
        if (!dims) throw new Error(`${format} header unreadable`);
        if (dims[0] <= 0 || dims[1] <= 0 || dims[0] > MAX_ICON_FILE_DIM || dims[1] > MAX_ICON_FILE_DIM) {
            throw new Error(`${dims[0]}x${dims[1]} is larger than an icon should be`);
        }
        const loader = GdkPixbuf.PixbufLoader.new_with_type(format);
        loader.connect('size-prepared', (l, w, h) => {
            if (w > MAX_ICON_FILE_DIM || h > MAX_ICON_FILE_DIM) {
                rejected = `${w}x${h} is larger than an icon should be`;
                l.set_size(1, 1); // decode as little as the loader allows before we stop
                return;
            }
            const scale = Math.min(1, size / Math.max(w, h));
            l.set_size(Math.max(1, Math.round(w * scale)), Math.max(1, Math.round(h * scale)));
        });
        let total = 0;
        let bytes = first;
        for (;;) {
            if (bytes.get_size() === 0) break;
            total += bytes.get_size();
            // The size was checked above, but the file can still grow under us.
            if (total > MAX_ICON_FILE_BYTES) { rejected = 'grew past the size cap while reading'; break; }
            loader.write_bytes(bytes);
            if (rejected) break;
            bytes = await stream.read_bytes_async(65536, GLib.PRIORITY_DEFAULT, cancel);
        }
        try { loader.close(); } catch (e) { if (!rejected) throw e; }
        if (rejected) throw new Error(rejected);
        const pixbuf = loader.get_pixbuf();
        if (!pixbuf) throw new Error('nothing decoded');
        return pixbuf;
    } finally {
        // Released when the whole load is over, decode included, not when the
        // deadline gave up on it: a load still stuck in a worker still counts.
        pendingLoads -= 1;
        if (!cancel.is_cancelled()) GLib.source_remove(deadline);
        try { stream?.close(null); } catch (e) { /* closed */ }
    }
}

function iconWidget(n) {
    const img = new Gtk.Image({ pixel_size: TOAST_ICON_SIZE, valign: Gtk.Align.START });
    if (n.pixbuf) {
        img.set_from_pixbuf(n.pixbuf);
        return img;
    }
    if (n.iconName) {
        if (n.iconName.startsWith('/')) {
            // The generic icon shows first; the file replaces it when it has been
            // read and decoded, or never, if it turns out not to be an icon.
            img.set_from_icon_name('dialog-information-symbolic');
            loadIconFile(n.iconName, TOAST_ICON_SIZE)
                .then((pb) => img.set_from_pixbuf(pb))
                .catch((e) => logIconFailure(n.iconName, e.message));
            return img;
        } else {
            img.set_from_icon_name(n.iconName);
            return img;
        }
    }
    img.set_from_icon_name('dialog-information-symbolic');
    return img;
}

// Silent removal — no NotificationClosed. Used when a notification is
// replaced (same id lives on) where a closed signal would confuse the client.
// A waiting toast leaves the queue the same way. `refit` false leaves the
// stack as it is for a moment: a replacement is about to take the slot.
function removeToast(id, refit = true) {
    const t = liveToasts.get(id);
    if (!t) return;
    if (t.timer) GLib.source_remove(t.timer);
    t.timer = 0;
    liveToasts.delete(id);
    t.widget.get_parent()?.remove(t.widget);
    if (refit) fitToasts();
}

function closeToast(id, reason) {
    if (!liveToasts.has(id)) return;
    removeToast(id);
    emitClosed(id, reason);
}

// Closes every toast `pick` selects, then fits the stack once, so no waiting
// toast is put on screen only to be closed in the same pass.
function closeToasts(pick, reason) {
    holdFit = true;
    try {
        for (const [id, t] of [...liveToasts]) {
            if (pick(t)) closeToast(id, reason);
        }
    } finally {
        holdFit = false;
    }
    fitToasts();
}


// `wasShown`: n replaces a toast that was on screen. It then goes ahead of
// the toasts waiting for room, so an update does not hide the toast it
// updates. Where everything fits, that is the bottom of the stack, as before.
// `next`: the toast after a waiting one that n replaces. n waits in its place.
function showToast(n, { wasShown = false, next } = {}) {
    const critical = n.urgency === URGENCY_CRITICAL;
    // Cap the toasts, waiting ones included: the oldest NON-critical toast
    // yields; a critical alert is only evicted when all of them are critical.
    if (liveToasts.size >= MAX_TOASTS) {
        let victim = null;
        for (const [vid, t] of liveToasts) {
            if (!t.critical) { victim = vid; break; }
        }
        if (victim === null) victim = liveToasts.keys().next().value;
        closeToast(victim, 1);
    }
    // Layout: a header line with the app name and the close button, then the
    // icon beside the title and body, then the action buttons across the
    // full width.
    const card = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 0 });
    card.add_css_class('toast');
    card.set_size_request(TOAST_WIDTH, -1);
    if (critical) card.add_css_class('toast-critical');

    const head = new Gtk.Box({ spacing: 6 });
    head.add_css_class('toast-head');
    const appLabel = new Gtk.Label({ label: flat(n.app), xalign: 0, hexpand: true, max_width_chars: 30 });
    appLabel.add_css_class('toast-app');
    appLabel.set_ellipsize?.(3);
    head.append(appLabel);
    const x = new Gtk.Button({ icon_name: 'window-close-symbolic', valign: Gtk.Align.CENTER });
    x.add_css_class('toast-close');
    x.set_tooltip_text('Dismiss');
    x.connect('clicked', () => closeToast(n.id, 2));
    head.append(x);
    card.append(head);

    // Action buttons, excluding "default", which the body click covers.
    const btnActions = n.actions.filter((a) => a.key !== 'default').slice(0, 3);

    const content = new Gtk.Box({ spacing: 12 });
    content.append(iconWidget(n));
    const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 3, hexpand: true });
    // max_width_chars keeps each label's NATURAL width small so the card's
    // fixed width wins; wrap_mode 2 (WORD_CHAR) lets unbreakable words
    // ("Donaudampfschifffahrts…") wrap instead of forcing the card wider.
    const s = new Gtk.Label({ label: flat(n.summary), xalign: 0, wrap: true, max_width_chars: 28 });
    s.add_css_class('toast-summary');
    s.set_wrap_mode?.(2);
    s.set_ellipsize?.(3);
    s.set_lines?.(2);
    v.append(s);
    if (n.body) {
        const b = new Gtk.Label({ label: flat(n.body), xalign: 0, wrap: true, max_width_chars: 28 });
        b.add_css_class('toast-body');
        b.set_wrap_mode?.(2);
        b.set_ellipsize?.(3);
        // Two lines when an action row follows, three without one (see
        // BODY_LINES). A critical toast keeps three: it stays until closed and
        // sits on its own stack, and the session's crash notice puts its
        // unsaved-work warning on the third line.
        b.set_lines?.(critical || !btnActions.length ? BODY_LINES : BODY_LINES_ACTIONS);
        v.append(b);
    }
    content.append(v);
    card.append(content);

    // Each action button takes an equal share of the row. The label cap
    // depends on how many share it: the row sits outside the capped text
    // column, so long labels would otherwise widen the card past TOAST_WIDTH.
    if (btnActions.length) {
        const rowB = new Gtk.Box({ spacing: 8, homogeneous: true });
        rowB.add_css_class('toast-actions');
        const labelChars = [30, 15, 9][btnActions.length - 1];
        for (const a of btnActions) {
            const ab = new Gtk.Button({ hexpand: true });
            const al = new Gtk.Label({ label: flat(a.label), max_width_chars: labelChars });
            al.set_ellipsize?.(3);
            ab.set_child(al);
            ab.add_css_class('toast-action');
            ab.connect('clicked', () => {
                if (n.onAction) n.onAction(a.key);
                else emitAction(n.id, a.key);
                closeToast(n.id, 2);
            });
            rowB.append(ab);
        }
        card.append(rowB);
    }

    const click = new Gtk.GestureClick();
    click.connect('released', () => {
        if (n.actions.some((a) => a.key === 'default')) {
            if (n.onAction) n.onAction('default');
            else emitAction(n.id, 'default');
        }
        closeToast(n.id, 2);
    });
    card.add_controller(click);

    const timeout = n.expireMs === 0 || n.urgency === URGENCY_CRITICAL
        ? 0 // sticky
        : (n.expireMs > 0 ? n.expireMs : DEFAULT_TIMEOUT_MS);
    const entry = { widget: card, appKey: n.appKey, timer: 0, critical, shown: false, remainingMs: timeout, since: 0 };
    if ((wasShown || liveToasts.has(next)) && !critical) {
        // Rebuilt in order with the new entry before the first waiting one.
        const old = [...liveToasts];
        liveToasts.clear();
        for (const [k, t] of old) {
            if (!liveToasts.has(n.id) && (wasShown ? !t.critical && !t.shown : k === next)) liveToasts.set(n.id, entry);
            liveToasts.set(k, t);
        }
    }
    if (!liveToasts.has(n.id)) liveToasts.set(n.id, entry);
    fitToasts();
}

// ---- fd.o service ----------------------------------------------------------------------

function emitClosed(id, reason) {
    try { fdoImpl?.emit_signal('NotificationClosed', new GLib.Variant('(uu)', [id, reason])); } catch (e) { /* bus down */ }
}
function emitAction(id, key) {
    try { fdoImpl?.emit_signal('ActionInvoked', new GLib.Variant('(us)', [id, key])); } catch (e) { /* bus down */ }
}
let changedTimer = 0;
function emitChanged() {
    if (changedTimer) return;
    changedTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, CHANGED_COALESCE_MS, () => {
        changedTimer = 0;
        try { shellImpl?.emit_signal('Changed', null); } catch (e) { /* bus down */ }
        return GLib.SOURCE_REMOVE;
    });
}

let appsChangedTimer = 0;
function emitAppsChanged() {
    if (appsChangedTimer) return;
    appsChangedTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, CHANGED_COALESCE_MS, () => {
        appsChangedTimer = 0;
        try { shellImpl?.emit_signal('AppsChanged', null); } catch (e) { /* bus down */ }
        return GLib.SOURCE_REMOVE;
    });
}

/**
 * The largest `image-data` payload we will even unpack.
 *
 * The result is scaled to TOAST_ICON_SIZE (40x40) immediately, so nothing above a
 * couple of hundred pixels was ever going to be seen. The cap is not about fidelity,
 * it is about what an app can make this process allocate: `image-data` arrives over
 * the session bus from ANY application that can post a notification, and the geometry
 * checks below used to run AFTER deep_unpack() had already materialised the whole byte
 * array in JS — and then GLib.Bytes copied it a second time. At the old 4096x4096
 * ceiling that is 64 MB unpacked plus 64 MB copied, per notification, from a caller
 * that only had to ask.
 *
 * 1024x1024x4 = 4 MB is far past any real icon and bounds the damage.
 */
const MAX_IMAGE_DIM = 1024;
const MAX_IMAGE_BYTES = 4 * 1024 * 1024;

function pixbufFromImageData(v) {
    try {
        // Read the GEOMETRY out of the variant without unpacking the pixels. Every
        // rejection below therefore costs six integers, not the payload.
        if (!v || v.n_children() !== 7) return null;
        const w = v.get_child_value(0).get_int32();
        const h = v.get_child_value(1).get_int32();
        const rowstride = v.get_child_value(2).get_int32();
        const hasAlpha = v.get_child_value(3).get_boolean();
        const bps = v.get_child_value(4).get_int32();
        const channels = v.get_child_value(5).get_int32();
        if (!Number.isInteger(w) || !Number.isInteger(h) || !Number.isInteger(rowstride)) return null;
        if (w <= 0 || h <= 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM) return null;
        if (bps !== 8 || (channels !== 3 && channels !== 4)) return null;
        if (rowstride < w * channels) return null;
        // The declared buffer size, before anything is copied.
        const declared = rowstride * (h - 1) + w * channels;
        if (declared <= 0 || declared > MAX_IMAGE_BYTES) return null;

        const unpacked = v.deep_unpack();
        if (!Array.isArray(unpacked) || unpacked.length !== 7) return null;
        const data = unpacked[6];
        // Validate BEFORE handing to C — new_from_bytes trusts the caller's
        // geometry, and a huge w×h over a tiny byte array reads out of bounds
        // where a JS try/catch can't save us.
        // channels and hasAlpha must AGREE: the size checks are computed from
        // channels, but GdkPixbuf strides by hasAlpha — a 3-channel buffer claiming
        // alpha would be read 4 bytes/px past the validated length.
        if (channels !== (hasAlpha === true ? 4 : 3)) return null;
        if (!data || data.length < declared) return null;
        // Scaled to fit the icon square with its aspect ratio kept.
        const k = TOAST_ICON_SIZE / Math.max(w, h);
        return GdkPixbuf.Pixbuf.new_from_bytes(
            new GLib.Bytes(data), GdkPixbuf.Colorspace.RGB, hasAlpha, bps, w, h, rowstride)
            .scale_simple(Math.max(1, Math.round(w * k)), Math.max(1, Math.round(h * k)),
                GdkPixbuf.InterpType.BILINEAR);
    } catch (e) {
        return null;
    }
}

// An id is in use while its toast is on screen or its entry is in history.
// Ids in use are never handed out again, and only these can be replaced or
// closed.
const idInUse = (id) => liveToasts.has(id) || history.some((e) => e.id === id);

function pruneOwners() {
    for (const id of owners.keys()) {
        if (!idInUse(id)) owners.delete(id);
    }
}

// True when `caller` ({sender, identity}) may replace the notification `id`
// under the app_name `app`.
function mayReplaceId(id, caller, app) {
    return id > 0 && idInUse(id) && mayReplace(owners.get(id), caller, app);
}

// True when `caller` may close the notification `id`.
function mayCloseId(id, caller) {
    return id > 0 && idInUse(id) && mayClose(owners.get(id), caller);
}

// The first of `names` whose hint is a string, or ''. A hint of any other
// type (an app can send any variant under any key) counts as absent.
function hintString(hints, ...names) {
    for (const name of names) {
        try {
            const value = hints[name];
            if (value?.get_type_string() === 's') return value.get_string()[0];
        } catch (e) { /* malformed: try the next spelling */ }
    }
    return '';
}

function urgencyOf(hints) {
    try {
        const u = hints.urgency?.deep_unpack?.();
        return Number.isInteger(u) && u >= 0 && u <= URGENCY_CRITICAL ? u : 1;
    } catch (e) {
        return 1;
    }
}

function notify(caller, appName, replacesId, appIcon, summary, body, actions, hints, expireTimeout) {
    pruneOwners();
    // A replaces_id the caller may replace (mayReplace) updates that
    // notification in place (same id, no NotificationClosed). Any other
    // replaces_id (another app's, one from before a daemon restart, one never
    // issued) is treated like 0, which is what the spec asks for an unknown id:
    // the caller gets a fresh notification and the other one stays as it is.
    const app = clampText(appName, MAX_APP_NAME);
    const known = mayReplaceId(replacesId, caller, app);
    const id = known ? replacesId : ids.allocate(idInUse);
    const old = known ? liveToasts.get(id) : undefined;
    const waiting = [...liveToasts.keys()];
    // What an updated toast goes ahead of, see showToast.
    const place = { wasShown: old?.shown === true, next: old && waiting[waiting.indexOf(id) + 1] };
    // The stack is fitted again by showToast, or here when there is no toast.
    if (known) removeToast(id, false);

    const desktopEntry = hintString(hints, 'desktop-entry');
    const source = notificationApp(caller.identity, desktopEntry, app);
    if (apps.remember(source, (key) => Object.hasOwn(notificationConfig.apps ?? {}, key)))
        emitAppsChanged();
    const rule = ruleFor(notificationConfig, source.key);
    const suppress = hints['suppress-sound'];
    const delivery = deliveryFor(rule, urgencyOf(hints), {
        dnd,
        sounds: soundsEnabled(notificationConfig, alertSound),
        suppressSound: suppress?.get_type_string() === 'b' && suppress.get_boolean(),
    });
    const prev = history.findIndex((e) => e.id === id);
    if (prev >= 0) history.splice(prev, 1);
    if (!delivery.history) {
        if (known) {
            owners.delete(id);
            fitToasts();
            if (prev >= 0) emitChanged();
        }
        return { id, shown: false };
    }

    // image-data (and its deprecated spellings) can supply a small pixbuf.
    const imgHint = hints['image-data'] || hints.image_data || hints.icon_data;
    const pathStr = iconText(hintString(hints, 'image-path', 'image_path'));
    const n = {
        id,
        app: app || source.name,
        appKey: source.key,
        summary: clampText(summary, MAX_SUMMARY),
        body: stripTags(body, MAX_BODY), // we don't claim body-markup
        iconName: iconText(appIcon) || pathStr || iconText(desktopEntry),
        // Decoded only for a toast: history does not keep it.
        pixbuf: delivery.banner && imgHint ? pixbufFromImageData(imgHint) : null,
        urgency: delivery.urgency,
        expireMs: expireTimeout,
        actions: parseActions(actions),
        when: GLib.DateTime.new_now_local().format('%H:%M'),
        unread: true,
    };
    // The latest poster becomes the owner: after `notify-send -r`, the process
    // that replaced it is the one that may close it.
    owners.set(id, { sender: caller.sender, identity: caller.identity, app });
    // A replacement moves to the top of history.
    history.unshift({ ...n, pixbuf: undefined });
    if (history.length > MAX_HISTORY) history.length = MAX_HISTORY;
    const transient = (() => {
        try { return hints.transient?.deep_unpack?.() === true; } catch (e) { return false; }
    })();
    if (delivery.banner) showToast(n, place);
    else if (known) fitToasts();
    if (delivery.sound) {
        const request = soundRequest({
            name: hintString(hints, 'sound-name'),
            file: hintString(hints, 'sound-file'),
            identity: caller.identity,
            alertSound,
        });
        if (delivery.urgency === URGENCY_CRITICAL || showsOverFullscreen(notificationConfig)) {
            soundPlayer.play(request);
        } else {
            // A sound with nothing to see is confusing.
            askCovered(Gio.DBus.session, (covered) => {
                if (!covered && !dnd) soundPlayer.play(request);
            });
        }
    }
    if (transient) {
        const idx = history.findIndex((e) => e.id === id);
        if (idx >= 0) history.splice(idx, 1);
    }
    emitChanged();
    return { id, shown: delivery.banner };
}

// Calls `then` with the caller ({sender, identity}) of `invocation`. Calls
// from one connection keep their order: they wait on the same read.
function withCaller(invocation, then) {
    const sender = invocation.get_sender();
    identities.withIdentity(invocation.get_connection(), sender, (identity) => then({ sender, identity }));
}

// The *Async forms give a handler its invocation, and so the caller's unique
// bus name, from which its identity is read.
const fdoService = {
    NotifyAsync(params, invocation) {
        withCaller(invocation, (caller) => {
            let result;
            try {
                result = notify(caller, ...params);
            } catch (e) {
                logError(e, 'workspace-notifications: Notify failed');
                invocation.return_dbus_error('org.freedesktop.DBus.Error.Failed', 'the notification could not be shown');
                return;
            }
            invocation.return_value(new GLib.Variant('(u)', [result.id]));
            // No toast will expire later. Give the app its id before closing it.
            if (!result.shown) emitClosed(result.id, 1);
        });
    },
    CloseNotificationAsync(params, invocation) {
        // Only the connection that posted the id may close it (mayClose).
        // Another connection's id, or one not in use, is ignored without an
        // error, so the reply does not tell a caller which ids exist. A closed
        // notification also leaves the history, as in GNOME Shell: an app
        // closes one when it no longer applies (a call was answered, a message
        // was read elsewhere).
        const [id] = params;
        const close = (caller) => {
            if (mayCloseId(id, caller)) {
                const idx = history.findIndex((e) => e.id === id);
                if (idx >= 0) history.splice(idx, 1);
                // An entry with no toast on screen was already reported closed
                // (expired, dismissed, or held back by DND), so only a live
                // toast sends NotificationClosed.
                closeToast(id, 3);
                if (idx >= 0) emitChanged();
            }
            invocation.return_value(null);
        };
        // The decision needs only the sender, so a close does not start an
        // identity read. While one runs for this sender, the close waits
        // behind that sender's earlier calls, keeping their order.
        const sender = invocation.get_sender();
        if (identities.pending(sender)) withCaller(invocation, close);
        else close({ sender, identity: null });
    },
    GetCapabilities() {
        const capabilities = ['body', 'actions', 'persistence', 'icon-static'];
        if (soundPlayer.available) capabilities.push('sound');
        return capabilities;
    },
    GetServerInformation() {
        return ['workspace-notifications', 'workspace', '1', '1.2'];
    },
};

// Every method that reads the history or changes what the user sees is
// gated on the caller being a shell component. The *Async form is what gives
// a handler its invocation (and so its sender); a refusal is the standard
// AccessDenied, which the bar already treats like an absent daemon.
let _lastRefusalLog = 0;
function guard(invocation, method) {
    const sender = invocation.get_sender();
    if (isShellCaller(sender)) return true;
    // One log line per second at most: a peer hammering the interface must
    // not be able to fill the journal from here.
    const now = GLib.get_monotonic_time();
    if (now - _lastRefusalLog > 1_000_000) {
        _lastRefusalLog = now;
        log(`workspace-notifications: ${method} refused for ${sender} (not a shell component)`);
    }
    invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied',
        `${method} is for the shell's own components`);
    return false;
}

const shellService = {
    HistoryAsync(params, invocation) {
        if (!guard(invocation, 'History')) return;
        const notifications = history.map((entry) => ({
            ...entry, showOnLockScreen: ruleFor(notificationConfig, entry.appKey).lockScreen,
        }));
        invocation.return_value(new GLib.Variant('(s)', [JSON.stringify({ dnd, notifications })]));
    },
    GetAppsAsync(_params, invocation) {
        if (!guard(invocation, 'GetApps')) return;
        invocation.return_value(new GLib.Variant('(s)', [JSON.stringify(apps.list())]));
    },
    DismissAsync(params, invocation) {
        if (!guard(invocation, 'Dismiss')) return;
        const [id] = params;
        const idx = history.findIndex((e) => e.id === id);
        if (idx >= 0) history.splice(idx, 1);
        closeToast(id, 2);
        emitChanged();
        invocation.return_value(null);
    },
    MarkReadAsync(params, invocation) {
        if (!guard(invocation, 'MarkRead')) return;
        // The center was opened: everything currently in history is read.
        let dirty = false;
        for (const e of history) {
            if (e.unread) { e.unread = false; dirty = true; }
        }
        if (dirty) emitChanged();
        invocation.return_value(null);
    },
    ClearHistoryAsync(params, invocation) {
        if (!guard(invocation, 'ClearHistory')) return;
        history.length = 0;
        closeToasts(() => true, 2);
        emitChanged();
        invocation.return_value(null);
    },
    SetDndAsync(params, invocation) {
        if (!guard(invocation, 'SetDnd')) return;
        const [enabled] = params;
        if (dnd !== enabled) {
            dnd = enabled;
            shellImpl?.emit_signal('DndChanged', null);
        }
        // Toasts still waiting for room would show after DND went on, so they
        // go now, reported as expired like the ones DND holds back. They stay
        // in history. Toasts on screen stay, as before.
        if (dnd) {
            soundPlayer.stop();
            closeToasts((t) => !t.shown && !t.critical, 1);
        }
        emitChanged();
        invocation.return_value(null);
    },
    // Open: one boolean, and the settings page uses it as its liveness probe.
    GetDnd() {
        return dnd;
    },
};

// ---- app scaffolding -------------------------------------------------------------------

const app = new Gtk.Application({
    application_id: SHELL_NAME,
    flags: Gio.ApplicationFlags.IS_SERVICE,
});
let _themeMonitor = null;
let _holdOn = null;

app.connect('startup', () => {
    _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib }, {
        translucent: true, onConfig: reloadNotificationConfig,
    });
    // Built-in toast styling (theme.css overrides at USER priority). The card
    // takes the shared panel color and transparency from workspace-theme.
    const css = new Gtk.CssProvider();
    css.load_from_string(
        '.workspace-toasts, .workspace-toast-fit { background: transparent; }' +
        // Colors come from the panel tint and currentColor only, so a theme
        // with a light panel (dark panel_fg) keeps every line readable.
        '.toast { background: @workspace_panel_bg; color: @workspace_panel_fg; border-radius: 18px; padding: 12px 16px 16px 16px; border: 1px solid alpha(currentColor, 0.1); }' +
        '.toast-critical { border-color: rgba(230,90,80,0.85); box-shadow: inset 0 0 0 1px rgba(230,90,80,0.85); }' +
        '.toast-head { margin-bottom: 6px; }' +
        '.toast-app { font-size: 0.9em; font-weight: 600; opacity: 0.7; }' +
        '.toast-critical .toast-app { opacity: 1; font-weight: 700; }' +
        '.toast-summary { font-weight: 700; font-size: 1.07em; }' +
        '.toast-body { opacity: 0.86; }' +
        '.toast button { background: transparent; border: none; box-shadow: none; color: inherit; }' +
        '.toast .toast-close { min-width: 24px; min-height: 24px; padding: 2px; margin: -2px -6px -2px 0; border-radius: 99px; opacity: 0.7; }' +
        '.toast .toast-close:hover { opacity: 1; background: alpha(currentColor, 0.14); }' +
        '.toast-actions { margin-top: 14px; }' +
        '.toast .toast-action { background: alpha(currentColor, 0.12); border-radius: 10px; padding: 8px 12px; font-weight: 600; }' +
        '.toast .toast-action:hover { background: alpha(currentColor, 0.2); }' +
        '.toast .toast-action:active { background: alpha(currentColor, 0.28); }');
    const display = Gdk.Display.get_default();
    if (display) Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);

    fdoImpl = Gio.DBusExportedObject.wrapJSObject(FDO_XML, fdoService);
    shellImpl = Gio.DBusExportedObject.wrapJSObject(SHELL_XML, shellService);
    Gio.bus_own_name(
        Gio.BusType.SESSION, 'org.freedesktop.Notifications', Gio.BusNameOwnerFlags.NONE,
        (conn) => {
            try {
                apps = new SeenApps();
                fdoImpl.export(conn, '/org/freedesktop/Notifications');
                log('workspace-notifications: serving org.freedesktop.Notifications');
            } catch (e) {
                logError(e, 'workspace-notifications: export failed');
            }
        },
        (conn) => {
            // The fd.o name is ours: only now offer the shell interface, on the
            // daemon's own name (see SHELL_NAME — already owned by GApplication
            // on this same connection). Exporting it earlier would advertise a
            // history nobody serves for the moment a host daemon turns out to
            // hold the fd.o name and this process stands down.
            try {
                if (app.get_dbus_object_path() !== SHELL_PATH) {
                    log(`workspace-notifications: app object path is ${app.get_dbus_object_path()}, expected ${SHELL_PATH}`);
                }
                shellImpl.export(conn, SHELL_PATH);
                log(`workspace-notifications: serving ${SHELL_NAME}`);
                // SHELL_NAME was on the bus before this interface was (GApplication
                // owns it from registration). A bar that asked in between got an
                // unknown-interface error and dimmed its bell; it refreshes on
                // Changed, so say it once now that there is something to read.
                shellImpl.emit_signal('Changed', null);
            } catch (e) {
                logError(e, 'workspace-notifications: shell export failed');
            }
        },
        () => {
            // Another daemon owns the name (nested under a host desktop):
            // nothing to do here — exit quietly rather than fight for it.
            log('workspace-notifications: name taken (host daemon running); exiting');
            app.quit();
        });
    // A service with no windows needs an explicit hold to stay alive.
    _holdOn = app.hold();
    // Crash-recovery notice (app survival): if the compositor restarted after a
    // crash, crash-marker.sh left a breadcrumb — tell the user the shell
    // recovered and that apps were kept running where possible, with a button
    // to open the session log. Shown once, then the marker is cleared.
    GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => { maybeShowCrashNotice(); return GLib.SOURCE_REMOVE; });
});

function maybeShowCrashNotice() {
    try {
        const stateDir = GLib.build_filenamev([
            GLib.get_user_state_dir(), 'workspace']);
        const marker = GLib.build_filenamev([stateDir, 'last-crash']);
        if (!GLib.file_test(marker, GLib.FileTest.EXISTS)) return;
        // CLAIM the marker atomically before reading: rename it to a private
        // path so a concurrent crash writing a fresh 'last-crash' between our
        // read and delete isn't clobbered (its notice would otherwise be lost).
        const claimed = GLib.build_filenamev([stateDir, 'last-crash.claimed']);
        try {
            if (!Gio.File.new_for_path(marker).move(
                Gio.File.new_for_path(claimed), Gio.FileCopyFlags.OVERWRITE, null, null))
                return;
        } catch (e) {
            // Lost the race (another consumer claimed it) or move failed — bail.
            return;
        }
        // Read (best-effort) the claimed copy, then delete it.
        let info = '';
        try {
            const [ok, bytes] = GLib.file_get_contents(claimed);
            if (ok) info = new TextDecoder().decode(bytes);
        } catch (e) { /* unreadable — still show the generic notice */ }
        try { Gio.File.new_for_path(claimed).delete(null); } catch (e) { /* ignore */ }
        // The systemd units append here (StandardOutput=append:%S/workspace/session.log).
        const logPath = GLib.build_filenamev([
            GLib.get_user_state_dir(), 'workspace', 'session.log']);
        const n = {
            id: 0, // internal, never collides with fd.o ids (which start >0)
            app: 'Workspace',
            summary: 'Workspace recovered from a crash',
            body: 'The desktop restarted. Apps that can reconnect kept running. Others may have closed, so check for unsaved work.',
            iconName: 'dialog-warning-symbolic',
            pixbuf: null,
            urgency: URGENCY_CRITICAL, // bypass DND, stays until dismissed
            expireMs: 0,
            actions: [{ key: 'open-logs', label: 'Open logs' }],
            when: GLib.DateTime.new_now_local().format('%H:%M'),
            unread: true,
            onAction: (key) => {
                if (key !== 'open-logs') return;
                try {
                    // The default handler opens the log. spawnArgvOnCore strips the
                    // layer-shell preload and starts it in app.slice, so it does not
                    // close when this daemon's unit restarts.
                    if (!spawnArgvOnCore(['xdg-open', logPath], 'open-logs')) {
                        log('workspace-notifications: could not start xdg-open for the log');
                    }
                } catch (e) { logError(e, 'workspace-notifications: could not open the log'); }
            },
        };
        // Record in history too so it's in the notification center.
        history.unshift({ ...n, pixbuf: undefined, onAction: undefined });
        if (history.length > MAX_HISTORY) history.length = MAX_HISTORY;
        emitChanged();
        showToast(n);
        if (!dnd && soundsEnabled(notificationConfig, alertSound))
            soundPlayer.play(soundRequest({ alertSound }));
        log('workspace-notifications: showed crash-recovery notice');
        void info; // reserved for a future details view
    } catch (e) {
        logError(e, 'workspace-notifications: crash-notice check failed');
    }
}

app.connect('activate', () => { /* service: nothing to present */ });
app.run([]);
