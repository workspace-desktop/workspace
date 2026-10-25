#!/usr/bin/env -S gjs -m
//
// the-shot/output-chooser — the screen picker for screencast (OBS, Discord, browsers).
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
// The output list comes from the Core's own org.theshell.Outputs1.GetState, which is
// the read path and ungated — the same source the display settings page draws.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import system from 'system';

const OUTPUTS = ['org.theshell.Core', '/org/theshell/Outputs', 'org.theshell.Outputs1'];

/** Print the selection and leave. Nothing on stdout means "user declined". */
function finish(name) {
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
 * the-settings/pages/displays.js so both draw the same arrangement.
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

/** Outputs we can actually share: enabled, real (not a mirror), with a usable size. */
function shareable(state) {
    const outs = (state && state.outputs) || [];
    return outs.filter((o) => o && o.enabled !== false && !o.mirror_of && o.name);
}

function describe(o) {
    // The LOGICAL size, matching the tile we draw and the way the user thinks about the
    // screen. `current_mode` is the raw scanout mode, so a 90°-rotated panel reported
    // 1920 × 1080 under a tile drawn portrait — visibly contradicting itself.
    const { w, h } = logicalSize(o);
    const res = w > 0 && h > 0 ? `${w} × ${h}` : '';
    const make = [o.make, o.model].filter(Boolean).join(' ').trim();
    return { title: make || o.name, sub: res };
}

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
    application_id: 'org.theshell.OutputChooser',
    // NON_UNIQUE: two screencasts can be negotiated at once (OBS and a browser call), and
    // each needs its OWN picker. The default single-instance behaviour would hand the
    // second request to the first process and leave the second portal request hanging.
    flags: Gio.ApplicationFlags.NON_UNIQUE,
});

app.connect('activate', () => {
    const state = fetchOutputs();
    const outs = shareable(state);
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

    const geo = outs.map((o) => ({ o, size: logicalSize(o) }));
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
    geo.forEach(({ o, size }, i) => {
        const { title, sub: res } = describe(o);
        const box = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL,
            spacing: 2,
            valign: Gtk.Align.CENTER,
        });
        const num = new Gtk.Label({ label: `${i + 1}` });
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
    });

    // --- footer --------------------------------------------------------------------
    const footer = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
    const cancel = new Gtk.Button({ label: 'Cancel' });
    cancel.connect('clicked', () => finish(null));
    footer.append(cancel);
    root.append(footer);

    // Escape declines; 1..9 pick a screen directly when there are several. With one
    // screen a stray "1" typed into another window must not share it, so that
    // takes a click or Tab and Enter. Closing the window declines too, so the portal
    // request never hangs waiting for a chooser that is gone.
    const keys = new Gtk.EventControllerKey();
    keys.connect('key-pressed', (_c, keyval) => {
        if (keyval === Gdk.KEY_Escape) {
            finish(null);
            return true;
        }
        const idx = keyval - Gdk.KEY_1;
        if (buttons.length > 1 && idx >= 0 && idx < buttons.length) {
            buttons[idx].activate();
            return true;
        }
        return false;
    });
    win.add_controller(keys);
    win.connect('close-request', () => {
        finish(null);
        return false;
    });

    win.set_child(root);
    win.present();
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
