// The toast windows: the layer each stack asks for, with the setting on and off,
// and the room left for a recording's stop control.
//
//   dbus-run-session -- gjs -m desktop/workspace-notifications/tests/toast-windows.test.js
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';
import { toastStacks, openStackWindow, setNormalLayer, stackTop, TOAST_MARGIN } from '../toast-windows.js';
import { buildIndicator, INDICATOR_NAME, INDICATOR_HEIGHT } from '../../workspace-shot/indicator.js';

let failures = 0;
let passes = 0;
function check(name, ok, detail = '') {
    if (ok) {
        passes += 1;
    } else {
        failures += 1;
        printerr(`FAIL ${name}${detail ? `: ${detail}` : ''}`);
    }
}

// What the daemon asked of each window.
class Window {
    constructor() { this.asked = { margin: {} }; this.destroyed = false; }
    add_css_class() {}
    set_child() {}
    destroy() { this.destroyed = true; }
}
class Box {
    constructor() { this.cards = []; }
    get_first_child() { return this.cards[0] ?? null; }
    remove(card) { this.cards = this.cards.filter((c) => c !== card); }
}
const Gtk = { Window, Box, Orientation: { VERTICAL: 1 } };
const LayerShell = {
    Layer: { TOP: 'top', OVERLAY: 'overlay' },
    Edge: { TOP: 'top', RIGHT: 'right' },
    init_for_window() {},
    set_namespace(win, name) { win.asked.namespace = name; },
    set_layer(win, layer) { win.asked.layer = layer; },
    set_anchor() {},
    set_margin(win, edge, value) { win.asked.margin[edge] = value; },
    set_exclusive_zone(win, zone) { win.asked.zone = zone; },
};
const open = (stack) => openStackWindow({ Gtk, LayerShell, app: null, stack, top: stackTop(false) });

const stacks = toastStacks(LayerShell);
setNormalLayer(LayerShell, stacks.normal, {});
let normal = open(stacks.normal);
check('normal toasts show over fullscreen apps by default', normal.asked.layer === 'overlay', normal.asked.layer);
check('toasts are in the top corner', normal.asked.margin.top === TOAST_MARGIN && normal.asked.zone === 0);

stacks.normal.box.cards = ['first', 'second'];
const box = stacks.normal.box;
setNormalLayer(LayerShell, stacks.normal, { overFullscreen: true });
check('the same layer keeps the window', stacks.normal.win === normal && !normal.destroyed);
setNormalLayer(LayerShell, stacks.normal, { overFullscreen: false });
check('another layer takes another window', normal.destroyed && stacks.normal.win === null);
check('the cards leave the old window', box.cards.length === 0);
normal = open(stacks.normal);
check('with the setting off, normal toasts go below fullscreen apps', normal.asked.layer === 'top', normal.asked.layer);
check('urgent toasts stay above', open(stacks.critical).asked.layer === 'overlay');
setNormalLayer(LayerShell, stacks.normal, {});
check('back on, they are above again', open(stacks.normal).asked.layer === 'overlay');
check('they start below a recording\'s stop control', stackTop(true) > INDICATOR_HEIGHT, `${stackTop(true)}`);

// The stop control owns its name only while it is on screen.
{
    const signals = {};
    const any = () => new Proxy(function () {}, { get: () => () => {}, construct: any });
    class Indicator {
        constructor() {
            return new Proxy(this, { get: (_t, k) => ({
                get_display: () => ({ get_monitors: () => ({ connect: () => 1 }) }),
                connect: (signal, cb) => { signals[signal] = cb; },
            })[k] ?? (() => {}) });
        }
    }
    const fake = new Proxy({ Window: Indicator }, { get: (t, k) => t[k] ?? (/^[A-Z]/.test(k) ? new Proxy(any(), { get: () => 0, construct: any }) : 0) });
    buildIndicator({ Gtk: fake, LayerShell: null, onStop() {} });
    const owned = () => Gio.DBus.session.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
        'NameHasOwner', new GLib.Variant('(s)', [INDICATOR_NAME]), null, Gio.DBusCallFlags.NONE, 2000, null).deep_unpack()[0];
    const settle = (want) => {
        const until = GLib.get_monotonic_time() + 2_000_000;
        while (owned() !== want && GLib.get_monotonic_time() < until) GLib.MainContext.default().iteration(false);
        return owned() === want;
    };
    check('no name before it shows', !owned());
    signals.map();
    check('it owns the name while it shows', settle(true));
    signals.unmap();
    check('the name goes with it', settle(false));
}

print(`toast-windows.test.js: ${passes} passed, ${failures} failed`);
if (failures) System.exit(1);
