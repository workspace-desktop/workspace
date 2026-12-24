// Run with tests/private-buses.py.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';
import { Accounts, accountError, automaticLoginSupported, validPasswordHash } from '../lib/accounts.js';
import { getBus, mapBounded } from '../lib/dbus.js';
import { PermissionStore } from '../lib/permission-store.js';
import { exportMocks } from './privacy-mocks.js';
import { privateBuses } from './private-buses.js';
import { captureIndicators, recentCutoff } from '../../workspace-theme/privacy.js';

function check(label, actual, expected) {
    if (JSON.stringify(actual) !== JSON.stringify(expected))
        throw new Error(`${label}: expected ${JSON.stringify(expected)}, got ${JSON.stringify(actual)}`);
    print(`ok - ${label}`);
}

if (ARGV[0] === '--check-addresses') {
    try { privateBuses(); }
    catch (error) { printerr(error.message); System.exit(2); }
    System.exit(0);
}
for (const name of ['SYSTEM', 'SESSION']) {
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDERR_PIPE });
    launcher.unsetenv(`DBUS_${name}_BUS_ADDRESS`);
    const script = Gio.File.new_for_uri(import.meta.url).get_path();
    const child = launcher.spawnv([GLib.find_program_in_path('gjs'), '-m', script, '--check-addresses']);
    const [, , stderr] = child.communicate_utf8(null, null);
    check(`fixture rejects a missing ${name.toLowerCase()} address before GJS connects`,
        child.get_exit_status() === 2 && stderr.includes(`a private ${name.toLowerCase()} bus address and GUID`), true);
}

const mock = await exportMocks('alex');
const accounts = new Accounts(mock.system);
const profile = await accounts.load('alex');
check('current account and role', [profile.own.UserName, profile.own.AccountType], ['alex', 1]);
check('other accounts exclude current and system users', profile.others.map((u) => u.UserName), ['jamie', 'sam']);
check('GDM can be detected through its bus name', await accounts.displayManager(), 'gdm.service');
check('Debian GDM supports automatic login', automaticLoginSupported('gdm3.service'), true);
check('SDDM does not use this automatic login control', automaticLoginSupported('sddm.service'), false);
check('an unidentified display manager keeps automatic login disabled', automaticLoginSupported(null), false);
await accounts.setRealName(profile.own.path, 'Alex One');
await accounts.setIconFile(profile.own.path, '/mock/avatar.png');
check('display name and avatar round trip', [
    (await accounts.user(profile.own.path)).RealName,
    (await accounts.user(profile.own.path)).IconFile,
], ['Alex One', '/mock/avatar.png']);
await accounts.setAutomaticLogin(profile.own.path, true);
check('automatic login reads back from the service', (await accounts.user(profile.own.path)).AutomaticLogin, true);
const standard = await accounts.createUser('robin', 'Robin', false);
const admin = await accounts.createUser('chris', 'Chris', true);
check('standard and administrator creation', [
    (await accounts.user(standard)).AccountType, (await accounts.user(admin)).AccountType,
], [0, 1]);
check('no plaintext in SetPassword hash format', validPasswordHash('not a shadow hash'), false);
const hash = '$6$testsalt$' + 'a'.repeat(86);
await accounts.setInitialPassword(standard, hash);
check('initial password unlocks the new account', (await accounts.user(standard)).Locked, false);
await accounts.deleteUser((await accounts.user(standard)).Uid, false);
await accounts.deleteUser((await accounts.user(admin)).Uid, true);
check('one deletion keeps files and one removes files', mock.events.filter(([name]) => name === 'DeleteUser'),
    [['DeleteUser', [1010, false], true], ['DeleteUser', [1011, true], true]]);
check('all account mutations allow interactive authorization', mock.events.every(([, , interactive]) => interactive), true);
mock.failPassword();
check('failure setting the initial password removes the newly created shadow account',
    (await accounts.createUserWithPassword('rejected', 'Rejected', true, hash)).includes('removed the new account'), true);
check('shadow-account rollback preserves existing home files', mock.events.at(-1), ['DeleteUser', [1012, false], true]);
mock.createHomed();
check('an unexpected homed creation is removed before returning',
    (await accounts.createUserWithPassword('unexpected', 'Unexpected', true, hash)).includes('removed the new account'), true);
check('homed rollback deletes the newly created home', mock.events.at(-1), ['DeleteUser', [1013, true], true]);
check('neither rejected account remains',
    (await accounts.load('alex')).others.map((user) => user.UserName), ['jamie', 'sam']);
await mock.startHomed();
const beforeCreate = mock.events.length;
check('user creation blocks while homed is running',
    (await accounts.createUserWithPassword('unsafe', 'Unsafe', true, hash)).includes('unavailable'), true);
check('homed preflight makes no mutations', mock.events.length, beforeCreate);
mock.deny();
let denial = '';
try { await accounts.setAutomaticLogin(profile.own.path, false); } catch (error) { denial = accountError(error); }
check('missing agent error is actionable', denial.includes('no polkit authentication agent'), true);

const store = new PermissionStore(mock.session);
const before = await store.read();
check('portal permissions are listed by application and type', before.grants.map(({ app, table }) => [app, table]), [
    ['org.example.Backup', 'background'],
    ['org.example.Browser', 'devices'],
    ['org.example.Maps', 'location'],
    ['org.example.Recorder', 'devices'],
    ['org.example.VideoChat', 'devices'],
]);
await store.revoke(before.grants.at(-1));
check('revocation calls DeletePermission for one application and record',
    mock.events.at(-1), ['DeletePermission', ['devices', 'camera', 'org.example.VideoChat']]);
check('revocation leaves the other applications and decisions',
    (await store.read()).grants.map(({ app }) => app),
    ['org.example.Backup', 'org.example.Browser', 'org.example.Maps', 'org.example.Recorder']);
await store.revoke({ table: 'notifications', id: 'notification', app: 'org.example.Chat' });
check('notifications are refused, because the portal allows an app without a decision',
    mock.events.at(-1), ['SetPermission', ['notifications', false, 'notification', 'org.example.Chat', ['no']]]);
check('capture indicators default on', captureIndicators(null), { camera: true, microphone: true });
check('a camera indicator opt-out does not disable the microphone indicator',
    captureIndicators({ privacy: { cameraIndicator: false } }), { camera: false, microphone: true });
const gtk = (enabled, age) => ({ Settings: { get_default: () => ({
    gtk_recent_files_enabled: enabled, gtk_recent_files_max_age: age,
}) } });
check('disabling recent files hides existing entries', recentCutoff(gtk(false, 30)) === Infinity, true);
check('zero retention hides existing entries', recentCutoff(gtk(true, 0)) === Infinity, true);
check('retention of a week uses a seven-day cutoff',
    Math.abs(recentCutoff(gtk(true, 7)) - (Date.now() / 1000 - 7 * 86400)) < 1, true);

// Bounded concurrency and cancellable getBus checks.
{
    let active = 0;
    let peak = 0;
    const out = await mapBounded([0, 1, 2, 3, 4, 5, 6, 7], 3, async (item) => {
        active++;
        if (active > peak) peak = active;
        await new Promise((resolve) => GLib.timeout_add(0, 5, () => { resolve(); return false; }));
        active--;
        return item * 2;
    });
    check('mapBounded preserves order and caps concurrency', [out, peak <= 3 && peak > 1], [[0, 2, 4, 6, 8, 10, 12, 14], true]);
    check('mapBounded handles an empty input list', await mapBounded([], 4, async () => 1), []);
    const cancelled = new Gio.Cancellable();
    cancelled.cancel();
    let cancelledError = false;
    try { await getBus(Gio.BusType.SESSION, cancelled); }
    catch { cancelledError = true; }
    check('getBus honors a cancelled cancellable', cancelledError, true);
}
