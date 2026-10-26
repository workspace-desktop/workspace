// Checks for the control request queue (control.js): requests go out one at a
// time in order, never two on the wire, at least the capture gap apart (the Core
// drops a capture that comes within 50 ms of the last one and still answers OK), a
// request that is no longer wanted is never sent, and a channel that is down fails
// at once instead of waiting. Then the channel (ControlChannel) over a real Unix
// socket: OK and ERR replies, the Core closing its end, which must take the channel
// down, and no second open of an fd that was used once.
//
//   dbus-run-session -- gjs -m m0/the-shot/tests/control.test.js
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';
import { CAPTURE_GAP_US, ControlChannel, ControlQueue } from '../control.js';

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

// --- the channel ----------------------------------------------------------------
// A Unix socket in a scratch dir stands in for the Core's end of the socketpair.
const dir = GLib.dir_make_tmp('theshell-control-XXXXXX');
const addr = Gio.UnixSocketAddress.new(`${dir}/core`);
const listener = new Gio.SocketListener();
listener.add_address(addr, Gio.SocketType.STREAM, Gio.SocketProtocol.DEFAULT, null);
const toolEnd = new Gio.SocketClient().connect(addr, null);
const [coreEnd] = listener.accept(null);
const coreIn = new Gio.DataInputStream({ base_stream: coreEnd.get_input_stream() });
const coreOut = coreEnd.get_output_stream();
// The Core's side: answer each request line with the next scripted reply, or close
// the connection when the script says so.
const script = [];
const serve = () => coreIn.read_line_async(GLib.PRIORITY_DEFAULT, null, (st, res) => {
    const [line] = st.read_line_finish_utf8(res);
    if (line === null) return;
    const reply = script.shift();
    if (reply === 'CLOSE') {
        coreEnd.close(null);
        return;
    }
    coreOut.write_all(new TextEncoder().encode(`${reply}\n`), null);
    serve();
});
serve();

const channel = new ControlChannel();
check('the channel adopts a socket', channel.adopt(toolEnd.get_socket()) && channel.ready);
const ask = (line) => new Promise((resolve) => channel.send(line, (path, err) => resolve({ path, err })));
const wait = new GLib.MainLoop(null, false);
(async () => {
    script.push('OK /run/shots/a.png', 'ERR no such output', 'CLOSE');
    const ok = await ask('FULL DP-1 a');
    check('an OK reply gives the path', ok.path === '/run/shots/a.png' && ok.err === null);
    const err = await ask('FULL DP-9 b');
    check('an ERR reply gives the reason', err.path === null && err.err === 'no such output');
    check('an ERR reply leaves the channel up', channel.ready);
    const gone = await ask('FULL DP-1 c');
    check('the Core closing its end fails the request', gone.path === null && gone.err !== null);
    check('the Core closing its end takes the channel down', !channel.ready);
    const after = await ask('FULL DP-1 d');
    check('a request on a channel that is down fails at once', after.err === 'no control channel');
    // The fd number the Core passed is free again once poison() has closed it, and
    // may belong to another socket by now: never wrap it a second time.
    GLib.setenv('THESHELL_CONTROL_FD', '3', true);
    check('a channel that was used once does not open again', channel.open() === false && !channel.ready);
    wait.quit();
})().catch((e) => {
    logError(e);
    failures++;
    wait.quit();
});
wait.run();
listener.close();
Gio.File.new_for_path(`${dir}/core`).delete(null);
Gio.File.new_for_path(dir).delete(null);

if (failures) {
    print(`${failures} check(s) failed`);
    System.exit(1);
}
print('all control queue checks passed');
