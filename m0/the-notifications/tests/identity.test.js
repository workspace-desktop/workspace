// Headless checks of identity.js: .flatpak-info and AppArmor label parsing,
// and who may replace or close whose notification. No bus.
//   dbus-run-session -- gjs -m m0/the-notifications/tests/identity.test.js
import GLib from 'gi://GLib';
import {
    HOST, UNKNOWN, isAppIdentity, isUnknown, unknownFor, parseFlatpakInfo, parseSnapLabel, mayTouch,
    IdentityCache, IdentityLimitError,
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
check('no label is not a snap', parseSnapLabel(null) === null);

check('flatpak and snap ids are app identities', isAppIdentity('flatpak:a.b') && isAppIdentity('snap:x'));
check('host and unknown are not', !isAppIdentity(HOST) && !isAppIdentity(unknownFor(':1.5')));
check('an unknown identity names its connection', unknownFor(':1.5') === 'unknown::1.5');
check('unknown identities are recognised', isUnknown(UNKNOWN) && isUnknown(unknownFor(':1.5')) && !isUnknown(HOST));

// ---- mayTouch
const own = (sender, identity, app) => ({ sender, identity, app });
const fractal = own(':1.10', 'flatpak:org.gnome.Fractal', 'Fractal');
check('the posting connection may', mayTouch(fractal, { sender: ':1.10', identity: 'flatpak:org.gnome.Fractal' }, 'x'));
check('the same app from another connection may replace',
    mayTouch(fractal, { sender: ':1.11', identity: 'flatpak:org.gnome.Fractal' }, 'anything'));
check('the same app from another connection may close',
    mayTouch(fractal, { sender: ':1.11', identity: 'flatpak:org.gnome.Fractal' }, null));
check('another flatpak may not, even under the same app_name',
    !mayTouch(fractal, { sender: ':1.12', identity: 'flatpak:com.evil.App' }, 'Fractal'));
check('a host caller may not touch a flatpak\'s notification',
    !mayTouch(fractal, { sender: ':1.13', identity: HOST }, 'Fractal'));
const osd = own(':1.20', HOST, 'osd');
check('a host caller with the same app_name may replace a host one',
    mayTouch(osd, { sender: ':1.21', identity: HOST }, 'osd'));
check('a host caller with another app_name may not', !mayTouch(osd, { sender: ':1.21', identity: HOST }, 'other'));
check('a host caller with an empty app_name may not', !mayTouch(own(':1.20', HOST, ''), { sender: ':1.21', identity: HOST }, ''));
check('a host caller may not close another connection\'s', !mayTouch(osd, { sender: ':1.21', identity: HOST }, null));
check('a flatpak may not touch a host notification under its name',
    !mayTouch(osd, { sender: ':1.22', identity: 'flatpak:com.evil.App' }, 'osd'));
const unknown = own(':1.30', unknownFor(':1.30'), 'x');
check('unknown matches its own connection', mayTouch(unknown, { sender: ':1.30', identity: unknownFor(':1.30') }, 'x'));
check('unknown never matches another connection',
    !mayTouch(unknown, { sender: ':1.31', identity: unknownFor(':1.31') }, 'x'));
check('unknown does not match even with the bare marker',
    !mayTouch(own(':1.30', UNKNOWN, 'x'), { sender: ':1.31', identity: UNKNOWN }, 'x'));
check('a missing owner (the crash notice) is never touched', !mayTouch(undefined, { sender: ':1.1', identity: HOST }, 'Workspace'));

// ---- IdentityCache, with a fake reader and watcher
// Each read waits until the test settles it: reads[sender](identity).
const reads = {};
const gone = {};
const fakeCache = (opts = {}) => new IdentityCache({
    read: (conn, sender) => new Promise((resolve, reject) => {
        reads[sender] = resolve;
        reads[`${sender}!`] = reject;
    }),
    watch: (conn, sender, onGone) => { gone[sender] = onGone; return () => {}; },
    ...opts,
});
const tick = () => new Promise((r) => GLib.idle_add(GLib.PRIORITY_DEFAULT, () => { r(); return GLib.SOURCE_REMOVE; }));

async function cacheTests() {
    // A read that fails gives that connection its own unknown identity.
    let c = fakeCache();
    const pa = c.get(null, ':1.40');
    const pb = c.get(null, ':1.41');
    await tick();
    reads[':1.40'](UNKNOWN);
    reads[':1.41!'](new Error('EACCES'));
    const [a, b] = await Promise.all([pa, pb]);
    check('a failed read is unknown for that connection', a === unknownFor(':1.40'));
    check('a thrown read is unknown for that connection', b === unknownFor(':1.41'));
    check('two failed reads do not share an identity', a !== b);
    check('the result is cached', c.peek(':1.40') === a);

    // Past the read limit names queue; past the queue get() refuses, and the
    // refusal is not remembered.
    c = fakeCache({ maxReading: 1, maxQueued: 1 });
    const p1 = c.get(null, ':1.50');
    const p2 = c.get(null, ':1.51');
    const p2again = c.get(null, ':1.51');
    let refused = false;
    await c.get(null, ':1.52').catch((e) => { refused = e instanceof IdentityLimitError; });
    check('a full queue refuses with IdentityLimitError', refused);
    check('a refused name is not cached', c.peek(':1.52') === undefined && !c.entries.has(':1.52'));
    check('a second call for a queued name waits on the same read', p2 === p2again);
    await tick();
    check('only one read runs at a time', reads[':1.50'] && !reads[':1.51']);
    reads[':1.50']('flatpak:org.example.One');
    check('the first name resolves', (await p1) === 'flatpak:org.example.One');
    await tick();
    check('the queued name is read next', !!reads[':1.51']);
    reads[':1.51'](HOST);
    check('the queued name resolves', (await p2) === HOST);
    const p3 = c.get(null, ':1.52');
    await tick();
    reads[':1.52']('snap:vlc');
    check('a name refused earlier is read on its next call', (await p3) === 'snap:vlc');

    // A name that leaves the bus is forgotten.
    gone[':1.52']();
    check('a name that left the bus is forgotten', c.peek(':1.52') === undefined);

    // A queued name that leaves before its turn is not read.
    c = fakeCache({ maxReading: 1, maxQueued: 4 });
    const q1 = c.get(null, ':1.60');
    const q2 = c.get(null, ':1.61');
    gone[':1.61']();
    await tick();
    reads[':1.60'](HOST);
    await q1;
    check('a queued name that left is not read', (await q2) === unknownFor(':1.61'));
}

const loop = new GLib.MainLoop(null, false);
cacheTests().catch((e) => { print(`FAIL cache tests threw: ${e}`); failed += 1; }).finally(() => loop.quit());
loop.run();

if (failed) {
    print(`identity.test.js: ${failed} failed`);
    imports.system.exit(1);
}
print('identity.test.js: all passed');
