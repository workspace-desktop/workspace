// Checks for the control request queue (control.js): requests go out one at a
// time in order, never two on the wire, at least the capture gap apart (the Core
// drops a capture that comes within 50 ms of the last one and still answers OK), a
// request that is no longer wanted is never sent, and a channel that is down fails
// at once instead of waiting. With a Core that answers at once but runs captures
// late (as control.rs does: OK means queued), each request waits for the one before
// to land, so the captures run far enough apart for the Core's rate limit, and one
// that never lands holds the queue for the land timeout only. Then the channel
// (ControlChannel) over a real Unix
// socket: OK and ERR replies, the Core closing its end, which must take the channel
// down, and no second open of an fd that was used once, or tried once and failed.
// Capture names never repeat, also for two freezes queued behind a busy queue.
//
//   dbus-run-session -- gjs -m desktop/workspace-shot/tests/control.test.js
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';
import { CAPTURE_GAP_US, ControlChannel, ControlQueue, awaitCapture, captureName, reapLater, reaping } from '../control.js';
import { droppedNotice } from '../screens.js';

const now = () => GLib.get_monotonic_time();
const ms = (us) => Math.round(us / 1000);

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

// Every capture of this fake lands as soon as it is answered.
const q = new ControlQueue({ send, ready: () => true, landed: () => true });
const replies = [];
const done = (tag) => (path, err) => replies.push({ tag, path, err });
let wantB = true;
q.request('FULL DP-1 a', done('a'));
q.request('FULL DP-3 b', done('b'), { wanted: () => wantB });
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

// --- pacing by completion ---------------------------------------------------------
// The fake Core answers OK at once but is stalled for its first 400 ms, then runs
// what queued up one after the other, 1 ms apart, the way a compositor catching up
// after a busy frame would. A capture's file lands 40 ms after it ran; the one named
// "never" never lands. The Core drops a capture run within 50 ms of the last one.
{
    const t0 = now();
    let busyUntil = t0 + 400 * 1000;
    const sentAt = {};
    const repliedAt = {};
    const ranAt = [];
    const landedAt = {};
    const landed = new Set();
    const lateSend = (line, cb) => {
        const name = line.split(' ').pop();
        const path = `/run/shots/${name}.png`;
        sentAt[name] = now();
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 2, () => {
            cb(path, null);
            return GLib.SOURCE_REMOVE;
        });
        const runAt = Math.max(now(), busyUntil);
        busyUntil = runAt + 1000;
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, Math.max(0, ms(runAt - now())), () => {
            ranAt.push({ name, at: now() });
            if (name !== 'never') {
                GLib.timeout_add(GLib.PRIORITY_DEFAULT, 40, () => {
                    landed.add(path);
                    landedAt[name] = now();
                    return GLib.SOURCE_REMOVE;
                });
            }
            return GLib.SOURCE_REMOVE;
        });
    };
    const LAND_MS = 600;
    const late = new ControlQueue({
        send: lateSend, ready: () => true, landed: (path) => landed.has(path), landMs: LAND_MS,
    });
    const lateLoop = new GLib.MainLoop(null, false);
    const answered = (name) => () => { repliedAt[name] = now(); };
    late.request('FULL DP-1 a', answered('a'));
    late.request('FULL DP-3 b', answered('b'));
    late.request('FULL HDMI-A-2 never', answered('never'));
    late.request('FULL DP-1 c', () => {
        repliedAt.c = now();
        // Let c land too before checking.
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 100, () => {
            lateLoop.quit();
            return GLib.SOURCE_REMOVE;
        });
    });
    lateLoop.run();

    const runGaps = ranAt.slice(1).map((r, i) => ms(r.at - ranAt[i].at));
    check(`a stalled Core still runs the captures at least 50 ms apart (got ${runGaps.join(', ')} ms)`,
        ranAt.length === 4 && runGaps.every((g) => g >= 50));
    check('the next request waits for the last capture to land, then the gap',
        sentAt.b - landedAt.a >= CAPTURE_GAP_US && sentAt.never - landedAt.b >= CAPTURE_GAP_US);
    const held = ms(sentAt.c - sentAt.never);
    check(`a capture that never lands holds the queue for the land timeout only (${held} ms)`,
        held >= LAND_MS && held < LAND_MS + ms(CAPTURE_GAP_US) + 300);
    check('callers get the reply at once, not after the landing',
        ['a', 'b', 'never', 'c'].every((n) => ms(repliedAt[n] - sentAt[n]) < 50));
}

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
const dir = GLib.dir_make_tmp('workspace-control-XXXXXX');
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
    GLib.setenv('WORKSPACE_CONTROL_FD', '3', true);
    check('a channel that was used once does not open again', channel.open() === false && !channel.ready);
    wait.quit();
})().catch((e) => {
    logError(e);
    failures++;
    wait.quit();
});
wait.run();

// An open() whose fd cannot be wrapped counts as the one try too: by a later
// activation the number can belong to another socket. control.js logs the failed
// wrap, so a JS ERROR line here is expected.
{
    const other = new Gio.SocketClient().connect(addr, null);
    const [peer] = listener.accept(null);
    const fresh = new ControlChannel();
    GLib.setenv('WORKSPACE_CONTROL_FD', '987', true); // nothing open there
    const first = fresh.open();
    GLib.setenv('WORKSPACE_CONTROL_FD', `${other.get_socket().get_fd()}`, true);
    const second = fresh.open();
    check('an open() that failed is not tried again on a later activation',
        first === false && second === false && !fresh.ready);
    other.close(null);
    peer.close(null);
}
listener.close();
Gio.File.new_for_path(`${dir}/core`).delete(null);
Gio.File.new_for_path(dir).delete(null);

// --- capture names (captureName) ---------------------------------------------------
// The Core makes the file's path from the name alone (screenshot.rs, path_for), so
// two equal names are one file.
{
    const a = captureName('freeze');
    const b = captureName('freeze');
    check('two names taken back to back differ', a !== b);
    const many = Array.from({ length: 1000 }, () => captureName('shot'));
    check('a thousand names in a row are all different', new Set(many).size === 1000);
    // As the Core's valid_name wants them (control.rs): no '/', no '..', no space.
    check('the names are bare tokens the Core accepts',
        [a, b, ...many].every((n) => !n.includes('/') && !n.includes('..') && !/\s/.test(n)));

    // A request from the previous opening still on the wire, then two freezes queued
    // in one synchronous loop, as pumpFreezes does on a quick reopen.
    const lines = [];
    const busy = new ControlQueue({
        send: (line, cb) => {
            lines.push(line);
            GLib.timeout_add(GLib.PRIORITY_DEFAULT, 30, () => {
                cb(`/run/shots/${line.split(' ').pop()}.png`, null);
                return GLib.SOURCE_REMOVE;
            });
        },
        ready: () => true,
        landed: () => true,
        gapUs: 1000,
    });
    const busyLoop = new GLib.MainLoop(null, false);
    busy.request(`FULL DP-1 ${captureName('freeze')}`, () => {});
    let answered = 0;
    for (const screen of ['DP-1', 'DP-3']) {
        busy.request(`FULL ${screen} ${captureName('freeze')}`, () => {
            if (++answered === 2) busyLoop.quit();
        });
    }
    busyLoop.run();
    const queued = lines.slice(1).map((l) => `/run/shots/${l.split(' ').pop()}.png`);
    check('two freezes queued behind a busy queue go out with different paths',
        queued.length === 2 && queued[0] !== queued[1]);
}

// --- waiting for a capture's file (awaitCapture, as shot.js collect() uses it) ---
// Real files in a scratch dir. `landed` moves the file into a scratch Pictures dir,
// as collect() does before it copies it to the clipboard; the opening and its
// close by a screen change are modelled as in shot.js (closeForScreens).
{
    const scratch = GLib.dir_make_tmp('workspace-collect-XXXXXX');
    const pictures = `${scratch}/Pictures`;
    GLib.mkdir_with_parents(pictures, 0o700);
    const exists = (p) => GLib.file_test(p, GLib.FileTest.EXISTS);
    const write = (p) => GLib.file_set_contents(p, 'png');
    const after = (ms, fn) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        fn();
        return GLib.SOURCE_REMOVE;
    });
    const run = (path, o, isOpen) => {
        const seen = { landed: 0, dropped: [], gaveUp: 0 };
        awaitCapture(path, {
            tickMs: 20,
            maxTicks: 10,
            current: () => isOpen(o),
            landed: () => {
                seen.landed += 1;
                Gio.File.new_for_path(path).move(Gio.File.new_for_path(`${pictures}/${GLib.path_get_basename(path)}`),
                    Gio.FileCopyFlags.OVERWRITE, null, null);
            },
            dropped: () => seen.dropped.push(droppedNotice(o.closedBy)),
            gaveUp: () => { seen.gaveUp += 1; },
        });
        return seen;
    };

    // A screen comes or goes after the Core's OK, before the file lands.
    let open = { closedBy: null };
    const o = open;
    const changed = run(`${scratch}/shot-changed.png`, o, (x) => x === open);
    after(50, () => { o.closedBy = 'screens'; open = null; });
    after(120, () => write(`${scratch}/shot-changed.png`));
    // The capture lands while its opening is still there.
    const keep = { closedBy: null };
    const saved = run(`${scratch}/shot-saved.png`, keep, () => true);
    after(60, () => write(`${scratch}/shot-saved.png`));
    // Never lands in time; the file comes after the give-up.
    const late = { closedBy: null };
    const gave = run(`${scratch}/shot-late.png`, late, () => true);
    after(400, () => write(`${scratch}/shot-late.png`));

    const loop = new GLib.MainLoop(null, false);
    after(900, () => loop.quit());
    loop.run();

    check('after a screen change the late capture is not saved or copied',
        changed.landed === 0 && changed.gaveUp === 0 && !exists(`${pictures}/shot-changed.png`));
    check('its file is deleted from the private dir once it lands', !exists(`${scratch}/shot-changed.png`));
    check('the canceled notice says a screen was connected or disconnected',
        changed.dropped.length === 1 && changed.dropped[0].summary === 'Screenshot canceled' &&
        changed.dropped[0].body.includes('A screen was connected or disconnected'));
    check('a capture that lands while its opening is there is saved',
        saved.landed === 1 && saved.dropped.length === 0 && exists(`${pictures}/shot-saved.png`));
    check('a capture that never lands in time gives up once, and its late file is deleted',
        gave.gaveUp === 1 && gave.landed === 0 && gave.dropped.length === 0 && !exists(`${scratch}/shot-late.png`));
    check('any other close gets the neutral notice',
        droppedNotice(null).body === 'Nothing was captured. The screenshot tool closed before the capture finished.');
    Gio.Subprocess.new(['rm', '-rf', '--', scratch], Gio.SubprocessFlags.NONE).wait(null);
}

// --- requests without a file ---------------------------------------------------------
// The recording verbs make no file: the next request goes out right after the reply,
// with no wait for a landing that never comes.
{
    const lines = [];
    const quick = new ControlQueue({
        send: (line, cb) => {
            lines.push({ line, at: GLib.get_monotonic_time() });
            GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
                cb(line === 'REC_STATE' ? 'recording 1200' : 'recording', null);
                return GLib.SOURCE_REMOVE;
            });
        },
        ready: () => true,
        landed: () => false, // a landing wait would last the whole land timeout
        landMs: 5000,
    });
    const got = [];
    const loop = new GLib.MainLoop(null, false);
    quick.request('REC FULL DP-1', (p, e) => got.push(p), { landing: false });
    quick.request('REC_STATE', (p, e) => {
        got.push(p);
        loop.quit();
    }, { landing: false });
    loop.run();
    const gapMs = (lines[1].at - lines[0].at) / 1000;
    check(`a request without a file does not hold the queue (${Math.round(gapMs)} ms)`, gapMs < 500);
    check('both replies came back', JSON.stringify(got) === JSON.stringify(['recording', 'recording 1200']));
}

// A picture nobody wants is deleted even when it lands late, and the tool knows
// that it still waits for one.
{
    const late = GLib.build_filenamev([GLib.get_tmp_dir(), `shot-late-${GLib.uuid_string_random()}.png`]);
    check('nothing to wait for at first', !reaping());
    reapLater(late);
    check('it waits for a late picture', reaping());
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 250, () => { GLib.file_set_contents(late, 'x'); return GLib.SOURCE_REMOVE; });
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 50, () => {
        if (reaping()) return GLib.SOURCE_CONTINUE;
        loop.quit();
        return GLib.SOURCE_REMOVE;
    });
    loop.run();
    check('the late picture is gone', !GLib.file_test(late, GLib.FileTest.EXISTS));
}

if (failures) {
    print(`${failures} check(s) failed`);
    System.exit(1);
}
print('all control queue checks passed');
