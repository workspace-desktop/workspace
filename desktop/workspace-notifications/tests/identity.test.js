// Headless checks of identity.js: .flatpak-info and AppArmor label parsing,
// who may replace or close whose notification, how an identity is read, and
// the identity cache. No bus.
//   dbus-run-session -- gjs -m desktop/workspace-notifications/tests/identity.test.js
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import {
    HOST, UNKNOWN, parseFlatpakInfo, parseSnapLabel, mayReplace, mayClose, readIdentity, IdentityCache,
} from '../identity.js';

let failed = 0;
function check(name, cond) {
    if (cond) print(`ok   ${name}`);
    else { print(`FAIL ${name}`); failed += 1; }
}

// ---- .flatpak-info
const info = `[Application]
name=org.gnome.Fractal
runtime=runtime/org.gnome.Platform/x86_64/47

[Instance]
instance-id=1234
`;
check('an app id is read', parseFlatpakInfo(info) === 'flatpak:org.gnome.Fractal');
check('a runtime alone is unknown', parseFlatpakInfo('[Runtime]\nname=org.gnome.Platform\n') === UNKNOWN);
check('a malformed file is unknown', parseFlatpakInfo('not a key file [[[') === UNKNOWN);
check('an empty file is unknown', parseFlatpakInfo('') === UNKNOWN);
check('a name without a dot is unknown', parseFlatpakInfo('[Application]\nname=fractal\n') === UNKNOWN);
check('a name with a slash is unknown', parseFlatpakInfo('[Application]\nname=org.x/../y\n') === UNKNOWN);
check('an over-long name is unknown', parseFlatpakInfo(`[Application]\nname=org.${'a'.repeat(300)}\n`) === UNKNOWN);
check('a non-string is unknown', parseFlatpakInfo(null) === UNKNOWN);

// ---- AppArmor labels
check('a snap label', parseSnapLabel('snap.firefox.firefox (enforce)') === 'snap:firefox');
check('a snap hook label', parseSnapLabel('snap.spotify.hook.configure (enforce)\n') === 'snap:spotify');
check('a label with a trailing NUL', parseSnapLabel('snap.vlc.vlc (complain)\0') === 'snap:vlc');
check('unconfined is not a snap', parseSnapLabel('unconfined') === null);
check('an SELinux context is not a snap', parseSnapLabel('unconfined_u:unconfined_r:unconfined_t:s0') === null);
check('an empty label is not a snap', parseSnapLabel('') === null);
check('a malformed snap label is unknown', parseSnapLabel('snap..x (enforce)') === UNKNOWN);
check('a snap label with odd characters is unknown', parseSnapLabel('snap.Bad_Name.x') === UNKNOWN);
check('a parallel snap install keeps its instance key',
    parseSnapLabel('snap.vlc_test.vlc (enforce)') === 'snap:vlc_test');
check('a parallel snap install hook keeps its instance key',
    parseSnapLabel('snap.vlc_2.hook.configure (enforce)') === 'snap:vlc_2');
check('an empty instance key is unknown', parseSnapLabel('snap.vlc_.vlc (enforce)') === UNKNOWN);
check('two instance keys are unknown', parseSnapLabel('snap.vlc_a_b.vlc (enforce)') === UNKNOWN);
check('an instance key over 10 characters is unknown', parseSnapLabel('snap.vlc_abcdefghijk.vlc') === UNKNOWN);
check('an instance key with upper case is unknown', parseSnapLabel('snap.vlc_Test.vlc') === UNKNOWN);
check('an instance key alone is unknown', parseSnapLabel('snap._test.vlc') === UNKNOWN);
check('a snap name with no letter is unknown', parseSnapLabel('snap.123.x') === UNKNOWN);
check('a snap name ending in a dash is unknown', parseSnapLabel('snap.vlc-.x') === UNKNOWN);
check('a snap name with a double dash is unknown', parseSnapLabel('snap.v--lc.x') === UNKNOWN);
check('a snap name over 40 characters is unknown', parseSnapLabel(`snap.${'a'.repeat(41)}.x`) === UNKNOWN);
check('a snap name of 40 characters is valid', parseSnapLabel(`snap.${'a'.repeat(40)}.x`) === `snap:${'a'.repeat(40)}`);
check('no label is not a snap', parseSnapLabel(null) === null);

// ---- mayReplace and mayClose
const own = (sender, identity, app) => ({ sender, identity, app });
const fractal = own(':1.10', 'flatpak:org.gnome.Fractal', 'Fractal');
check('the posting connection may replace under any name',
    mayReplace(fractal, { sender: ':1.10', identity: 'flatpak:org.gnome.Fractal' }, 'x'));
check('the same app id and app_name may replace from another connection',
    mayReplace(fractal, { sender: ':1.11', identity: 'flatpak:org.gnome.Fractal' }, 'Fractal'));
check('the same app id under another app_name may not',
    !mayReplace(fractal, { sender: ':1.11', identity: 'flatpak:org.gnome.Fractal' }, 'Other'));
check('another flatpak may not, even under the same app_name',
    !mayReplace(fractal, { sender: ':1.12', identity: 'flatpak:com.evil.App' }, 'Fractal'));
check('a host caller may not replace a flatpak\'s notification',
    !mayReplace(fractal, { sender: ':1.13', identity: HOST }, 'Fractal'));
const osd = own(':1.20', HOST, 'osd');
check('a host caller with the same app_name may replace a host one',
    mayReplace(osd, { sender: ':1.21', identity: HOST }, 'osd'));
check('a host caller with another app_name may not', !mayReplace(osd, { sender: ':1.21', identity: HOST }, 'other'));
check('a host caller with an empty app_name may not',
    !mayReplace(own(':1.20', HOST, ''), { sender: ':1.21', identity: HOST }, ''));
check('a flatpak may not replace a host notification under its name',
    !mayReplace(osd, { sender: ':1.22', identity: 'flatpak:com.evil.App' }, 'osd'));
check('a snap may not replace a host notification under its name',
    !mayReplace(osd, { sender: ':1.23', identity: 'snap:evil' }, 'osd'));
const vlcTest = own(':1.24', parseSnapLabel('snap.vlc_test.vlc (enforce)'), 'VLC');
check('another process of a parallel snap install may replace its notification',
    mayReplace(vlcTest, { sender: ':1.25', identity: parseSnapLabel('snap.vlc_test.vlc (enforce)') }, 'VLC'));
check('the plain install of that snap may not',
    !mayReplace(vlcTest, { sender: ':1.26', identity: parseSnapLabel('snap.vlc.vlc (enforce)') }, 'VLC'));
check('another parallel install of that snap may not',
    !mayReplace(vlcTest, { sender: ':1.27', identity: parseSnapLabel('snap.vlc_other.vlc (enforce)') }, 'VLC'));
const unknown = own(':1.30', UNKNOWN, 'x');
check('unknown may replace from its own connection', mayReplace(unknown, { sender: ':1.30', identity: UNKNOWN }, 'x'));
check('unknown never matches another connection, even under the same app_name',
    !mayReplace(unknown, { sender: ':1.31', identity: UNKNOWN }, 'x'));
check('a missing owner (the crash notice) is never replaced',
    !mayReplace(undefined, { sender: ':1.1', identity: HOST }, 'Workspace'));
check('the posting connection may close', mayClose(osd, { sender: ':1.20', identity: HOST }));
check('another connection of the same host app may not close', !mayClose(osd, { sender: ':1.21', identity: HOST }));
check('another connection of the same flatpak may not close',
    !mayClose(fractal, { sender: ':1.11', identity: 'flatpak:org.gnome.Fractal' }));
check('a missing owner (the crash notice) is never closed', !mayClose(undefined, { sender: ':1.1', identity: HOST }));

const tick = () => new Promise((r) => GLib.idle_add(GLib.PRIORITY_DEFAULT, () => { r(); return GLib.SOURCE_REMOVE; }));
const sleep = (ms) => new Promise((r) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { r(); return GLib.SOURCE_REMOVE; }));

// ---- readIdentity, with a fake bus and a fake /proc
const notFound = () => new GLib.Error(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND, 'no such file');
const denied = () => new GLib.Error(Gio.IOErrorEnum, Gio.IOErrorEnum.PERMISSION_DENIED, 'denied');
// `creds` is {pid, label, pidfd}; `files` maps a path to its text or to an
// error. `pidfd` is -1 (the bus sent none) unless given.
function fakeSystem({ creds, files = {} }) {
    const calls = [];
    let released = 0;
    const credentials = () => {
        calls.push('GetConnectionCredentials');
        const dict = {};
        if (creds.pid !== undefined) dict.ProcessID = new GLib.Variant('u', creds.pid);
        if (creds.label !== undefined) {
            dict.LinuxSecurityLabel = new GLib.Variant('ay', new TextEncoder().encode(`${creds.label}\0`));
        }
        return Promise.resolve({ creds: dict, pidfd: creds.pidfd ?? -1, release: () => { released += 1; } });
    };
    const reads = [];
    const readFile = (path) => {
        reads.push(path);
        const f = files[path];
        if (f === undefined) return Promise.reject(notFound());
        if (f instanceof Error) return Promise.reject(f);
        return Promise.resolve(f);
    };
    return { credentials, readFile, calls, reads, released: () => released };
}

// The fdinfo of a pidfd for `pid`, -1 once that process has exited.
const fdinfo = (pid) => `pos:\t0\nflags:\t02000002\nPid:\t${pid}\nNSpid:\t${pid}\n`;
// A process 4242 that is alive, with pidfd 9 from the bus, and `files`.
const live = (files = {}) => ({ '/proc/4242/stat': 'x', '/proc/self/fdinfo/9': fdinfo(4242), ...files });

async function readTests() {
    // A snap whose process has exited: the bus label alone decides.
    let sys = fakeSystem({ creds: { pid: 4242, label: 'snap.chat.chat (enforce)' } });
    check('the bus label names a snap whose pid is gone',
        (await readIdentity(null, ':1.80', sys) === 'snap:chat') && sys.reads.length === 0);
    sys = fakeSystem({ creds: { label: 'snap.chat.chat (enforce)' } });
    check('the bus label names a snap with no pid at all', await readIdentity(null, ':1.80', sys) === 'snap:chat');
    sys = fakeSystem({ creds: { pid: 4242, label: 'snap..x (enforce)' } });
    check('a malformed snap label is unknown', await readIdentity(null, ':1.80', sys) === UNKNOWN);

    sys = fakeSystem({ creds: { pid: 4242, label: 'unconfined', pidfd: 9 }, files: live() });
    check('no sandbox reads as host', await readIdentity(null, ':1.81', sys) === HOST);
    check('a reported label is not read again from /proc', !sys.reads.some((p) => p.includes('/attr/')));
    sys = fakeSystem({
        creds: { pid: 4242, label: 'unconfined', pidfd: 9 },
        files: live({ '/proc/4242/root/.flatpak-info': '[Application]\nname=org.gnome.Fractal\n' }),
    });
    check('a flatpak is read from its .flatpak-info', await readIdentity(null, ':1.82', sys) === 'flatpak:org.gnome.Fractal');
    sys = fakeSystem({ creds: { pid: 4242, label: 'unconfined', pidfd: 9 } });
    check('a pid that is gone, with no snap label, is unknown', await readIdentity(null, ':1.83', sys) === UNKNOWN);
    sys = fakeSystem({
        creds: { pid: 4242, label: 'unconfined', pidfd: 9 },
        files: live({ '/proc/4242/root/.flatpak-info': denied() }),
    });
    check('a .flatpak-info that cannot be read is unknown, not host', await readIdentity(null, ':1.84', sys) === UNKNOWN);
    sys = fakeSystem({
        creds: { pid: 4242, pidfd: 9 },
        files: live({ '/proc/4242/attr/apparmor/current': 'snap.vlc.vlc (enforce)\n' }),
    });
    check('with no label from the bus, /proc gives it', await readIdentity(null, ':1.85', sys) === 'snap:vlc');

    // A bus that sends no pidfd: the pid may belong to another process by
    // now, so nothing under /proc counts. Only a snap label decides.
    sys = fakeSystem({ creds: { pid: 4242, label: 'unconfined' }, files: live() });
    check('no pidfd from the bus is unknown, not host', await readIdentity(null, ':1.86', sys) === UNKNOWN);
    check('and reads nothing from /proc', sys.reads.length === 0);
    sys = fakeSystem({
        creds: { pid: 4242, label: 'unconfined' },
        files: live({ '/proc/4242/root/.flatpak-info': '[Application]\nname=org.gnome.Fractal\n' }),
    });
    check('no pidfd from the bus is unknown for a flatpak too', await readIdentity(null, ':1.86', sys) === UNKNOWN);
    sys = fakeSystem({ creds: { pid: 4242, label: 'snap.chat.chat (enforce)' } });
    check('no pidfd from the bus still names a snap from its label', await readIdentity(null, ':1.86', sys) === 'snap:chat');
    check('no pid and no snap label is unknown',
        await readIdentity(null, ':1.87', fakeSystem({ creds: { label: 'unconfined' } })) === UNKNOWN);

    // With a pidfd from the bus, the process must still be alive after the
    // reads. Its pid cannot have gone to another process then.
    sys = fakeSystem({ creds: { pid: 4242, label: 'unconfined', pidfd: 9 }, files: live() });
    check('a live pidfd confirms the reads', await readIdentity(null, ':1.88', sys) === HOST);
    check('the pidfd is checked after the reads', sys.reads.at(-1) === '/proc/self/fdinfo/9');
    check('the credentials are released', sys.released() === 1);
    sys = fakeSystem({
        creds: { pid: 4242, label: 'unconfined', pidfd: 9 },
        files: { '/proc/4242/stat': 'x', '/proc/self/fdinfo/9': fdinfo(-1) },
    });
    check('a pidfd whose process exited makes the reads unknown (pid reuse)',
        await readIdentity(null, ':1.89', sys) === UNKNOWN);
    sys = fakeSystem({
        creds: { pid: 4242, label: 'unconfined', pidfd: 9 },
        files: { '/proc/4242/stat': 'x', '/proc/self/fdinfo/9': fdinfo(4343) },
    });
    check('a pidfd for another pid is unknown', await readIdentity(null, ':1.89', sys) === UNKNOWN);
    sys = fakeSystem({
        creds: { pid: 4242, label: 'unconfined', pidfd: 9 },
        files: { '/proc/4242/stat': 'x', '/proc/self/fdinfo/9': denied() },
    });
    check('an unreadable pidfd is unknown', await readIdentity(null, ':1.89', sys) === UNKNOWN);
    sys = fakeSystem({ creds: { pid: 4242, label: 'snap.chat.chat (enforce)', pidfd: 9 } });
    await readIdentity(null, ':1.89', sys);
    check('the credentials are released on an early answer too', sys.released() === 1);
}

// ---- IdentityCache, with a fake reader and watcher
// Each read waits until the test settles it: reads[sender](identity).
let reads = {};
let readCount = {};
const gone = {};
const fakeCache = (opts = {}) => new IdentityCache({
    read: (conn, sender) => new Promise((resolve, reject) => {
        readCount[sender] = (readCount[sender] ?? 0) + 1;
        reads[sender] = resolve;
        reads[`${sender}!`] = reject;
    }),
    watch: (conn, sender, onGone) => { gone[sender] = onGone; return () => {}; },
    ...opts,
});

async function cacheTests() {
    // A read that fails gives UNKNOWN.
    let c = fakeCache();
    const pa = c.get(null, ':1.40');
    const pb = c.get(null, ':1.41');
    await tick();
    reads[':1.40'](UNKNOWN);
    reads[':1.41!'](new Error('EACCES'));
    const [a, b] = await Promise.all([pa, pb]);
    check('a failed read is unknown', a === UNKNOWN);
    check('a thrown read is unknown', b === UNKNOWN);
    check('the result is cached', c.peek(':1.40') === UNKNOWN);
    check('a peer with no unique name is unknown', (await c.get(null, null)) === UNKNOWN);

    // 64 calls from one new sender: one read, and a second sender is not held
    // up by them.
    reads = {};
    readCount = {};
    c = fakeCache();
    const got = [];
    for (let i = 0; i < 64; i++) c.withIdentity(null, ':1.70', (id) => got.push(i));
    let second = null;
    c.withIdentity(null, ':1.71', (id) => { second = id; });
    await tick();
    check('64 calls from one sender start one read', readCount[':1.70'] === 1);
    reads[':1.71']('flatpak:org.example.Two');
    await tick();
    check('a second sender is answered while the first one\'s read runs',
        second === 'flatpak:org.example.Two' && got.length === 0);
    reads[':1.70'](HOST);
    await tick();
    check('all 64 calls go ahead after the one read', got.length === 64 && readCount[':1.70'] === 1);
    check('they keep their order', got.every((v, i) => v === i));

    // Past the per-sender wait limit, calls go ahead at once as unknown.
    c = fakeCache({ maxWaitingPerSender: 2 });
    const order = [];
    for (let i = 0; i < 3; i++) c.withIdentity(null, ':1.72', (id) => order.push(`${i}:${id}`));
    check('a call past the wait limit goes ahead as unknown', order.join() === `2:${UNKNOWN}`);
    await tick();
    reads[':1.72'](HOST);
    await tick();
    check('the waiting calls get the identity read', order.join() === `2:${UNKNOWN},0:${HOST},1:${HOST}`);

    // Past the read limit names queue in order. Nothing is refused.
    reads = {};
    c = fakeCache({ maxReading: 1 });
    const p1 = c.get(null, ':1.50');
    const p2 = c.get(null, ':1.51');
    const p3 = c.get(null, ':1.52');
    check('a second call for a queued name waits on the same read', p2 === c.get(null, ':1.51'));
    await tick();
    check('only one read runs at a time', reads[':1.50'] && !reads[':1.51']);
    reads[':1.50']('flatpak:org.example.One');
    check('the first name resolves', (await p1) === 'flatpak:org.example.One');
    await tick();
    check('the queued name is read next', !!reads[':1.51'] && !reads[':1.52']);
    reads[':1.51'](HOST);
    check('the queued name resolves', (await p2) === HOST);
    await tick();
    reads[':1.52']('snap:vlc');
    check('the last queued name resolves', (await p3) === 'snap:vlc');

    // A name that leaves the bus is forgotten.
    gone[':1.52']();
    check('a name that left the bus is forgotten', c.peek(':1.52') === undefined);

    // pending() is true only while a read is due.
    reads = {};
    c = fakeCache();
    check('a name never seen is not pending', !c.pending(':1.55'));
    const pp = c.get(null, ':1.55');
    check('a name being read is pending', c.pending(':1.55'));
    await tick();
    reads[':1.55'](HOST);
    await pp;
    check('a name read is no longer pending', !c.pending(':1.55'));

    // A watch that reports the name gone before it returns is stopped at once.
    let stopped = 0;
    c = new IdentityCache({
        read: () => new Promise(() => {}),
        watch: (conn, sender, onGone) => { onGone(); return () => { stopped += 1; }; },
    });
    check('a name gone at once resolves as unknown', (await c.get(null, ':1.56')) === UNKNOWN);
    check('and its watch is stopped', stopped === 1 && c.entries.size === 0);

    // A queued name that leaves before its turn is not read.
    reads = {};
    c = fakeCache({ maxReading: 1 });
    const q1 = c.get(null, ':1.60');
    const q2 = c.get(null, ':1.61');
    gone[':1.61']();
    check('a queued name that left resolves as unknown', (await q2) === UNKNOWN);
    check('and leaves the queue', c.queue.size === 0);
    await tick();
    reads[':1.60'](HOST);
    await q1;
    await tick();
    check('a queued name that left is not read', !reads[':1.61']);

    // The cache and the queue stay bounded under many new names.
    reads = {};
    c = fakeCache({ maxReading: 1, maxCached: 8 });
    const many = [];
    for (let i = 0; i < 100; i++) many.push(c.get(null, `:2.${i}`));
    check('the cache stays bounded', c.entries.size <= 8);
    check('the queue stays bounded', c.queue.size <= 8);
    const early = await many[50];
    check('an evicted name waiting for its read is unknown', early === UNKNOWN);

    // A read that never finishes answers UNKNOWN at its deadline but keeps
    // its slot until it ends, so stuck reads cannot pile up past maxReading.
    reads = {};
    c = fakeCache({ maxReading: 1, timeoutMs: 50 });
    const stuck = c.get(null, ':1.90');
    check('a stalled read times out as unknown', (await stuck) === UNKNOWN);
    check('and keeps its read slot', c.reading === 1);
    const after = c.get(null, ':1.91');
    await tick();
    check('the next name is not read while the stalled read holds the slot', !reads[':1.91']);
    check('a name behind a stalled read is unknown by its deadline', (await after) === UNKNOWN);
    check('and is never read', !reads[':1.91'] && c.reading === 1 && c.queue.size === 0);
    reads[':1.90']('flatpak:org.example.Late');
    await sleep(10);
    check('a late answer does not replace the timed-out one', c.peek(':1.90') === UNKNOWN);
    check('the slot is free once the stalled read ends', c.reading === 0);
    const next = c.get(null, ':1.94');
    await tick();
    check('the next name is read then', !!reads[':1.94']);
    reads[':1.94'](HOST);
    check('and resolves', (await next) === HOST);
    // A stalled read that fails later frees its slot too.
    c = fakeCache({ maxReading: 1, timeoutMs: 50 });
    await c.get(null, ':1.95');
    reads[':1.95!'](new Error('EIO'));
    await sleep(10);
    check('a stalled read that fails frees its slot', c.reading === 0);

    // The timeout counts from the first call, queue time included: a name
    // queued behind a stalled read is answered by its own deadline, not one
    // timeout after its read starts.
    reads = {};
    c = fakeCache({ maxReading: 1, timeoutMs: 200 });
    c.get(null, ':1.92');
    const t0 = GLib.get_monotonic_time();
    let queued = null;
    let waitedMs = 0;
    c.withIdentity(null, ':1.93', (id) => { queued = id; waitedMs = (GLib.get_monotonic_time() - t0) / 1000; });
    await sleep(450);
    check('a name queued behind a stalled read is unknown', queued === UNKNOWN);
    // One timeout after its read started would be 400 ms.
    check('by the deadline of its first call', waitedMs < 350);
    check('and leaves the queue', c.queue.size === 0);
    check('the stalled read still holds the only slot', c.reading === 1);
    check('the default deadline is below the 2 s client timeout', new IdentityCache().timeoutMs < 2000);
}

const loop = new GLib.MainLoop(null, false);
readTests()
    .then(cacheTests)
    .catch((e) => { print(`FAIL tests threw: ${e}\n${e.stack}`); failed += 1; })
    .finally(() => loop.quit());
loop.run();

if (failed) {
    print(`identity.test.js: ${failed} failed`);
    imports.system.exit(1);
}
print('identity.test.js: all passed');
