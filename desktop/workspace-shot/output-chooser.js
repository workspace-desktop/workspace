#!/usr/bin/env -S gjs -m
//
// workspace-shot/output-chooser — the screen picker for screencast (OBS, Discord, browsers).
//
// xdg-desktop-portal-wlr asks a chooser which output to share. Its built-in default is
// slurp, which just replaces the cursor with a crosshair and gives no indication that
// anything is being asked (user report: "the selector is really unintuitive, it just
// gives you a cursor and no indication of what to do"). This is a real window showing
// the screens laid out the way they physically sit, and you click the one you want.
//
// Contract with xdpw (`man 5 xdg-desktop-portal-wlr`, OUTPUT CHOOSER), configured as
// `chooser_type=simple`:
//   - chose a screen  -> print "Monitor: <output name>" on stdout, exit 0
//   - declined        -> print NOTHING on stdout, exit 0
//   - exit code 127 is reserved by xdpw for "no chooser found" and must never be used,
//     so every failure path below still exits 0 with empty stdout (= declined).
//
// The output list comes from the Core's own org.workspacedesktop.Outputs1.GetState, which is
// the read path and ungated — the same source the display settings page draws.
//
// While the dialog is open, every screen it offers shows its number in a badge, the
// same number Settings → Displays gives it, so a screen can be picked without knowing
// its model. The badges belong to this process, so they go when it ends, however it
// ends: a choice, Cancel, Esc, or xdpw killing it.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Cairo from 'cairo';
import system from 'system';
import { captureTargets, numberKey, targetByNumber } from './screens.js';

// Optional: without gtk4-layer-shell there are no badges, and the dialog still works.
const LayerShell = await import('gi://Gtk4LayerShell')
    .then((m) => m.default)
    .catch(() => null);

const OUTPUTS = ['org.workspacedesktop.Core', '/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1'];

const badges = [];

/** Take the screen badges down. */
function hideBadges() {
    for (const w of badges.splice(0)) {
        try { w.destroy(); } catch (e) { /* already gone with its monitor */ }
    }
}

/** Print the selection and leave. Nothing on stdout means "user declined". */
function finish(name) {
    hideBadges();
    if (name) print(`Monitor: ${name}`);
    system.exit(0);
}

/**
 * Logical size of an output, i.e. how much of the layout it occupies.
 *
 * `GetState` already reports this as the top-level width/height with rotation applied
 * and scale divided out — a 90°-rotated 1920x1080 panel comes back as 1080x1920 — so
 * prefer it. The mode/scale/orientation arithmetic is only a fallback for a payload
 * that predates those fields; it mirrors `logicalSize` in
 * workspace-settings/pages/displays.js so both draw the same arrangement.
 */
function logicalSize(o) {
    if (o.width > 0 && o.height > 0) return { w: o.width, h: o.height };
    const m = o.current_mode || { width: 1920, height: 1080 };
    const portrait =
        o.orientation === '90' ||
        o.orientation === '270' ||
        o.orientation === 'flipped-90' ||
        o.orientation === 'flipped-270';
    const sc = o.scale > 0 ? o.scale : 1.0;
    return {
        w: Math.round((portrait ? m.height : m.width) / sc),
        h: Math.round((portrait ? m.width : m.height) / sc),
    };
}

function describe(t) {
    // The LOGICAL size, matching the tile we draw and the way the user thinks about the
    // screen. `current_mode` is the raw scanout mode, so a 90°-rotated panel reported
    // 1920 × 1080 under a tile drawn portrait — visibly contradicting itself.
    const { w, h } = logicalSize(t.output);
    const res = w > 0 && h > 0 ? `${w} × ${h}` : '';
    return { title: t.label, sub: res };
}

// Where the badges sit: at the top centre of each screen, just below what the bars
// reserve there. Not in the middle like the Settings badges: the dialog opens centred
// on its screen, and a centred badge hid its middle tile (VM report). Small enough to
// clear a centred dialog on a 768 px high screen: a 435 px dialog starts at
// (768 - 435) / 2 = 166 px; the default top bar reserves 32 px, the margin is 8 px
// and the badge 84 px (BADGE_CSS, measured in GTK), so the badge ends at 124 px.
const BADGE_MARGIN = 8;

/**
 * A number badge on every screen the dialog offers, like the identify badges in
 * Settings → Displays but smaller: a layer-shell overlay, content-sized, anchored to
 * the top edge only (so centred along it) with exclusive zone 0, which makes the Core
 * place it in the area the bars leave free. It takes no keyboard and no pointer, so it
 * never gets between the user and the dialog. Only with more than one screen: with one
 * there is nothing to tell apart.
 */
function showBadges(targets) {
    if (targets.length < 2 || !LayerShell) return;
    // gtk4-layer-shell has to be loaded before libwayland to make layer surfaces at all
    // (run-output-chooser.sh preloads it). Loaded later, as the import above does on its
    // own, it only warns and the badge would come up as an ordinary window, which the
    // Core would tile next to the dialog.
    if (!(GLib.getenv('LD_PRELOAD') || '').includes('libgtk4-layer-shell')) return;
    try {
        if (!LayerShell.is_supported()) return;
    } catch (e) {
        return;
    }
    const mons = Gdk.Display.get_default()?.get_monitors?.();
    if (!mons) return;
    const byName = new Map(targets.map((t) => [t.name, t]));
    for (let i = 0; i < mons.get_n_items(); i++) {
        const mon = mons.get_item(i);
        const t = byName.get(mon?.get_connector?.());
        if (!t) continue;
        try {
            // Undecorated: a decorated GTK window resets its input region to its
            // border on every resize, which would undo the empty one set below.
            const w = new Gtk.Window({ decorated: false });
            w.add_css_class('identify-window');
            LayerShell.init_for_window(w);
            LayerShell.set_namespace(w, 'workspace-identify');
            LayerShell.set_layer(w, LayerShell.Layer.OVERLAY);
            LayerShell.set_keyboard_mode(w, LayerShell.KeyboardMode.NONE);
            LayerShell.set_anchor(w, LayerShell.Edge.TOP, true);
            LayerShell.set_margin(w, LayerShell.Edge.TOP, BADGE_MARGIN);
            LayerShell.set_exclusive_zone(w, 0);
            LayerShell.set_monitor(w, mon);
            // An empty input region: the Core hit-tests the surface's input region, so a
            // click on the badge goes through to whatever is under it, the dialog included.
            // Set again after every layout, which runs after GTK's own allocation, in
            // case GTK sets the region there itself.
            w.connect('realize', () => {
                const surface = w.get_surface();
                if (!surface) return;
                const passThrough = () => surface.set_input_region(new Cairo.Region());
                passThrough();
                surface.connect_after('layout', passThrough);
            });
            const badge = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
            badge.add_css_class('picker-badge');
            const num = new Gtk.Label({ label: `${t.number}` });
            num.add_css_class('picker-number');
            badge.append(num);
            const name = new Gtk.Label({ label: t.label, ellipsize: 3 /* END */, max_width_chars: 28 });
            name.add_css_class('picker-name');
            badge.append(name);
            w.set_child(badge);
            w.present();
            badges.push(w);
        } catch (e) {
            printerr(`output-chooser: no badge on ${t.name}: ${e}`);
        }
    }
}

// The badge style: the colours of the identify badges in Settings → Displays
// (identify-* in workspace-settings/style.css), at a size that fits above a centred dialog
// (BADGE_MARGIN). Sizes in px, so the height does not grow with the font setting.
// Only the window is made transparent. A rule for `window.identify-window > *` would
// also match the badge, the window's child, and outweigh the badge's own rule, taking
// its dark background away.
const BADGE_CSS = `
    window.identify-window { background: none; background-color: transparent; box-shadow: none; }
    .picker-badge { background-color: rgba(0, 0, 0, 0.82); color: #ffffff;
                    border-radius: 18px; padding: 6px 22px 8px;
                    border: 2px solid alpha(#ffffff, 0.16); }
    .picker-number { font-size: 40px; font-weight: 800; font-feature-settings: "tnum";
                     line-height: 1.0; }
    .picker-name { font-size: 14px; font-weight: 600; opacity: 0.78; }
`;

/** Fetch the output state synchronously — we have nothing to show until it lands. */
function fetchOutputs() {
    try {
        const proxy = Gio.DBusProxy.new_for_bus_sync(
            Gio.BusType.SESSION,
            Gio.DBusProxyFlags.NONE,
            null,
            OUTPUTS[0],
            OUTPUTS[1],
            OUTPUTS[2],
            null
        );
        const reply = proxy.call_sync('GetState', null, Gio.DBusCallFlags.NONE, 5000, null);
        return JSON.parse(reply.deep_unpack()[0]);
    } catch (e) {
        printerr(`output-chooser: could not read the output list: ${e}`);
        return null;
    }
}

const app = new Gtk.Application({
    application_id: 'org.workspacedesktop.OutputChooser',
    // NON_UNIQUE: two screencasts can be negotiated at once (OBS and a browser call), and
    // each needs its OWN picker. The default single-instance behaviour would hand the
    // second request to the first process and leave the second portal request hanging.
    flags: Gio.ApplicationFlags.NON_UNIQUE,
});

app.connect('activate', () => {
    const state = fetchOutputs();
    // Enabled, real screens (not mirrors), each with the number Settings gives it.
    const outs = captureTargets(state);
    if (!outs.length) {
        printerr('output-chooser: no shareable outputs; treating as declined');
        finish(null);
        return;
    }
    // One screen still gets the dialog. xdg-desktop-portal-wlr asks nobody else, so
    // this window is the only place the user agrees to share the screen at all.
    // Picking the only screen without asking would let any app that reaches the
    // screencast portal record a one-screen machine without a prompt.

    const win = new Gtk.ApplicationWindow({
        application: app,
        title: 'Share your screen',
        resizable: false,
        modal: true,
    });

    const root = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL,
        spacing: 12,
        margin_top: 18,
        margin_bottom: 18,
        margin_start: 18,
        margin_end: 18,
    });

    const heading = new Gtk.Label({ label: 'Share your screen', xalign: 0 });
    heading.add_css_class('title-2');
    const sub = new Gtk.Label({
        label: 'Choose a screen to share. Its contents will be visible to the app.',
        xalign: 0,
        wrap: true,
        // Caps the width this label asks for. Without it the label asks for its whole
        // unwrapped line, which alone makes the one-screen dialog wider than the canvas.
        max_width_chars: 40,
    });
    sub.add_css_class('dim-label');
    root.append(heading);
    root.append(sub);

    // --- the screens, laid out the way they physically sit -------------------------
    // Real buttons in a Gtk.Fixed rather than a DrawingArea with hit-testing: they are
    // focusable, keyboard-activatable and screen-reader visible for free.
    // One screen has no arrangement to show, so it gets a smaller canvas. The core
    // leaves a fixed-size window without a parent where its first tile put it, which
    // can be the right half of the screen. At 1024 x 768 the 620 px canvas pushed
    // Cancel past the right edge there.
    const single = outs.length === 1;
    const CANVAS_W = single ? 360 : 620;
    const CANVAS_H = single ? 200 : 260;
    const fixed = new Gtk.Fixed({ width_request: CANVAS_W, height_request: CANVAS_H });
    const frame = new Gtk.Frame({ child: fixed });
    root.append(frame);

    const geo = outs.map((t) => ({ t, o: t.output, size: logicalSize(t.output) }));
    const minX = Math.min(...geo.map((g) => g.o.x || 0));
    const minY = Math.min(...geo.map((g) => g.o.y || 0));
    const maxX = Math.max(...geo.map((g) => (g.o.x || 0) + g.size.w));
    const maxY = Math.max(...geo.map((g) => (g.o.y || 0) + g.size.h));
    const pad = 16;
    // Fit the whole arrangement; never scale UP past 1:1 of the canvas.
    const scale = Math.min(
        (CANVAS_W - pad * 2) / Math.max(maxX - minX, 1),
        (CANVAS_H - pad * 2) / Math.max(maxY - minY, 1)
    );
    // Centre whatever the fit leaves over, so a single wide row isn't jammed top-left.
    const offX = pad + ((CANVAS_W - pad * 2) - (maxX - minX) * scale) / 2;
    const offY = pad + ((CANVAS_H - pad * 2) - (maxY - minY) * scale) / 2;

    const buttons = [];
    const buttonFor = new Map(); // connector -> its tile, for the number keys
    geo.forEach(({ t, o, size }) => {
        const { title, sub: res } = describe(t);
        const box = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 2,
            valign: Gtk.Align.CENTER,
        });
        // The number on this screen's badge, which is its number in Settings. Not the
        // tile's place here: a disabled or mirrored screen keeps its number there.
        const num = new Gtk.Label({ label: `${t.number}` });
        num.add_css_class('title-1');
        const nameLbl = new Gtk.Label({ label: title, ellipsize: 3 /* END */ });
        const resLbl = new Gtk.Label({ label: res });
        resLbl.add_css_class('dim-label');
        resLbl.add_css_class('caption');
        box.append(num);
        box.append(nameLbl);
        if (res) box.append(resLbl);

        const btn = new Gtk.Button({ child: box });
        btn.add_css_class('card');
        // A tooltip carries the exact connector (DP-1, HDMI-A-1) without cluttering the
        // tile — that is what the user matches against their cabling.
        btn.set_tooltip_text(`${title} (${o.name})${o.primary ? ', primary' : ''}`);
        btn.connect('clicked', () => finish(o.name));

        const w = Math.max(64, Math.round(size.w * scale));
        const h = Math.max(48, Math.round(size.h * scale));
        btn.set_size_request(w, h);
        fixed.put(btn, Math.round(((o.x || 0) - minX) * scale + offX),
                       Math.round(((o.y || 0) - minY) * scale + offY));
        buttons.push(btn);
        buttonFor.set(t.name, btn);
    });

    // --- footer --------------------------------------------------------------------
    const footer = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
    const cancel = new Gtk.Button({ label: 'Cancel' });
    cancel.connect('clicked', () => finish(null));
    footer.append(cancel);
    root.append(footer);

    // Escape declines; 1..9, on the main row or the keypad, pick the screen with that
    // number on its badge when there are several. With one screen a stray "1" typed
    // into another window must not share it, so that takes a click or Tab and Enter.
    // Closing the window declines too, so the portal request never hangs waiting for a
    // chooser that is gone.
    const keys = new Gtk.EventControllerKey();
    keys.connect('key-pressed', (_c, keyval) => {
        if (keyval === Gdk.KEY_Escape) {
            finish(null);
            return true;
        }
        const n = numberKey(keyval, Gdk);
        if (buttons.length > 1 && n) {
            const t = targetByNumber(outs, n);
            if (t) {
                buttonFor.get(t.name)?.activate();
                return true;
            }
        }
        return false;
    });
    win.add_controller(keys);
    win.connect('close-request', () => {
        finish(null);
        return false;
    });

    win.set_child(root);
    const css = new Gtk.CssProvider();
    css.load_from_string(BADGE_CSS);
    const display = Gdk.Display.get_default();
    if (display) {
        Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    }
    win.present();
    showBadges(outs);
    // With one screen, Cancel takes the focus: the dialog can open while the user
    // types elsewhere, and a stray Enter must not share the screen.
    if (buttons.length > 1) buttons[0].grab_focus();
    else cancel.grab_focus();
});

// A chooser that dies must still look like "declined" to xdpw, never like a crash.
try {
    app.run([]);
} catch (e) {
    printerr(`output-chooser: ${e}`);
    finish(null);
}
