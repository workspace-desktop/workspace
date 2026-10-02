#!/usr/bin/env -S gjs -m
//
// the-notifications — the shell's notification daemon (fd.o Desktop
// Notifications spec v1.2 subset), component-isolated like everything else:
// its own process, supervised, crash = respawn with no other casualty.
//
//  - Owns org.freedesktop.Notifications: Notify / CloseNotification /
//    GetCapabilities / GetServerInformation, signals NotificationClosed +
//    ActionInvoked. Accepts the deprecated image_path/icon_data spellings.
//  - Toasts: a TOP-layer surface anchored top-right, up to 3 stacked; each
//    slides in, expires (5s default; critical never expires), click invokes
//    the default action (else dismisses), per-toast close button.
//  - History + DND live here and are served to the shell (the bar's bell
//    widget, the settings page) over org.theshell.Notifications1: History()
//    (JSON), Dismiss(id), ClearHistory(), DND get/set, signal Changed.
//    DND suppresses toasts (critical breaks through); everything still lands
//    in history. That interface is on its OWN bus name and path
//    (org.theshell.Notifications, /org/theshell/Notifications) and refuses
//    callers that are not shell components (authz.js): the fd.o name is
//    public by design — any app that can post a notification can call every
//    method on it — and the history is not.
//
// Layer-surface lifecycle: the toast window is CREATED when the first toast
// appears and DESTROYED when the last one goes — a mapped wlr-layer surface
// must never be set_visible(false) (it tears down the process's Wayland
// connection; see the-bar's dash notes).

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import LayerShell from 'gi://Gtk4LayerShell';
import { installUserTheme } from '../the-theme/theme.js';
import { isShellCaller } from './authz.js';
import { spawnArgvOnCore } from '../the-launcher/apps.js';
import {
    MAX_APP_NAME, MAX_SUMMARY, MAX_BODY,
    clampText, stripTags, iconText, parseActions, IdAllocator, SenderRateLimiter, TokenBucket,
    QuietTracker, chooseDisplay,
} from './limits.js';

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
  <interface name="org.theshell.Notifications1">
    <method name="History"><arg type="s" direction="out" name="json"/></method>
    <method name="Dismiss"><arg type="u" direction="in" name="id"/></method>
    <method name="MarkRead"/>
    <method name="ClearHistory"/>
    <method name="SetDnd"><arg type="b" direction="in" name="enabled"/></method>
    <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
    <signal name="Changed"/>
  </interface>
</node>`;

// The shell interface's own name: a sandbox granted
// `--talk-name=org.freedesktop.Notifications` gets every interface on that
// name, so the shell's must not share it. This is the daemon's application id,
// which GApplication owns on the session bus for as long as the daemon runs —
// nothing more to claim, only an interface to export at the app's object path.
const SHELL_NAME = 'org.theshell.Notifications';
const SHELL_PATH = '/org/theshell/Notifications';

const MAX_TOASTS = 3;
// GNOME-style fixed toast width. Without a cap, a WRAPPING GtkLabel reports
// its full unwrapped width as its natural width — a long body ballooned the
// layer surface across the whole screen and the compositor clamped it at the
// output edge, hard-clipping the text (seen on the PR screenshot).
const TOAST_WIDTH = 360;
const MAX_HISTORY = 50;
const DEFAULT_TIMEOUT_MS = 5000;
const URGENCY_CRITICAL = 2;

// How many of the MAX_HISTORY entries one sender, or all senders giving one
// app_name, may hold. Past this their own oldest entry goes, not another app's.
const MAX_HISTORY_PER_SENDER = 20;
const MAX_HISTORY_PER_APP = 20;
// Changed is sent at most once per this many ms, after the last change in the
// window: the bar re-reads the whole history on every Changed.
const CHANGED_COALESCE_MS = 100;

// How Notify is limited. Storing a notification is cheap; showing one (a
// toast, the alert sound, decoding its image) is the expensive part, so the
// two have separate limits.
//  - Each connection has a token bucket (20 at once, 4 a second). Past it,
//    the connection's notifications are dropped: not stored, not shown.
//  - Within that, a notification is always stored. That is bounded: the fields
//    are capped (limits.js), the history holds 50 entries, and one connection
//    or one app_name at most 20 of them.
//  - Critical notifications and updates to a toast already on screen (a
//    volume or download notification) are always shown. Any other is shown
//    while the session's display budget has a token (10 at once, 2 a second).
//    When that is spent, an app that has posted nothing for 10 seconds still
//    gets its toast from a second, smaller budget (5 at once, 1 a second).
//    Anything else stays in history unshown and is reported closed, as under
//    Do Not Disturb. chooseDisplay in limits.js makes this choice.
// An app that keeps opening new connections gets a new bucket each time, so it
// can fill the history and spend both display budgets. It cannot make the
// daemon decode images or play sounds faster than the budgets allow, and it
// cannot keep a critical alert off the screen. A toast shown with the budgets
// spent skips its image and its sound.
const QUIET_MS = 10_000;
const ids = new IdAllocator();
const monotonicMs = () => GLib.get_monotonic_time() / 1000;
const rate = new SenderRateLimiter({ burst: 20, perSecond: 4, now: monotonicMs });
const displayBudget = new TokenBucket({ burst: 10, perSecond: 2, now: monotonicMs });
const quietBudget = new TokenBucket({ burst: 5, perSecond: 1, now: monotonicMs });
// Keyed by app_name, or by the sender for a nameless app.
const quietApps = new QuietTracker({ quietMs: QUIET_MS, now: monotonicMs });
const history = []; // newest first: {id, app, summary, body, iconName, urgency, when, actions:[{key,label}], unread}
// id -> {sender, app, byName}: the unique bus name that last posted it, the
// app_name it gave (cut to MAX_APP_NAME), and whether it last changed hands by
// app_name (see mayReplace). Decides who may replace or close it. Kept apart
// from the entries so the history JSON does not carry the bus name; pruned to
// the ids still on screen or in history.
const owners = new Map();
let dnd = false;

let fdoImpl = null;
let shellImpl = null;

// ---- toast surface ---------------------------------------------------------------------

let toastWin = null;
let toastBox = null;
const liveToasts = new Map(); // id -> { widget, timer }

function ensureToastWindow() {
    if (toastWin) return;
    toastWin = new Gtk.Window({ application: app });
    LayerShell.init_for_window(toastWin);
    LayerShell.set_namespace(toastWin, 'theshell-notifications');
    LayerShell.set_layer(toastWin, LayerShell.Layer.TOP);
    LayerShell.set_anchor(toastWin, LayerShell.Edge.TOP, true);
    LayerShell.set_anchor(toastWin, LayerShell.Edge.RIGHT, true);
    LayerShell.set_margin(toastWin, LayerShell.Edge.TOP, 12);
    LayerShell.set_margin(toastWin, LayerShell.Edge.RIGHT, 12);
    LayerShell.set_exclusive_zone(toastWin, 0); // never push windows around
    toastWin.add_css_class('theshell-toasts');
    toastBox = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
    toastWin.set_child(toastBox);
    toastWin.present();
}

function maybeDropToastWindow() {
    if (toastWin && liveToasts.size === 0) {
        const w = toastWin;
        toastWin = null;
        toastBox = null;
        w.destroy();
    }
}

// An image-path hint (or an absolute app_icon) is any caller's file. The
// decode is bounded before it starts: new_from_file_at_size scales JPEG while
// decoding, but PNG and the rest are decoded at full size first and scaled
// after — a 16k×16k PNG is a gigabyte of transient for a 32 px icon. Bigger
// than a 4K screenshot, or bigger than this on disk, is not an icon.
//
// Everything is checked on the ONE descriptor the decode then reads from: a
// path checked and then reopened by name could be swapped in between for a
// FIFO, a device node or a huge image (review). The type and size come from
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
// in write_bytes (review). A notification icon has no use for either. The
// format is read from the file's own first bytes, HERE, and the loader is
// built for that one decoder: a loader left to sniff for itself has already
// chosen (and may already be running) whichever decoder is installed before
// it says which (review).
// The image's dimensions from its own header, before any decoder has run:
// a PNG's IHDR is at a fixed offset; a JPEG's SOFn segment is found by walking
// the marker segments in the first chunk. A file whose dimensions cannot be
// read from that chunk is refused. The decoder's size-prepared stays as a
// second opinion, but a decoder that allocates the full frame before scaling
// would already have done so by then (review).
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
// log lines (review).
let iconLogBudget = 5;
let iconLogRefill = 0;
function logIconFailure(path, reason) {
    const now = GLib.get_monotonic_time();
    if (now - iconLogRefill > 60_000_000) { iconLogBudget = 5; iconLogRefill = now; }
    if (iconLogBudget <= 0) return;
    iconLogBudget -= 1;
    const shown = path.length > 120 ? `${path.slice(0, 117)}...` : path;
    log(`the-notifications: ignoring image ${shown}: ${reason}${iconLogBudget === 0 ? ' (further image failures muted for a minute)' : ''}`);
}
// Loads in flight, counted from the first stat to the end of the decode. Above
// this many, images are skipped outright and the notification keeps its
// generic icon. This is what bounds a flood of hostile image hints: GIO
// workers (a blocked open(2) cannot be cancelled, so a FIFO swapped in between
// the type check and the open pins one for good, and it keeps its slot), file
// descriptors, decode memory and I/O all stay within four loads' worth
// (review).
const MAX_PENDING_LOADS = 4;
let pendingLoads = 0;
Gio._promisify(Gio.File.prototype, 'query_info_async', 'query_info_finish');
Gio._promisify(Gio.File.prototype, 'read_async', 'read_finish');
Gio._promisify(Gio.FileInputStream.prototype, 'query_info_async', 'query_info_finish');
Gio._promisify(Gio.InputStream.prototype, 'read_bytes_async', 'read_bytes_finish');
// Nothing here touches the file on the main loop: a stat, an open or a read on
// a stalled network mount would otherwise hang the daemon with the deadline
// unable to fire (review). The deadline settles the promise; the worker that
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
    const img = new Gtk.Image({ pixel_size: 32 });
    if (n.pixbuf) {
        img.set_from_pixbuf(n.pixbuf);
        return img;
    }
    if (n.iconName) {
        if (n.iconName.startsWith('/')) {
            if (n.plain) {
                img.set_from_icon_name('dialog-information-symbolic');
                return img;
            }
            // The generic icon shows first; the file replaces it when it has been
            // read and decoded, or never, if it turns out not to be an icon.
            img.set_from_icon_name('dialog-information-symbolic');
            loadIconFile(n.iconName, 32)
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
function removeToast(id) {
    const t = liveToasts.get(id);
    if (!t) return;
    if (t.timer) GLib.source_remove(t.timer);
    liveToasts.delete(id);
    try { toastBox?.remove(t.widget); } catch (e) { /* already gone */ }
    maybeDropToastWindow();
}

function closeToast(id, reason) {
    if (!liveToasts.has(id)) return;
    removeToast(id);
    emitClosed(id, reason);
}


// --- event sound ------------------------------------------------------------
// One short sound per toast (GNOME's message-new behavior), rate-limited so a
// notification storm can't stack players. The alert file comes from
// `shell.alertSound` in config.json ('none' silences; unset = GNOME's click) —
// read fresh per toast so the Settings chooser applies without a restart.
const ALERT_DEFAULT = '/usr/share/sounds/gnome/default/alerts/click.ogg';
let _lastSound = 0;
function alertSoundPath() {
    try {
        const p = GLib.getenv('THESHELL_CONFIG')
            || GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'config.json']);
        const [ok, bytes] = GLib.file_get_contents(p);
        if (ok) {
            const cfg = JSON.parse(new TextDecoder().decode(bytes));
            const v = cfg?.shell?.alertSound;
            if (v === 'none') return null;
            if (typeof v === 'string' && GLib.file_test(v, GLib.FileTest.EXISTS)) return v;
        }
    } catch (e) { /* unreadable config: default below */ }
    return GLib.file_test(ALERT_DEFAULT, GLib.FileTest.EXISTS) ? ALERT_DEFAULT : null;
}
function playAlert() {
    const now = GLib.get_monotonic_time();
    if (now - _lastSound < 1_000_000) return; // 1s rate limit
    _lastSound = now;
    const file = alertSoundPath();
    if (!file) return;
    try {
        Gio.Subprocess.new(['paplay', file], Gio.SubprocessFlags.STDERR_SILENCE);
    } catch (e) { /* no paplay / no audio: silent is fine */ }
}

function showToast(n) {
    if (!n.plain) playAlert();
    ensureToastWindow();
    // Cap the stack: the oldest NON-critical toast yields; a critical alert is
    // only evicted when the whole stack is critical.
    if (liveToasts.size >= MAX_TOASTS) {
        let victim = null;
        for (const [vid, t] of liveToasts) {
            if (!t.critical) { victim = vid; break; }
        }
        if (victim === null) victim = liveToasts.keys().next().value;
        closeToast(victim, 1);
    }
    const card = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 10 });
    card.add_css_class('toast');
    card.set_size_request(TOAST_WIDTH, -1);
    if (n.urgency === URGENCY_CRITICAL) card.add_css_class('toast-critical');
    card.append(iconWidget(n));
    const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2, hexpand: true });
    // max_width_chars keeps each label's NATURAL width small so the card's
    // fixed width wins; wrap_mode 2 (WORD_CHAR) lets unbreakable words
    // ("Donaudampfschifffahrts…") wrap instead of forcing the card wider.
    const s = new Gtk.Label({ label: n.summary, xalign: 0, wrap: true, max_width_chars: 28 });
    s.add_css_class('toast-summary');
    s.set_wrap_mode?.(2);
    s.set_ellipsize?.(3);
    s.set_lines?.(2);
    v.append(s);
    if (n.body) {
        const b = new Gtk.Label({ label: n.body, xalign: 0, wrap: true, max_width_chars: 28 });
        b.add_css_class('toast-body');
        b.set_wrap_mode?.(2);
        b.set_ellipsize?.(3);
        b.set_lines?.(3);
        v.append(b);
    }
    // Action buttons (excluding "default", which the body click covers).
    const btnActions = n.actions.filter((a) => a.key !== 'default');
    if (btnActions.length) {
        const rowB = new Gtk.Box({ spacing: 6 });
        for (const a of btnActions.slice(0, 3)) {
            const ab = new Gtk.Button({ label: a.label });
            ab.add_css_class('flat');
            ab.connect('clicked', () => {
                if (n.onAction) n.onAction(a.key);
                else emitAction(n.id, a.key);
                closeToast(n.id, 2);
            });
            rowB.append(ab);
        }
        v.append(rowB);
    }
    card.append(v);
    const x = new Gtk.Button({ icon_name: 'window-close-symbolic', valign: Gtk.Align.START });
    x.add_css_class('flat');
    x.connect('clicked', () => closeToast(n.id, 2));
    card.append(x);

    const click = new Gtk.GestureClick();
    click.connect('released', () => {
        if (n.actions.some((a) => a.key === 'default')) {
            if (n.onAction) n.onAction('default');
            else emitAction(n.id, 'default');
        }
        closeToast(n.id, 2);
    });
    card.add_controller(click);

    toastBox.append(card);
    const entry = { widget: card, timer: 0, critical: n.urgency === URGENCY_CRITICAL };
    liveToasts.set(n.id, entry);
    const timeout = n.expireMs === 0 || n.urgency === URGENCY_CRITICAL
        ? 0 // sticky
        : (n.expireMs > 0 ? n.expireMs : DEFAULT_TIMEOUT_MS);
    if (timeout > 0) {
        entry.timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, timeout, () => {
            entry.timer = 0;
            closeToast(n.id, 1);
            return GLib.SOURCE_REMOVE;
        });
    }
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

/**
 * The largest `image-data` payload we will even unpack.
 *
 * The result is scaled to 32x32 immediately, so nothing above a couple of hundred
 * pixels was ever going to be seen. The cap is not about fidelity, it is about what an
 * app can make this process allocate: `image-data` arrives over the session bus from
 * ANY application that can post a notification, and the geometry checks below used to
 * run AFTER deep_unpack() had already materialised the whole byte array in JS — and
 * then GLib.Bytes copied it a second time. At the old 4096x4096 ceiling that is 64 MB
 * unpacked plus 64 MB copied, per notification, from a caller that only had to ask.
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
        return GdkPixbuf.Pixbuf.new_from_bytes(
            new GLib.Bytes(data), GdkPixbuf.Colorspace.RGB, hasAlpha, bps, w, h, rowstride)
            .scale_simple(32, 32, GdkPixbuf.InterpType.BILINEAR);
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

// True when `id` is still in use and `sender` is the connection that posted it.
// CloseNotification uses this alone: the call carries no app_name.
function postedBy(id, sender) {
    return id > 0 && typeof sender === 'string' && owners.get(id)?.sender === sender && idInUse(id);
}

// Who may replace `id`:
//  - the connection that last posted it;
//  - a caller giving the same non-empty app_name, once that connection has
//    left the bus. This keeps `notify-send -r` and `dunstify -r` working: each
//    run is a new process with a new connection, and the run before it has
//    exited (volume and brightness scripts rely on this). A notification whose
//    poster is still connected cannot be taken over by an app copying its name;
//  - a caller giving the same app_name, when the notification already changed
//    hands that way (byName). It belongs to the name by then, not to a
//    connection, so two scripts started back to back, the first still
//    connected, both update the one notification.
// `goneSender` is a unique name the bus has just said has no owner (see
// NotifyAsync); unique names are never reused, so that answer cannot go stale.
function mayReplace(id, sender, app, goneSender = null) {
    if (postedBy(id, sender)) return true;
    const owner = owners.get(id);
    if (!(id > 0) || !owner || app === '' || owner.app !== app || !idInUse(id)) return false;
    return owner.byName || (goneSender !== null && owner.sender === goneSender);
}

// True when a replace of `id` by `sender` under `app` hinges on whether the
// poster is still on the bus: same name, different connection, not yet
// handed over by name.
function needsLivenessCheck(id, sender, app) {
    const owner = owners.get(id);
    return id > 0 && !!owner && !owner.byName && owner.sender !== sender
        && app !== '' && owner.app === app && idInUse(id);
}

// The first of `names` whose hint is a string, or ''. A hint of any other
// type (an app can send any variant under any key) counts as absent.
function hintString(hints, ...names) {
    for (const name of names) {
        try {
            const v = hints[name]?.deep_unpack?.();
            if (typeof v === 'string') return v;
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

// Past its limit, an app's oldest entries leave the history before any other
// app's do: one app posting in a loop, from one connection or from many under
// one app_name, cannot push everyone else out. Only entries that came in over
// D-Bus count; the shell's own crash notice has no owner and is never trimmed
// here (nor by capHistory, while any entry with an owner is left to drop).
function trimHistoryFor(sender, app) {
    let bySender = 0;
    let byApp = 0;
    for (let i = 0; i < history.length; i++) {
        const owner = owners.get(history[i].id);
        if (!owner) continue;
        const sameSender = owner.sender === sender;
        // An empty app_name is no name: nameless senders are not one app.
        const sameApp = app !== '' && owner.app === app;
        if (!sameSender && !sameApp) continue;
        if (sameSender) bySender += 1;
        if (sameApp) byApp += 1;
        if ((sameSender && bySender > MAX_HISTORY_PER_SENDER) || (sameApp && byApp > MAX_HISTORY_PER_APP)) {
            history.splice(i, 1);
            i -= 1;
        }
    }
}

// History back to MAX_HISTORY, oldest first, dropping entries that came in over
// D-Bus before the shell's own (the crash notice has no owner).
function capHistory() {
    for (let i = history.length - 1; i >= 0 && history.length > MAX_HISTORY; i--) {
        if (owners.has(history[i].id)) history.splice(i, 1);
    }
    if (history.length > MAX_HISTORY) history.splice(MAX_HISTORY);
}

let _lastRateLog = 0;
function logRateLimited(sender) {
    const now = GLib.get_monotonic_time();
    if (now - _lastRateLog < 1_000_000) return;
    _lastRateLog = now;
    log(`the-notifications: ${sender} is posting too fast; dropping its notifications for now`);
}

// NotificationClosed for one client only, after its Notify call has returned
// (a signal sent before the reply names an id the client has not seen yet).
function emitClosedTo(conn, sender, id, reason) {
    GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
        try {
            conn.emit_signal(sender, '/org/freedesktop/Notifications', 'org.freedesktop.Notifications',
                'NotificationClosed', new GLib.Variant('(uu)', [id, reason]));
        } catch (e) { /* the client is gone */ }
        return GLib.SOURCE_REMOVE;
    });
}

function notify(sender, conn, goneSender, appName, replacesId, appIcon, summary, body, actions, hints, expireTimeout) {
    pruneOwners();
    // A replaces_id the caller may replace (mayReplace) updates that
    // notification in place (same id, no NotificationClosed). Any other
    // replaces_id (another app's, one from before a daemon restart, one never
    // issued) is treated like 0, which is what the spec asks for an unknown id:
    // the caller gets a fresh notification and the other one stays as it is.
    const app = clampText(appName, MAX_APP_NAME);
    const known = mayReplace(replacesId, sender, app, goneSender);
    const byName = known && !postedBy(replacesId, sender);
    const urgency = urgencyOf(hints);
    if (!rate.take(sender)) {
        logRateLimited(sender);
        // Nothing is shown or stored. A replacement leaves the notification it
        // would have updated; a new one gets an id that is closed again at once,
        // so a client waiting for the close does not wait forever.
        if (known) return replacesId;
        const dropped = ids.allocate(idInUse);
        emitClosedTo(conn, sender, dropped, 1);
        return dropped;
    }
    const id = known ? replacesId : ids.allocate(idInUse);
    const display = chooseDisplay({
        dnd,
        critical: urgency === URGENCY_CRITICAL,
        onScreen: known && liveToasts.has(id),
        quiet: quietApps.wasQuiet(app || sender),
    }, displayBudget, quietBudget);
    if (known) removeToast(id);

    // image-data (and its deprecated spellings) → a small pixbuf.
    const imgHint = hints['image-data'] || hints.image_data || hints.icon_data;
    const pathStr = iconText(hintString(hints, 'image-path', 'image_path'));
    const desktopEntry = hintString(hints, 'desktop-entry');
    const n = {
        id,
        app: app || clampText(desktopEntry, MAX_APP_NAME),
        summary: clampText(summary, MAX_SUMMARY),
        body: stripTags(body, MAX_BODY), // we don't claim body-markup
        iconName: iconText(appIcon) || pathStr || iconText(desktopEntry),
        // Decoded only for a toast that is shown in full.
        pixbuf: display === 'full' && imgHint ? pixbufFromImageData(imgHint) : null,
        plain: display !== 'full',
        urgency,
        expireMs: expireTimeout,
        actions: parseActions(actions),
        when: GLib.DateTime.new_now_local().format('%H:%M'),
        unread: true,
    };
    // The latest poster becomes the owner: after `notify-send -r`, the process
    // that replaced it is the one that may close it.
    owners.set(id, { sender, app, byName });
    // History first (DND still records), then maybe a toast. A replaced
    // notification's old entry goes away — the update moves to the top.
    const prev = history.findIndex((e) => e.id === id);
    if (prev >= 0) history.splice(prev, 1);
    history.unshift({ ...n, pixbuf: undefined, plain: undefined });
    trimHistoryFor(sender, app);
    capHistory();
    const transient = (() => {
        try { return hints.transient?.deep_unpack?.() === true; } catch (e) { return false; }
    })();
    if (display !== 'none') showToast(n);
    else emitClosed(id, 1); // held back: report expired so apps don't wait
    if (transient) {
        const idx = history.findIndex((e) => e.id === id);
        if (idx >= 0) history.splice(idx, 1);
    }
    emitChanged();
    return id;
}

// Replaces of one id are decided one at a time, in the order they arrived:
// each sees the owner the one before it left (two scripts started back to back
// both update the one notification). id -> the tail of its queue.
const replaceQueues = new Map();
// Replaces waiting in all queues. Each holds its Notify's arguments, so past
// this many a replace is decided at once, with the owner as it stands.
const MAX_QUEUED_REPLACES = 8;
let queuedReplaces = 0;

// The unique name of `id`'s poster if the bus says it has left, else null.
// Only asked when the answer decides the replace (needsLivenessCheck). It comes
// from the bus at the time of the call, so there is no list of connections to
// keep up to date.
function goneOwner(conn, id, sender, app) {
    if (!needsLivenessCheck(id, sender, app)) return Promise.resolve(null);
    const asked = owners.get(id).sender;
    return new Promise((resolve) => {
        conn.call('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'NameHasOwner',
            new GLib.Variant('(s)', [asked]), new GLib.VariantType('(b)'), Gio.DBusCallFlags.NONE, 1000, null,
            (c, res) => {
                let gone = false;
                try {
                    gone = c.call_finish(res).deep_unpack()[0] === false;
                } catch (e) { /* no answer: treat the poster as connected */ }
                resolve(gone ? asked : null);
            });
    });
}

// The *Async forms give a handler its invocation, and so the caller's unique
// bus name: a notification belongs to the connection that posted it.
const fdoService = {
    NotifyAsync(params, invocation) {
        const sender = invocation.get_sender();
        const conn = invocation.get_connection();
        const finish = (goneSender) => {
            let id;
            try {
                id = notify(sender, conn, goneSender, ...params);
            } catch (e) {
                logError(e, 'the-notifications: Notify failed');
                invocation.return_dbus_error('org.freedesktop.DBus.Error.Failed', 'the notification could not be shown');
                return;
            }
            invocation.return_value(new GLib.Variant('(u)', [id]));
        };
        const [appName, replacesId] = params;
        if (!owners.has(replacesId) || queuedReplaces >= MAX_QUEUED_REPLACES) {
            finish(null);
            return;
        }
        queuedReplaces += 1;
        const app = clampText(appName, MAX_APP_NAME);
        const tail = (replaceQueues.get(replacesId) ?? Promise.resolve())
            .then(() => goneOwner(conn, replacesId, sender, app))
            .catch(() => null)
            .then(finish)
            .finally(() => {
                queuedReplaces -= 1;
                if (replaceQueues.get(replacesId) === tail) replaceQueues.delete(replacesId);
            });
        replaceQueues.set(replacesId, tail);
    },
    CloseNotificationAsync(params, invocation) {
        // Only the connection that posted the id may close it: the call has no
        // app_name to match on. Another app's id, or one not in use, is ignored
        // without an error, so the reply does not tell a caller which ids exist.
        // A closed notification also leaves the history, as in GNOME Shell: an
        // app closes one when it no longer applies (a call was answered, a
        // message was read elsewhere).
        const [id] = params;
        if (postedBy(id, invocation.get_sender())) {
            const idx = history.findIndex((e) => e.id === id);
            if (idx >= 0) history.splice(idx, 1);
            // An entry with no toast on screen was already reported closed
            // (expired, dismissed, or held back by DND), so only a live toast
            // sends NotificationClosed.
            closeToast(id, 3);
            if (idx >= 0) emitChanged();
        }
        invocation.return_value(null);
    },
    GetCapabilities() {
        return ['body', 'actions', 'persistence', 'icon-static'];
    },
    GetServerInformation() {
        return ['the-notifications', 'theshell', '1', '1.2'];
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
        log(`the-notifications: ${method} refused for ${sender} (not a shell component)`);
    }
    invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied',
        `${method} is for the shell's own components`);
    return false;
}

const shellService = {
    HistoryAsync(params, invocation) {
        if (!guard(invocation, 'History')) return;
        invocation.return_value(new GLib.Variant('(s)', [JSON.stringify({ dnd, notifications: history })]));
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
        for (const id of [...liveToasts.keys()]) closeToast(id, 2);
        emitChanged();
        invocation.return_value(null);
    },
    SetDndAsync(params, invocation) {
        if (!guard(invocation, 'SetDnd')) return;
        const [enabled] = params;
        dnd = !!enabled;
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
    _themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib });
    // Built-in toast styling (theme.css overrides at USER priority).
    const css = new Gtk.CssProvider();
    css.load_from_string(
        '.theshell-toasts { background: transparent; }' +
        '.toast { background: rgba(28,28,34,0.97); color: #eceaf0; border-radius: 14px; padding: 12px 14px; border: 1px solid rgba(255,255,255,0.09); min-width: 300px; }' +
        '.toast-critical { border-color: rgba(230,90,80,0.7); }' +
        '.toast-summary { font-weight: 700; }' +
        '.toast-body { opacity: 0.8; font-size: 0.92em; }' +
        '.toast button { background: transparent; border: none; color: inherit; border-radius: 8px; }' +
        '.toast button:hover { background: alpha(currentColor, 0.12); }');
    const display = Gdk.Display.get_default();
    if (display) Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);

    fdoImpl = Gio.DBusExportedObject.wrapJSObject(FDO_XML, fdoService);
    shellImpl = Gio.DBusExportedObject.wrapJSObject(SHELL_XML, shellService);
    Gio.bus_own_name(
        Gio.BusType.SESSION, 'org.freedesktop.Notifications', Gio.BusNameOwnerFlags.NONE,
        (conn) => {
            try {
                fdoImpl.export(conn, '/org/freedesktop/Notifications');
                log('the-notifications: serving org.freedesktop.Notifications');
            } catch (e) {
                logError(e, 'the-notifications: export failed');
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
                    log(`the-notifications: app object path is ${app.get_dbus_object_path()}, expected ${SHELL_PATH}`);
                }
                shellImpl.export(conn, SHELL_PATH);
                log(`the-notifications: serving ${SHELL_NAME}`);
                // SHELL_NAME was on the bus before this interface was (GApplication
                // owns it from registration). A bar that asked in between got an
                // unknown-interface error and dimmed its bell; it refreshes on
                // Changed, so say it once now that there is something to read.
                shellImpl.emit_signal('Changed', null);
            } catch (e) {
                logError(e, 'the-notifications: shell export failed');
            }
        },
        () => {
            // Another daemon owns the name (nested under a host desktop):
            // nothing to do here — exit quietly rather than fight for it.
            log('the-notifications: name taken (host daemon running); exiting');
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
            body: 'The desktop restarted. Apps that can reconnect kept running; '
                + 'others may have closed, so check for unsaved work.',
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
                        log('the-notifications: could not start xdg-open for the log');
                    }
                } catch (e) { logError(e, 'the-notifications: could not open the log'); }
            },
        };
        // Record in history too so it's in the notification center.
        history.unshift({ ...n, pixbuf: undefined, onAction: undefined });
        capHistory();
        emitChanged();
        showToast(n);
        log('the-notifications: showed crash-recovery notice');
        void info; // reserved for a future details view
    } catch (e) {
        logError(e, 'the-notifications: crash-notice check failed');
    }
}

app.connect('activate', () => { /* service: nothing to present */ });
app.run([]);
