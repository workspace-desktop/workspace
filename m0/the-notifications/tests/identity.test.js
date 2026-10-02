// Headless checks of identity.js: .flatpak-info and AppArmor label parsing,
// and who may replace or close whose notification. No bus.
//   dbus-run-session -- gjs -m m0/the-notifications/tests/identity.test.js
import { HOST, UNKNOWN, isAppIdentity, parseFlatpakInfo, parseSnapLabel, mayTouch } from '../identity.js';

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
check('host and unknown are not', !isAppIdentity(HOST) && !isAppIdentity(UNKNOWN));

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
const unknown = own(':1.30', UNKNOWN, 'x');
check('unknown matches its own connection', mayTouch(unknown, { sender: ':1.30', identity: UNKNOWN }, 'x'));
check('unknown never matches another connection', !mayTouch(unknown, { sender: ':1.31', identity: UNKNOWN }, 'x'));
check('a missing owner (the crash notice) is never touched', !mayTouch(undefined, { sender: ':1.1', identity: HOST }, 'Workspace'));

if (failed) {
    print(`identity.test.js: ${failed} failed`);
    imports.system.exit(1);
}
print('identity.test.js: all passed');
