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
//    in history.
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
    <method name="ClearHistory"/>
    <method name="SetDnd"><arg type="b" direction="in" name="enabled"/></method>
    <method name="GetDnd"><arg type="b" direction="out" name="enabled"/></method>
    <signal name="Changed"/>
  </interface>
</node>`;

const MAX_TOASTS = 3;
const MAX_HISTORY = 50;
const DEFAULT_TIMEOUT_MS = 5000;
const URGENCY_CRITICAL = 2;

let nextId = 1;
const history = []; // newest first: {id, app, summary, body, iconName, urgency, when, actions:[{key,label}], unread}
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

function iconWidget(n) {
    const img = new Gtk.Image({ pixel_size: 32 });
    if (n.pixbuf) {
        img.set_from_pixbuf(n.pixbuf);
        return img;
    }
    if (n.iconName) {
        if (n.iconName.startsWith('/')) {
            try {
                img.set_from_pixbuf(GdkPixbuf.Pixbuf.new_from_file_at_size(n.iconName, 32, 32));
                return img;
            } catch (e) { /* fall through */ }
        } else {
            img.set_from_icon_name(n.iconName);
            return img;
        }
    }
    img.set_from_icon_name('dialog-information-symbolic');
    return img;
}

function closeToast(id, reason) {
    const t = liveToasts.get(id);
    if (!t) return;
    if (t.timer) GLib.source_remove(t.timer);
    liveToasts.delete(id);
    try { toastBox?.remove(t.widget); } catch (e) { /* already gone */ }
    maybeDropToastWindow();
    emitClosed(id, reason);
}

function showToast(n) {
    ensureToastWindow();
    // Cap the stack: the oldest non-critical toast yields.
    if (liveToasts.size >= MAX_TOASTS) {
        const oldest = liveToasts.keys().next().value;
        closeToast(oldest, 1);
    }
    const card = new Gtk.Box({ orientation: Gtk.Orientation.HORIZONTAL, spacing: 10 });
    card.add_css_class('toast');
    if (n.urgency === URGENCY_CRITICAL) card.add_css_class('toast-critical');
    card.append(iconWidget(n));
    const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 2, hexpand: true });
    const s = new Gtk.Label({ label: n.summary, xalign: 0, wrap: true });
    s.add_css_class('toast-summary');
    v.append(s);
    if (n.body) {
        const b = new Gtk.Label({ label: n.body, xalign: 0, wrap: true });
        b.add_css_class('toast-body');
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
                emitAction(n.id, a.key);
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
        if (n.actions.some((a) => a.key === 'default')) emitAction(n.id, 'default');
        closeToast(n.id, 2);
    });
    card.add_controller(click);

    toastBox.append(card);
    const entry = { widget: card, timer: 0 };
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
function emitChanged() {
    try { shellImpl?.emit_signal('Changed', null); } catch (e) { /* bus down */ }
}

function pixbufFromImageData(v) {
    try {
        const [w, h, rowstride, hasAlpha, bps, channels, data] = v.deep_unpack();
        return GdkPixbuf.Pixbuf.new_from_bytes(
            new GLib.Bytes(data), GdkPixbuf.Colorspace.RGB, hasAlpha, bps, w, h, rowstride)
            .scale_simple(32, 32, GdkPixbuf.InterpType.BILINEAR);
    } catch (e) {
        return null;
    }
}

const fdoService = {
    Notify(appName, replacesId, appIcon, summary, body, actions, hints, expireTimeout) {
        const id = replacesId > 0 ? replacesId : nextId++;
        if (replacesId > 0) closeToast(replacesId, 3);

        const urgency = (() => {
            try { return hints.urgency?.deep_unpack?.() ?? 1; } catch (e) { return 1; }
        })();
        // image-data (and its deprecated spellings) → a small pixbuf.
        const imgHint = hints['image-data'] || hints.image_data || hints.icon_data;
        const pathHint = hints['image-path'] || hints.image_path;
        const pathStr = (() => {
            try { return pathHint?.deep_unpack?.() || null; } catch (e) { return null; }
        })();
        const desktopEntry = (() => {
            try { return hints['desktop-entry']?.deep_unpack?.() || null; } catch (e) { return null; }
        })();
        const acts = [];
        for (let i = 0; i + 1 < actions.length; i += 2) {
            acts.push({ key: actions[i], label: actions[i + 1] });
        }
        const n = {
            id,
            app: appName || desktopEntry || '',
            summary: `${summary}`.slice(0, 300),
            body: `${body}`.replace(/<[^>]*>/g, '').slice(0, 600), // we don't claim body-markup
            iconName: appIcon || pathStr || (desktopEntry ? `${desktopEntry}` : ''),
            pixbuf: imgHint ? pixbufFromImageData(imgHint) : null,
            urgency,
            expireMs: expireTimeout,
            actions: acts,
            when: GLib.DateTime.new_now_local().format('%H:%M'),
            unread: true,
        };
        // History first (DND still records), then maybe a toast.
        history.unshift({ ...n, pixbuf: undefined });
        if (history.length > MAX_HISTORY) history.length = MAX_HISTORY;
        const transient = (() => {
            try { return hints.transient?.deep_unpack?.() === true; } catch (e) { return false; }
        })();
        if (!dnd || urgency === URGENCY_CRITICAL) showToast(n);
        else emitClosed(id, 1); // suppressed: report expired so apps don't wait
        if (transient) {
            const idx = history.findIndex((e) => e.id === id);
            if (idx >= 0) history.splice(idx, 1);
        }
        emitChanged();
        return id;
    },
    CloseNotification(id) {
        closeToast(id, 3);
    },
    GetCapabilities() {
        return ['body', 'actions', 'persistence', 'icon-static'];
    },
    GetServerInformation() {
        return ['the-notifications', 'theshell', '1', '1.2'];
    },
};

const shellService = {
    History() {
        return JSON.stringify({ dnd, notifications: history });
    },
    Dismiss(id) {
        const idx = history.findIndex((e) => e.id === id);
        if (idx >= 0) history.splice(idx, 1);
        closeToast(id, 2);
        emitChanged();
    },
    ClearHistory() {
        history.length = 0;
        for (const id of [...liveToasts.keys()]) closeToast(id, 2);
        emitChanged();
    },
    SetDnd(enabled) {
        dnd = !!enabled;
        emitChanged();
    },
    GetDnd() {
        return dnd;
    },
};

// ---- app scaffolding -------------------------------------------------------------------

const app = new Gtk.Application({
    application_id: 'org.theshell.Notifications',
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
                shellImpl.export(conn, '/org/freedesktop/Notifications');
                log('the-notifications: serving org.freedesktop.Notifications');
            } catch (e) {
                logError(e, 'the-notifications: export failed');
            }
        },
        null,
        () => {
            // Another daemon owns the name (nested under a host desktop):
            // nothing to do here — exit quietly rather than fight for it.
            log('the-notifications: name taken (host daemon running); exiting');
            app.quit();
        });
    // A service with no windows needs an explicit hold to stay alive.
    _holdOn = app.hold();
});

app.connect('activate', () => { /* service: nothing to present */ });
app.run([]);
