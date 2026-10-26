// Checks for the control request queue (control.js): requests go out one at a
// time in order, never two on the wire, at least the capture gap apart (the Core
// drops a capture that comes within 50 ms of the last one and still answers OK), a
// request that is no longer wanted is never sent, and a channel that is down fails
// at once instead of waiting.
//
//   dbus-run-session -- gjs -m m0/the-shot/tests/control.test.js
import GLib from 'gi://GLib';
import System from 'system';
import { CAPTURE_GAP_US, ControlQueue } from '../control.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

const loop = new GLib.MainLoop(null, false);
// Fail instead of hanging if a reply never comes.
GLib.timeout_add(GLib.PRIORITY_DEFAULT, 10000, () => {
    print('FAIL - the queue stalled');
    System.exit(1);
});

// A fake channel: records each send and its time, answers OK 5 ms later.
let onWire = 0;
let mostOnWire = 0;
const sent = [];
const send = (line, cb) => {
    onWire += 1;
    mostOnWire = Math.max(mostOnWire, onWire);
    sent.push({ line, at: GLib.get_monotonic_time() });
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 5, () => {
        onWire -= 1;
        cb(`/run/shots/${line.split(' ').pop()}.png`, null);
        return GLib.SOURCE_REMOVE;
    });
};

const q = new ControlQueue({ send, ready: () => true });
const replies = [];
const done = (tag) => (path, err) => replies.push({ tag, path, err });
let wantB = true;
q.request('FULL DP-1 a', done('a'));
q.request('FULL DP-3 b', done('b'), () => wantB);
// control.js logs the error, so a JS ERROR line in the output is expected.
q.request('FULL HDMI-A-2 c', (path, err) => {
    done('c')(path, err);
    throw new Error('a handler that throws must not stall the queue');
});
q.request('WINDOW 7 d', (path, err) => {
    done('d')(path, err);
    loop.quit();
});
// The second request stops being wanted while the first is on the wire.
GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1, () => {
    wantB = false;
    return GLib.SOURCE_REMOVE;
});
loop.run();

check('requests go out in order, the unwanted one never',
    JSON.stringify(sent.map((s) => s.line)) === JSON.stringify(['FULL DP-1 a', 'FULL HDMI-A-2 c', 'WINDOW 7 d']));
check('never two requests on the wire', mostOnWire === 1);
const gaps = sent.slice(1).map((s, i) => s.at - sent[i].at);
check(`sends are at least ${CAPTURE_GAP_US / 1000} ms apart (got ${gaps.map((g) => Math.round(g / 1000)).join(', ')} ms)`,
    gaps.every((g) => g >= CAPTURE_GAP_US));
check('the unwanted request is answered "canceled"',
    replies.some((r) => r.tag === 'b' && r.path === null && r.err === 'canceled'));
check('every request is answered once, in order',
    JSON.stringify(replies.map((r) => r.tag)) === JSON.stringify(['a', 'b', 'c', 'd']));
check('replies carry the path', replies.find((r) => r.tag === 'd')?.path === '/run/shots/d.png');

// A channel that is down: every request fails at once, with no gap to wait out.
const downReplies = [];
const down = new ControlQueue({
    send: (_line, cb) => cb(null, 'no control channel'),
    ready: () => false,
});
const t0 = GLib.get_monotonic_time();
down.request('FULL x', (p, e) => downReplies.push(e));
down.request('FULL y', (p, e) => downReplies.push(e));
check('a channel that is down fails every request at once',
    downReplies.length === 2 && downReplies.every((e) => e === 'no control channel') &&
    GLib.get_monotonic_time() - t0 < CAPTURE_GAP_US);

if (failures) {
    print(`${failures} check(s) failed`);
    System.exit(1);
}
print('all control queue checks passed');
