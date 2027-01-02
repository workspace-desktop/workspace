// Notifications hear how far down the real stop control reaches, also with large text.
//   python3 -B desktop/workspace-settings/tests/private-buses.py --broadway \
//       gjs -m desktop/workspace-shot/tests/indicator-height.test.gjs
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GLib from 'gi://GLib';
import System from 'system';
import { buildIndicator, watchIndicator, INDICATOR_CSS } from '../indicator.js';

Gtk.init();
const css = new Gtk.CssProvider();
css.load_from_string(INDICATOR_CSS);
Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);

let failed = 0;
let bottom = null;
watchIndicator((value) => { bottom = value; });
// Wait until what the notifications hear is right, at most 3 seconds.
function check(name, right) {
    const until = GLib.get_monotonic_time() + 3_000_000;
    const tick = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 20, () => GLib.SOURCE_CONTINUE);
    while (!right() && GLib.get_monotonic_time() < until) GLib.MainContext.default().iteration(true);
    GLib.source_remove(tick);
    print(`${right() ? 'ok' : 'FAIL'} - ${name} (${bottom})`);
    if (!right()) failed++;
}

const { win } = buildIndicator({ Gtk, LayerShell: null, onStop() {} });
// Its margin in the corner and its height with the border, as GTK has laid it out.
const edge = () => 10 + win.get_child().compute_bounds(win)[1].get_height();
check('nothing to keep clear of without a recording', () => bottom === 0);
// The notifications listen for days, so the engine cleans up many times meanwhile.
for (let i = 0; i < 5; i++) {
    const until = GLib.get_monotonic_time() + 100_000;
    while (GLib.get_monotonic_time() < until) if (!GLib.MainContext.default().iteration(false)) GLib.usleep(5000);
    System.gc();
}
win.present();
check('the control says how far down it reaches', () => bottom > 10 && bottom === edge());
const usual = bottom;
Gtk.Settings.get_default().gtk_xft_dpi = 3 * 96 * 1024;
check('it says so again when large text makes it taller', () => bottom > usual && bottom === edge());
win.set_visible(false);
check('the corner is free again after it', () => bottom === 0);
System.exit(failed ? 1 : 0);
