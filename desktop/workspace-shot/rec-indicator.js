#!/usr/bin/env -S gjs -m
//
// The recording's stop control as a process of its own. The Core starts it
// (run-indicator.sh) when a recording starts and hands it a control channel that
// can only stop the recording and ask how long it has run. The recording ends when
// this process does, so it never runs without a way to stop it. It draws with
// cairo, not GL (run-indicator.sh): with GL the process took about 250 MB RSS in a
// nested session, with cairo about 70 MB.
//
// It shows the time, stops the recording on the stop button, and exits once the
// Core says the recording is over (stopped here, by the screenshot key, or ended on
// its own).

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import system from 'system';
import { installUserTheme } from '../workspace-theme/theme.js';
import { ControlChannel, ControlQueue } from './control.js';
import { INDICATOR_CSS, buildIndicator, recClock, watchRecording } from './indicator.js';

const LayerShell = await import('gi://Gtk4LayerShell')
    .then((m) => m.default)
    .catch(() => null);

Gtk.init();
const loop = new GLib.MainLoop(null, false);
const channel = new ControlChannel();
if (!channel.open()) {
    // Without the channel nothing can stop the recording from here. Exiting closes
    // the fd, if there was one, and the Core then stops the recording.
    printerr('rec-indicator: no control channel');
    system.exit(1);
}
const control = new ControlQueue({
    send: (line, cb) => channel.send(line, cb),
    ready: () => channel.ready,
});
const request = (line, cb) => control.request(line, cb, { landing: false });

const display = Gdk.Display.get_default();
if (display) {
    const css = new Gtk.CssProvider();
    css.load_from_string(INDICATOR_CSS);
    Gtk.StyleContext.add_provider_for_display(display, css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
}
// Kept: it watches the theme file.
const themeMonitor = installUserTheme({ Gtk, Gdk, Gio, GLib });

let done = false;
function finish() {
    if (done) return;
    done = true;
    watch.stop();
    loop.quit();
}

const { win, time } = buildIndicator({
    Gtk,
    LayerShell,
    onStop: () => request('REC_STOP', () => finish()),
});
const watch = watchRecording({
    request,
    onTime: (ms) => time.set_label(recClock(ms)),
    onEnd: (err) => {
        if (err) printerr(`rec-indicator: ${err}`);
        finish();
    },
});
win.present();
loop.run();
void themeMonitor;
