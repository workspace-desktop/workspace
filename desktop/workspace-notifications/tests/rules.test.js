import { DEFAULT_RULE, MAX_APPS, notificationApp, ruleFor, showsCards, soundsEnabled, deliveryFor } from '../rules.js';
import { MAX_THEME_CACHE, OWN_SOUND, SoundPlayer, resolveThemeSound, soundRequest } from '../sound.js';
import { SeenApps } from '../seen-apps.js';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';

let failed = 0;
function check(name, passed) {
    print(`${passed ? 'ok' : 'FAIL'} - ${name}`);
    if (!passed) failed++;
}

const withRule = (rule, urgency = 1, overrides = {}) =>
    deliveryFor(rule, urgency, { dnd: false, sounds: true, suppressSound: false, ...overrides });
const base = withRule(DEFAULT_RULE);
check('new apps keep history, show a banner, play sound and can appear on the lock screen',
    base.history && base.banner && base.sound && DEFAULT_RULE.lockScreen);
check('blocking an app keeps it out of history and suppresses its banner and sound',
    Object.entries(withRule({ ...DEFAULT_RULE, allow: false }))
        .every(([key, value]) => key === 'urgency' || value === false));
const quiet = withRule({ ...DEFAULT_RULE, banners: false, sounds: false });
check('a quiet app still records history', quiet.history && !quiet.banner && !quiet.sound);
check('sound and banners can be changed independently', withRule({ ...DEFAULT_RULE, banners: false }).sound &&
    withRule({ ...DEFAULT_RULE, sounds: false }).banner);
check('Do not disturb silences normal notifications and keeps history',
    !withRule(DEFAULT_RULE, 1, { dnd: true }).banner && withRule(DEFAULT_RULE, 1, { dnd: true }).history);
const critical = withRule(DEFAULT_RULE, 2, { dnd: true });
check('Do not disturb allows critical banners without sound', critical.banner && !critical.sound);
const urgent = withRule({ ...DEFAULT_RULE, priority: 'urgent' }, 0, { dnd: true });
check('urgent priority raises app urgency without bypassing Do not disturb for sound',
    urgent.urgency === 2 && urgent.banner && !urgent.sound);
check('per-app banner preference still applies to an urgent app',
    !withRule({ ...DEFAULT_RULE, priority: 'urgent', banners: false }).banner);
check('global sound switch and the suppress-sound hint both mute playback',
    !withRule(DEFAULT_RULE, 2, { sounds: false }).sound && !withRule(DEFAULT_RULE, 2, { suppressSound: true }).sound);
const saved = ruleFor({ apps: { 'name:Mail': { lockScreen: false, priority: 'low', banners: null } } }, 'name:Mail');
check('stored lock screen setting survives and invalid rule values use defaults',
    !saved.lockScreen && saved.priority === 'normal' && saved.banners);
check('cards on screen stay only while their app may show some', showsCards(DEFAULT_RULE) &&
    !showsCards({ ...DEFAULT_RULE, allow: false }) && !showsCards({ ...DEFAULT_RULE, banners: false }));
check('unconfigured apps reuse the frozen default rule',
    ruleFor({}, 'name:Unconfigured') === DEFAULT_RULE && ruleFor({ apps: { 'name:Bad': null } }, 'name:Bad') === DEFAULT_RULE);
check('an explicit switch setting takes precedence over a legacy silent alert',
    !soundsEnabled({}, 'none') && soundsEnabled({ sounds: true }, 'none') && !soundsEnabled({ sounds: false }));
check('the default sound is our own',
    [{}, { alertSound: 'default' }].every((r) => soundRequest(r).file === OWN_SOUND) && GLib.file_test(OWN_SOUND, GLib.FileTest.IS_REGULAR));
check('app sound name takes precedence over the configured default',
    soundRequest({ name: 'new-mail', alertSound: '/tmp/default.ogg' }).name === 'new-mail');
check('a host app can request a local sound file',
    soundRequest({ name: 'new-mail', file: '/tmp/mail.ogg', identity: 'host' }, () => true).file === '/tmp/mail.ogg');
check('a sandbox can request an installed sound file',
    soundRequest({ file: '/usr/share/sounds/freedesktop/stereo/message-new-instant.oga', identity: 'flatpak:org.example.Mail' }, () => true).file ===
    '/usr/share/sounds/freedesktop/stereo/message-new-instant.oga');
check('a sound file that is gone falls back to the name, then to our own sound',
    soundRequest({ name: 'new-mail', file: '/gone.ogg', identity: 'host' }).name === 'new-mail' &&
    soundRequest({ alertSound: '/gone.ogg' }).file === OWN_SOUND);
check('unverified paths and non-theme sound names fall back',
    soundRequest({ name: '../new-mail', file: '/tmp/mail.ogg', identity: 'unknown' }).file === OWN_SOUND &&
    soundRequest({ file: '/usr/share/sounds/../../../tmp/mail.ogg', identity: 'unknown' }).file === OWN_SOUND);
check('desktop entry normalization survives display name changes',
    notificationApp('host', 'org.example.Mail.desktop', 'Mail').key ===
    notificationApp('host', 'org.example.Mail', 'Another label').key);
check('desktop entry paths and names with control characters are cleaned',
    notificationApp('host', '../org.example.Mail.desktop', 'Example\nMail').key === 'name:Example Mail');
check('sandbox identity takes precedence over reported identity',
    notificationApp('flatpak:org.example.Mail', 'other', 'Else').key === 'flatpak:org.example.Mail');
check('unverified senders cannot copy a verified app key',
    notificationApp('host', 'org.example.Mail', 'Mail').key !==
    notificationApp('unknown', 'org.example.Mail', 'Mail').key);

const installed = (files) => (id) => files[id] ?? null;
const discord = installed({ 'com.discordapp.Discord': 'Discord' });
const flatpak = (sentName, lookup = discord) =>
    notificationApp('flatpak:com.discordapp.Discord', '', sentName, lookup);
check('a Flatpak with a desktop file has its name, under the same rules key',
    flatpak('').name === 'Discord' && flatpak('').key === 'flatpak:com.discordapp.Discord');
check('the desktop file wins over a wrong name, and over the ID as a name',
    flatpak('Bank').name === 'Discord' && flatpak('com.discordapp.Discord').name === 'Discord');
check('what a Flatpak says about its desktop file does not count',
    notificationApp('flatpak:org.example.Bad', 'com.discordapp.Discord', '', discord).name === 'org.example.Bad');
check('without a desktop file the sent name shows, and the ID last',
    flatpak('Disc\ncord', installed({})).name === 'Disc cord' &&
    flatpak(' ', installed({})).name === 'com.discordapp.Discord');
const snaps = installed({
    firefox_firefox: 'Firefox', 'vlc+test_vlc': 'VLC test', tool_extra: 'Extra', evil_evil: 'Evil',
});
const snap = (instance, hint) => notificationApp(`snap:${instance}`, hint, 'sent', snaps).name;
check('a snap takes its own desktop files, also of a parallel install',
    snap('firefox', '') === 'Firefox' && snap('vlc_test', '') === 'VLC test' && snap('tool', 'tool_extra') === 'Extra');
check('a snap cannot take the desktop file of another snap',
    snap('tool', 'evil_evil') === 'sent' && snap('firefox', 'evil_evil.desktop') === 'Firefox');
const firefox = installed({ firefox: 'Firefox' });
check('a host app with a desktop entry has the name of its desktop file',
    notificationApp('host', 'firefox.desktop', 'Mozilla', firefox).name === 'Firefox' &&
    notificationApp('host', 'firefox', '', firefox).key === 'desktop:firefox' &&
    notificationApp('host', 'gone', '', firefox).name === 'gone');
const asked = [];
notificationApp('host', '../etc/passwd', 'x', (id) => asked.push(id));
check('a desktop entry with a path is never looked up', asked.length === 0);

const namedDir = Gio.File.new_for_path(GLib.dir_make_tmp('notification-names-XXXXXX'));
const namedFile = namedDir.get_child('apps.json');
const named = new SeenApps(namedFile);
const noRule = () => false;
const id = 'com.discordapp.Discord';
const key = `flatpak:${id}`;
check('a remembered ID gives way to a sent name, but one sent name not to another',
    named.remember({ key, name: id }, noRule) && named.remember({ key, name: 'Disc' }, noRule) &&
    !named.remember({ key, name: 'Bank' }, noRule) && named.list()[0].name === 'Disc');
check('the name of the desktop file replaces a remembered one',
    named.remember({ key, name: 'Discord', fromDesktop: true }, noRule) &&
    !named.remember({ key, name: 'Discord', fromDesktop: true }, noRule) &&
    JSON.stringify(named.list()) === JSON.stringify([{ key, name: 'Discord', fromDesktop: true }]));

const suite = installed({ office_office: 'Office', office_writer: 'Writer', office_calc: 'Calc' });
const office = (hint) => notificationApp('snap:office', hint, 'sent', suite);
const suiteApps = new SeenApps(namedDir.get_child('snap.json'));
const post = (hint) => suiteApps.remember(office(hint), noRule);
const listed = () => suiteApps.list()[0].name;
check('a snap\'s other apps are told apart from its main one',
    office('office_writer').otherApp && !office('office_office').otherApp && !office('').otherApp);
check('one app of a snap does not take the name from another',
    post('office_writer') && !post('office_calc') && listed() === 'Writer');
check('the main app of the snap takes it, and keeps it',
    post('') && listed() === 'Office' && !post('office_writer') && !post('office_calc') && listed() === 'Office');
const sentFirst = new SeenApps(namedDir.get_child('sent.json'));
sentFirst.remember({ key: 'snap:office', name: 'Office' }, noRule);
sentFirst.remember(office(''), noRule);
check('a sent name that the main desktop file confirms stays too',
    !sentFirst.remember(office('office_writer'), noRule) && sentFirst.list()[0].name === 'Office');

const persian = 'می\u200Cخوان';
check('joiners stay in names, other format characters do not',
    notificationApp('host', 'reader', '', installed({ reader: persian })).name === persian &&
    notificationApp('host', '', 'क्\u200Dष').name === 'क्\u200Dष' &&
    notificationApp('host', '', 'a\u202Eb').name === 'a b');

const old = { apps: { 'name:می خوان': { allow: false }, 'reported-name:می خوان': { allow: false } } };
check('a rule saved for a name with a joiner still counts',
    ['host', 'unknown'].every((who) => !ruleFor(old, notificationApp(who, '', persian).key).allow));

const dir = Gio.File.new_for_path(GLib.dir_make_tmp('notification-apps-XXXXXX'));
const file = dir.get_child('apps.json');
const seen = new SeenApps(file);
const hasRule = (key) => key === 'name:Mail';
check('new state starts empty', seen.list().length === 0);
check('remembering the same app again leaves the original label intact',
    seen.remember({ key: 'name:Mail', name: 'Mail' }, hasRule) &&
    !seen.remember({ key: 'name:Mail', name: 'Spoof' }, hasRule) && seen.list()[0].name === 'Mail');
for (let i = 0; i <= MAX_APPS; i++)
    seen.remember({ key: `name:App ${i}`, name: `App ${i}` }, hasRule);
check('remembered apps are bounded and prefer to keep apps with rules',
    seen.list().length === MAX_APPS && seen.list()[0].key === 'name:Mail' &&
    !seen.list().some(({ key }) => key === 'name:App 0'));

const loop = new GLib.MainLoop(null, false);
let retries = 0;
// The file is there before its content is.
const written = () => file.query_exists(null) && new SeenApps(file).list().length === seen.list().length;
GLib.timeout_add(GLib.PRIORITY_DEFAULT, 20, () => {
    if (!written() && retries++ < 500) return GLib.SOURCE_CONTINUE;
    loop.quit();
    return GLib.SOURCE_REMOVE;
});
loop.run();
const restarted = new SeenApps(file);
check('a restart loads the exact persisted listing', JSON.stringify(restarted.list()) === JSON.stringify(seen.list()));
const mode = file.query_exists(null)
    ? file.query_info('unix::mode', Gio.FileQueryInfoFlags.NONE, null).get_attribute_uint32('unix::mode') : 0;
check('the app list is private', mode !== 0 && (mode & 0o077) === 0);
if (file.query_exists(null)) file.delete(null);
dir.delete(null);
// The other lists save after half a second. Their folder goes once that is done.
const namedFiles = ['apps.json', 'snap.json', 'sent.json'].map((n) => namedDir.get_child(n));
const allSaved = () => namedFiles.every((f) => f.query_exists(null) && new SeenApps(f).list().length > 0);
const waitSave = new GLib.MainLoop(null, false);
GLib.timeout_add(GLib.PRIORITY_DEFAULT, 20, () => {
    if (!allSaved() && retries++ < 500) return GLib.SOURCE_CONTINUE;
    waitSave.quit();
    return GLib.SOURCE_REMOVE;
});
waitSave.run();
check('a restart still knows that a name is a desktop file\'s',
    !new SeenApps(namedDir.get_child('snap.json')).remember(office('office_writer'), noRule));
for (const f of namedFiles) if (f.query_exists(null)) f.delete(null);
namedDir.delete(null);

const soundRoot = GLib.dir_make_tmp('notification-sounds-XXXXXX');
const stereoDir = GLib.build_filenamev([soundRoot, 'freedesktop', 'stereo']);
GLib.mkdir_with_parents(stereoDir, 0o700);
const msgOga = GLib.build_filenamev([stereoDir, 'message-new-instant.oga']);
const msgOgg = GLib.build_filenamev([stereoDir, 'message-new-instant.ogg']);
const fallbackWav = GLib.build_filenamev([stereoDir, 'message.wav']);
const disabledMarker = GLib.build_filenamev([stereoDir, 'bell.disabled']);
const disabledOga = GLib.build_filenamev([stereoDir, 'bell.oga']);
GLib.file_set_contents(msgOga, 'oga');
GLib.file_set_contents(msgOgg, 'ogg');
GLib.file_set_contents(fallbackWav, 'wav');
GLib.file_set_contents(disabledMarker, '');
GLib.file_set_contents(disabledOga, 'oga');

check('theme lookup prefers .oga over .ogg',
    resolveThemeSound('message-new-instant', { soundDirs: [soundRoot] }) === msgOga);
check('theme lookup falls back across hyphenated event names',
    resolveThemeSound('message-unknown-event', { soundDirs: [soundRoot] }) === fallbackWav);
check('theme lookup respects .disabled markers',
    resolveThemeSound('bell', { soundDirs: [soundRoot] }) === null);
check('theme lookup returns undefined for missing events',
    resolveThemeSound('no-such-sound', { soundDirs: [soundRoot] }) === undefined);

const pwPlayer = new SoundPlayer({
    soundDirs: [soundRoot],
    programs: { pipewire: '/usr/bin/pw-play', paplay: '/usr/bin/paplay', canberra: '/usr/bin/canberra-gtk-play' },
});
check('SoundPlayer prefers pw-play for resolved theme sounds',
    JSON.stringify(pwPlayer.commandFor({ name: 'message-new-instant' })) ===
    JSON.stringify(['/usr/bin/pw-play', '--media-role=Notification', '--', msgOga]));
check('SoundPlayer prefers pw-play for existing direct files',
    JSON.stringify(pwPlayer.commandFor({ file: msgOgg })) ===
    JSON.stringify(['/usr/bin/pw-play', '--media-role=Notification', '--', msgOgg]));
check('SoundPlayer skips missing files and directories without spawning',
    pwPlayer.commandFor({ file: GLib.build_filenamev([soundRoot, 'missing.ogg']) }) === null &&
    pwPlayer.commandFor({ file: stereoDir }) === null);
check('SoundPlayer skips disabled theme sounds without spawning',
    pwPlayer.commandFor({ name: 'bell' }) === null);
check('SoundPlayer falls back to canberra-gtk-play for unresolved event names',
    JSON.stringify(pwPlayer.commandFor({ name: 'custom-theme-only' })) ===
    JSON.stringify(['/usr/bin/canberra-gtk-play', '--id=custom-theme-only']));

const paPlayer = new SoundPlayer({
    soundDirs: [soundRoot],
    programs: { pipewire: null, paplay: '/usr/bin/paplay', canberra: '/usr/bin/canberra-gtk-play' },
});
check('SoundPlayer falls back to paplay when pw-play is absent',
    JSON.stringify(paPlayer.commandFor({ name: 'message-new-instant' })) ===
    JSON.stringify(['/usr/bin/paplay', '--property=media.role=event', '--', msgOga]));

const paOnlyPlayer = new SoundPlayer({
    soundDirs: [soundRoot],
    programs: { pipewire: null, paplay: '/usr/bin/paplay', canberra: null },
});
check('SoundPlayer skips spawning unresolved names when canberra is absent',
    paOnlyPlayer.commandFor({ name: 'no-such-sound' }) === null);

// Removing a cached sound file invalidates its cache entry and re-resolves.
Gio.File.new_for_path(msgOga).delete(null);
check('cached theme sound re-resolves when the file disappears',
    JSON.stringify(pwPlayer.commandFor({ name: 'message-new-instant' })) ===
    JSON.stringify(['/usr/bin/pw-play', '--media-role=Notification', '--', msgOgg]));

// Any app can send any name: a search is short, and there is one a second at most.
check('a long name is not searched word by word',
    resolveThemeSound('bell' + '-a'.repeat(50), { soundDirs: [soundRoot] }) === undefined);
let searches = 0;
const flooded = new SoundPlayer({
    soundDirs: [soundRoot], soundTheme: () => { searches++; return 'freedesktop'; },
    programs: { pipewire: '/usr/bin/true', paplay: null, canberra: null },
});
for (let i = 0; i < 20; i++) flooded.play({ name: `nothing-${i}` });
check('names without a sound wait for the cooldown too', searches === 1);

// Cache stays bounded at MAX_THEME_CACHE entries.
for (let i = 0; i < MAX_THEME_CACHE + 20; i++)
    pwPlayer.commandFor({ name: `event-${i}` });
check('theme lookup cache stays bounded', pwPlayer.themeCacheSize === MAX_THEME_CACHE);

for (const p of [msgOgg, fallbackWav, disabledMarker, disabledOga, stereoDir,
    GLib.build_filenamev([soundRoot, 'freedesktop']), soundRoot]) {
    const f = Gio.File.new_for_path(p);
    if (f.query_exists(null)) f.delete(null);
}
System.exit(failed ? 1 : 0);
