// Checks for the recording's stop control (indicator.js): the time it shows, how it
// reads the Core's REC_STATE replies, and the poll that ends once the recording is
// over or the channel fails, once, and not after stop().
//
//   dbus-run-session -- gjs -m desktop/workspace-shot/tests/indicator.test.js
import GLib from 'gi://GLib';
import System from 'system';
import { buildIndicator, parseRecState, recClock, watchRecording } from '../indicator.js';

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

check('clock starts at 0:00', recClock(0) === '0:00');
check('clock rounds down', recClock(59_999) === '0:59');
check('clock counts minutes', recClock(61_000) === '1:01');
check('clock past an hour stays in minutes', recClock(3_725_000) === '62:05');
check('clock never goes negative', recClock(-5) === '0:00');

check('a running recording', parseRecState('recording 1234') === 1234);
check('idle is over', parseRecState('idle') === null);
check('nothing is over', parseRecState(null) === null);
check('a reply that makes no sense is over', parseRecState('recording soon') === null);
check('trailing text is over', parseRecState('recording 12 x') === null);

/** Run the main loop until `until()` or `ms` passes. */
function spin(until, ms = 2000) {
    const loop = new GLib.MainLoop(null, false);
    const end = GLib.get_monotonic_time() + ms * 1000;
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 5, () => {
        if (until() || GLib.get_monotonic_time() >= end) {
            loop.quit();
            return GLib.SOURCE_REMOVE;
        }
        return GLib.SOURCE_CONTINUE;
    });
    loop.run();
}

// Two answers with a time, then idle: two onTime calls, then one onEnd(null).
{
    const replies = [['recording 1000', null], ['recording 2000', null], ['idle', null], ['idle', null]];
    const lines = [];
    const times = [];
    const ends = [];
    watchRecording({
        request: (line, cb) => {
            lines.push(line);
            const [reply, err] = replies.shift() ?? ['idle', null];
            cb(reply, err);
        },
        onTime: (ms) => times.push(ms),
        onEnd: (err) => ends.push(err),
        intervalMs: 10,
    });
    spin(() => ends.length > 0);
    spin(() => false, 60); // a few more ticks: nothing more may happen
    check('the poll asks REC_STATE', lines.every((l) => l === 'REC_STATE'), lines.join(','));
    check('the poll shows each time', JSON.stringify(times) === '[1000,2000]', JSON.stringify(times));
    check('the poll ends once', ends.length === 1 && ends[0] === null, JSON.stringify(ends));
    check('the poll stops asking once over', lines.length === 3, `${lines.length}`);
}

// A channel error ends it with the error.
{
    const ends = [];
    watchRecording({
        request: (_line, cb) => cb(null, 'control channel closed'),
        onTime: () => {},
        onEnd: (err) => ends.push(err),
        intervalMs: 10,
    });
    spin(() => ends.length > 0);
    check('a failed channel ends the poll with its error',
        ends.length === 1 && ends[0] === 'control channel closed', JSON.stringify(ends));
}

// stop(): no more requests and no onEnd, even for an answer still on its way.
{
    let asked = 0;
    let late = null;
    const ends = [];
    const times = [];
    const w = watchRecording({
        request: (_line, cb) => {
            asked += 1;
            late = cb;
        },
        onTime: (ms) => times.push(ms),
        onEnd: (err) => ends.push(err),
        intervalMs: 10,
    });
    spin(() => asked > 0);
    w.stop();
    const before = asked;
    late('idle', null);
    spin(() => false, 60);
    check('stop() ends the requests', asked === before, `${before} then ${asked}`);
    check('stop() means no onEnd', ends.length === 0, JSON.stringify(ends));
    check('stop() means no onTime', times.length === 0, JSON.stringify(times));
}

// Its screen goes away while another one is recorded: it opens again without that
// screen. While no screen is there, or while it is hidden, it stays as it is.
{
    const any = () => new Proxy(function () {}, { get: () => () => {}, construct: any });
    const steps = [];
    const screens = { n: 2, get_n_items: () => screens.n, connect: (_s, cb) => ((screens.changed = cb), 1), disconnect() {} };
    let shown = false;
    class Window {
        constructor() {
            return new Proxy(this, { get: (_t, k) => ({
                get_display: () => ({ get_monitors: () => screens }),
                get_visible: () => shown,
                set_visible: (on) => { shown = on; steps.push('hide'); },
                present: () => { shown = true; steps.push('present'); },
            })[k] ?? (() => {}) });
        }
    }
    const Gtk = new Proxy({ Window }, { get: (t, k) => t[k] ?? (/^[A-Z]/.test(k) ? new Proxy(any(), { get: () => 0, construct: any }) : 0) });
    const LayerShell = new Proxy({}, { get: (_t, k) => (k === 'set_monitor' ? (_w, m) => steps.push(m ? 'pin' : 'unpin') : /^[A-Z]/.test(k) ? {} : () => {}) });
    let there = true;
    const { win } = buildIndicator({ Gtk, LayerShell, monitor: { is_valid: () => there }, onStop() {} });
    screens.changed();
    spin(() => false, 40);
    check('a hidden stop control stays hidden', steps.join() === 'pin', steps.join());
    win.present();
    there = false;
    screens.n = 0;
    screens.changed();
    spin(() => false, 40);
    check('without any screen it waits', steps.join() === 'pin,present', steps.join());
    screens.n = 1;
    screens.changed();
    screens.changed();
    spin(() => steps.length > 4, 500);
    spin(() => false, 40);
    check('it opens again on another screen, once', steps.join() === 'pin,present,hide,unpin,present', steps.join());
}

print(`indicator.test.js: ${passes} passed, ${failures} failed`);
if (failures) System.exit(1);
