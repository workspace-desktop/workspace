// The Security pages against fake systemd, snapper, USBGuard and ClamAV programs.
// Run: python3 -B tests/private-buses.py --broadway gjs -m tests/security-pages.test.gjs

import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

import { privateBuses } from './private-buses.js';
import * as Mock from './security-mocks.js';

const { wait } = Mock;
const { system, session } = privateBuses();
const HOME = GLib.get_home_dir();
const DB = `${HOME}/db`;
const ETC = `${HOME}/root`;
Mock.fakePrograms(`${HOME}/bin`, {});
GLib.mkdir_with_parents(`${ETC}/etc/clamav`, 0o755);
GLib.file_set_contents(`${ETC}/etc/clamav/clamd.conf`, Mock.ARCH_CONF);

const virus = (await import('../pages/virus-scanning.js')).default;
const usb = (await import('../pages/usb-security.js')).default;
const snapshots = (await import('../pages/system-snapshots.js')).default;
const Scan = await import('../lib/security/scan.js');

Gtk.init();
let count = 0;
const ok = (condition, what) => {
    if (!condition) throw new Error(`FAILED: ${what}\n${text()}`);
    print(`ok ${++count} - ${what}`);
};
const until = async (test, what) => {
    for (let i = 0; i < 400; i++) {
        if (test()) return ok(true, what);
        await wait(25);
    }
    return ok(false, what);
};

const window = new Gtk.Window({ default_width: 900, default_height: 700 });
let teardowns = [];
const open = (pageModule, extra = {}) => {
    teardowns.forEach((fn) => fn());
    teardowns = [];
    window.set_child(pageModule.build({
        getWindow: () => window, oops: (m) => { throw new Error(m); }, onTeardown: (fn) => teardowns.push(fn),
        clamav: { dbDir: DB, confDir: ETC }, ...extra,
    }));
    window.present();
};
function* all(w) {
    if (!w || !w.visible) return;
    yield w;
    for (let c = w.get_first_child(); c; c = c.get_next_sibling()) yield* all(c);
}
const top = () => [...all(window.get_child())];
const text = () => top().filter((w) => w instanceof Gtk.Label).map((l) => l.label).join('\n');
const shows = (s) => text().includes(s);
const rowOf = (title) => top().find((w) => w._title?.label === title);
const button = (label, from = window.get_child()) => [...all(from)].find((w) => w instanceof Gtk.Button && w.label === label);
const answer = async (label) => {
    const list = Gtk.Window.get_toplevels();
    for (let i = 0; i < 200; i++) {
        for (let n = 0; n < list.get_n_items(); n++) {
            const w = list.get_item(n);
            const b = w !== window && w.visible && button(label, w);
            if (b) return b.emit('clicked');
        }
        await wait(20);
    }
    throw new Error(`no dialog with ${label}`);
};

const root = new Mock.FakeSystemd(system, Mock.ARCH_UNITS());
const user = new Mock.FakeSystemd(session, {});

const { lazyPage } = await import('../lib/security/lazy.js');
open({ build: lazyPage('Broken page', 'Test', 'Loading', async () => ({
    mount() { throw new Error('test mount failure'); },
})) });
await until(() => shows('This page could not be loaded. test mount failure'), 'an error while building a page stays visible');

// --- virus scanning ---
open(virus);
await until(() => shows('It is not installed'), 'a missing ClamAV shows one row');
ok(!button('Scan now'), 'and no controls that cannot work');

Mock.fakePrograms(`${HOME}/bin2`, { clamdscan: Mock.FAKE_SCANNER, clamscan: Mock.FAKE_SCANNER });
open(virus);
await until(() => shows('There are none yet'), 'missing definitions are explained');
ok(!button('Scan now').sensitive && shows('A scan needs the virus definitions first.'), 'the scan button is off and says why');

Mock.writeDefinitions(DB, 9, 'daily.cvd');
await until(() => shows('9 days old') && shows('This is too old'), 'the first daily.cvd download appears by itself, with an age warning');
Mock.writeDefinitions(DB, 1);
await until(() => shows('1 day old') && !shows('This is too old'), 'an update shows at once');

ok(shows('If your account cannot reach it'), 'a running service does not promise immediate scans');
const updates = rowOf('Automatic updates');
ok(updates._switch.active, 'the switch shows the running service');
root.mode = 'refuse';
updates._switch.set_active(false);
ok(updates._switch.active && !updates._switch.sensitive, 'a click changes nothing until systemd answers');
await until(() => shows('Permission was not given'), 'a refusal says why');
await wait(300);
ok(updates._switch.active && updates._switch.sensitive && shows('Permission was not given'), 'the switch stays on and usable');
root.mode = 'fail';
updates._switch.set_active(false);
await until(() => shows('Unit <b>x</b> has a bad setting.'), 'a failure shows the text of systemd without markup');
root.mode = 'slow';
updates._switch.set_active(false);
await wait(300);
ok(shows('Waiting for the system') && updates._switch.active, 'a slow answer keeps the old state');
await until(() => shows('The list gets older every day') && !updates._switch.active, 'and the new state follows');
root.mode = 'ok';
root.calls.length = 0;
rowOf('Keep the scanner ready')._switch.set_active(false);
await until(() => shows('Each scan then loads the definitions itself'), 'the scanner service turns off');
ok(root.calls.includes('Stop clamav-daemon.socket replace'), 'with the socket that would start it again');
ok(root.interactive, 'every system change lets polkit ask');
root.set('clamav-daemon.service', { active: true });
await until(() => rowOf('Keep the scanner ready')._switch.active, 'a change made elsewhere shows up');

const Service = await import('../lib/security/scan-service.js');
const literal = '/folder/${HOME}/%h';
await Service.startScan(session, [literal]);
const [[, argv, flags]] = user.transient[2].find(([key]) => key === 'ExecStartEx')[1];
ok(argv.at(-1) === literal && flags.includes('no-env-expand'), 'systemd gets a literal folder name');

// A real run of tools/virus-scan.js with a fake scanner.
const files = `${HOME}/files`;
for (const f of ['a.txt', 'VIRUS <b>x.txt', 'line\nbreak']) {
    GLib.mkdir_with_parents(files, 0o755);
    GLib.file_set_contents(`${files}/${f}`, 'x');
}
Scan.saveChoice({ folders: [files], exclude: [] });
let child = null;
user.onTransient = (argv) => { child = Gio.Subprocess.new(argv, Gio.SubprocessFlags.NONE); };
user.onStop = () => child.send_signal(15);
open(virus);
await until(() => button('Scan now')?.sensitive, 'ready to scan');
GLib.file_set_contents(`${HOME}/hold`, ''); // the scanner waits, so that the page can't miss it
button('Scan now').emit('clicked');
await until(() => button('Stop'), 'the page follows the running scan');
GLib.unlink(`${HOME}/hold`);
await until(() => shows('2 files, 1 reported') && shows('1 file with a line break in the name was skipped'), 'and shows its result');
ok(user.transient[2].some(([k, v]) => k === 'Nice' && v === 19), 'the scan runs with the lowest priority');
const find = `${files}/VIRUS <b>x.txt`;
ok(shows('VIRUS <b>x.txt') && shows(`In ${files}. Reported as`) && GLib.file_test(find, GLib.FileTest.EXISTS), 'the find is listed as plain text and still there');
button('Move to quarantine').emit('clicked');
await until(() => button('Put back') && !button('Move to quarantine'), 'it moves to quarantine on request');
ok(!GLib.file_test(find, GLib.FileTest.EXISTS), 'the file is gone from its folder');
button('Put back').emit('clicked');
await answer('Put back');
await until(() => GLib.file_test(find, GLib.FileTest.EXISTS) && button('Move to quarantine'), 'and comes back');
button('Move to quarantine').emit('clicked');
await until(() => button('Delete'), 'again in quarantine');
button('Delete').emit('clicked');
await answer('Cancel');
await wait(200);
ok(!!button('Delete'), 'Cancel deletes nothing');
button('Delete').emit('clicked');
await answer('Delete');
await until(() => !button('Delete'), 'deleting takes a second yes');

GLib.file_set_contents(`${files}/SLOW.txt`, 'x');
button('Scan now').emit('clicked');
await until(() => button('Stop') && shows('of 2 files checked'), 'a slow scan shows progress');
button('Stop').emit('clicked');
await until(() => button('Scan now') && shows('You stopped the scan'), 'Stop ends it');
GLib.unlink(`${files}/SLOW.txt`);
const originalPath = GLib.getenv('PATH');
const during = `${files}/during`;
GLib.file_set_contents(during, 'x');
Scan.writeJson(Scan.RESULT_PATH, { state: 'done', found: 0, finds: [{ path: during, virus: 'Test' }] });
open(virus);
await until(() => button('Move to quarantine') && shows('earlier reports'), 'a previous find is available before a new scan');
Mock.fakePrograms(`${HOME}/ping`, {
    clamdscan: 'echo ping > "$HOME/pinging"; exec sleep 30',
    clamscan: 'exit 1',
    find: 'echo walk > "$HOME/walked"',
});
button('Scan now').emit('clicked');
await until(() => button('Stop') && GLib.file_test(`${HOME}/pinging`, GLib.FileTest.EXISTS), 'the service check is running');
button('Move to quarantine').emit('clicked');
await until(() => button('Stop') && button('Put back') && !button('Move to quarantine'), 'quarantine updates during a scan');
button('Stop').emit('clicked');
await until(() => button('Scan now') && shows('You stopped the scan') && shows('after 0 files'), 'Stop ends the service check');
ok(!GLib.file_test(`${HOME}/walked`, GLib.FileTest.EXISTS), 'a cancelled service check never starts find');
GLib.setenv('PATH', originalPath, true);
// Scan with both engines. Run the same worker a scheduled scan would use.
const scanAgain = async (choice) => {
    Scan.saveChoice(choice);
    const worker = Gio.Subprocess.new(argv.slice(0, 3), Gio.SubprocessFlags.NONE);
    const timeout = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 15, () => {
        worker.force_exit();
        return GLib.SOURCE_REMOVE;
    });
    await new Promise((resolve) => worker.wait_async(null, resolve));
    if (worker.get_if_signaled()) throw new Error('The scan stalled or was killed.');
    GLib.source_remove(timeout);
    return Scan.readScan(Scan.RESULT_PATH);
};
// Each batch fills the output pipe while find still has more names to send.
const large = `${HOME}/large`;
GLib.mkdir_with_parents(large, 0o700);
const long = 'x'.repeat(210);
for (let i = 0; i < 3000; i++) GLib.file_set_contents(`${large}/${long}${i}`, 'x');
const many = await scanAgain({ folders: [large], exclude: [] });
ok(many.engine === 'service' && many.state === 'done' && many.scanned === 3000, 'a long list cannot block the service scan');
const skipped = `${files}/skip/device`;
const locked = `${files}/locked`;
const missing = `${HOME}/unplugged`;
GLib.mkdir_with_parents(skipped, 0o700);
GLib.mkdir_with_parents(locked, 0o700);
const prior = [`${files}/a.txt`, `${files}/unreadable`, `${skipped}/VIRUS`, `${locked}/old`];
for (const path of prior) GLib.file_set_contents(path, 'x');
const unplugged = `${missing}/on-disk`;
Scan.writeJson(Scan.RESULT_PATH, { state: 'done', finds: [...prior.map((path) => ({ path, virus: 'Test' })),
    { path: unplugged, virus: 'Test', mount: missing }] });
const selection = { folders: [files, skipped, missing], exclude: [`${files}/skip`] };
Mock.fakePrograms(`${HOME}/service`, { clamdscan: Mock.FAKE_SCANNER.replace('  *VIRUS*)', '  *unreadable) echo "ERROR: Can\'t access file $f";;\n  *VIRUS*)') });
GLib.chmod(locked, 0);
try {
    const service = await scanAgain(selection);
    ok(service.engine === 'service' && service.total === 2 && service.found === 0, 'a chosen folder under an exclusion stays out of the service scan');
    ok(service.state === 'done' && service.unreadable === 1, 'a file that disappeared does not stop the service scan');
    ok(service.finds.map((f) => f.path).join() === [...prior.slice(1), unplugged].join(), 'only an earlier report with a clean answer disappears');
    await until(() => shows('on-disk'), 'the earlier report stays visible while its disk is missing');
    await until(() => shows('Some folders could not be read') && shows(missing) && !shows('nothing found'), 'the service reports unreadable and unplugged folders');
    GLib.setenv('PATH', originalPath, true);
    Mock.fakePrograms(`${HOME}/program`, {
        clamscan: 'echo "LibClamAV Error: partial archive"; echo "$HOME/files/a.txt: OK"; exit ${STATUS:-0}',
    });
    const program = await scanAgain(selection);
    ok(program.engine === 'program' && program.state === 'done' && program.issues.some((i) => i.reason === 'scanner'),
        'a library error does not fail a completed clamscan run');
    await until(() => shows('Some folders could not be read') && shows('skipped some content'), 'the program reports unreadable folders too');
    GLib.setenv('STATUS', '2', true);
    const partial = await scanAgain(selection);
    ok(partial.scanned === 1 && partial.state === 'done', 'exit status 2 keeps the files already checked');
} finally {
    GLib.chmod(locked, 0o700);
    GLib.unsetenv('STATUS');
    GLib.setenv('PATH', originalPath, true);
}
const small = { folders: [`${HOME}/small`], exclude: [] };
const [folder] = small.folders;
GLib.mkdir_with_parents(folder, 0o700);
for (const name of ['ok', 'gone']) GLib.file_set_contents(`${folder}/${name}`, 'x');
Mock.fakePrograms(`${HOME}/partial`, { clamscan: `echo "$HOME/small/ok: OK"
echo "$HOME/small/gone: Access denied"
exit 2` });
Scan.writeJson(Scan.RESULT_PATH, { finds: [{ path: `${folder}/ok`, virus: 'Test' }] });
const partial = await scanAgain(small);
ok(partial.state === 'done' && partial.unreadable === 1 && !partial.issues.length && !partial.finds.length,
    'an unreadable file explains status 2 and a clean answer clears a report');
GLib.setenv('PATH', originalPath, true);
Mock.fakePrograms(`${HOME}/errors`, { clamscan: 'echo "$HOME/small/ok: OK"; echo "$HOME/small/gone: OK"; exit 2' });
const unexplained = await scanAgain(small);
ok(unexplained.state === 'done' && unexplained.issues[0]?.reason === 'scanner', 'unexplained status 2 warns about skipped content');
GLib.setenv('PATH', originalPath, true);
Mock.fakePrograms(`${HOME}/short`, { clamdscan: 'test "$1" = --ping && exit 0; echo "$HOME/small/ok: OK"; echo "no reply from clamd"; exit 2' });
const short = await scanAgain(small);
ok(short.scanned === 1 && short.issues[0]?.reason === 'unanswered', 'missing replies warn even when xargs exits with 123');
GLib.setenv('PATH', originalPath, true);
Mock.fakePrograms(`${HOME}/vanished`, { clamscan: 'echo "$HOME/small/ok: OK"' });
const vanished = await scanAgain(small);
ok(vanished.state === 'done' && vanished.issues.map((i) => i.reason).join() === 'unanswered', 'a file deleted during the scan is not called a scanner error');
GLib.setenv('PATH', originalPath, true);
const uncertain = { path: `${folder}/bad\ufffd`, virus: 'Old' };
Scan.writeJson(Scan.RESULT_PATH, { finds: [uncertain] });
Mock.fakePrograms(`${HOME}/collision`, { clamscan: 'printf "$HOME/small/bad\\377: OK\\n$HOME/small/gone: Access denied\\n"' });
ok((await scanAgain(small)).finds.length === 1, 'a clean answer for an ambiguous name cannot clear an earlier report');
GLib.setenv('PATH', originalPath, true);
Scan.writeJson(Scan.RESULT_PATH, { finds: [uncertain] });
ok(!(await scanAgain(small)).finds.length, 'a full scan clears an ambiguous name it did not report again');
const away = [uncertain, { path: `${folder}/ok`, virus: 'Old' }].map((f) => ({ ...f, mount: 'another disk' }));
Scan.writeJson(Scan.RESULT_PATH, { finds: away });
ok((await scanAgain(small)).finds.length === 2, 'a scan of another disk in the same place clears nothing');
Scan.writeJson(Scan.RESULT_PATH, { state: 'done', found: 0, finds: [{ path: `${folder}/gone`, virus: 'Old' }] });
open(virus);
await until(() => shows('earlier reports') && button('Move to quarantine'), 'the summary mentions the earlier report');
button('Move to quarantine').emit('clicked');
await until(() => !shows('earlier reports') && !button('Move to quarantine'), 'moving the last earlier report updates the summary');
Mock.fakePrograms(`${HOME}/walk`, {
    clamdscan: Mock.FAKE_SCANNER,
    find: 'case "$*" in *-print0*) printf "%s\\0" "$HOME/files/a.txt"; exit 1;; *) printf .;; esac',
});
const raced = await scanAgain({ folders: [files], exclude: [] });
ok(raced.issues.some((i) => i.reason === 'walk'), 'the service reports a failed walk even after a successful count');
GLib.setenv('PATH', originalPath, true);
Mock.fakePrograms(`${HOME}/badname`, { clamscan: 'printf "/bad\\377: Test.Report FOUND\\n"; exit 1' });
Scan.writeJson(Scan.RESULT_PATH, { state: 'done' });
await scanAgain(selection);
await until(() => shows('Test.Report') && shows('cannot move this file') && !button('Move to quarantine'), 'a find with invalid UTF-8 is visible without a move button');
GLib.setenv('PATH', originalPath, true);
user.mode = 'fail';
button('Scan now').emit('clicked');
await until(() => shows('has a bad setting'), 'a scan that cannot start says why');
user.mode = 'ok';

const timer = 'workspace-virus-scan-scheduled.timer';
const schedule = rowOf('Scan on a schedule');
schedule._dropdown.set_selected(2);
ok(schedule._dropdown.selected === 0, 'the schedule changes only with systemd');
const written = `${GLib.get_user_config_dir()}/systemd/user/${timer}`;
await until(() => user.units[timer]?.active && GLib.file_test(written, GLib.FileTest.EXISTS), 'the weekly timer is written and started');
user.set(timer, { props: { TimersCalendar: new GLib.Variant('a(sst)', [['OnCalendar', 'Mon *-*-* 13:00:00', 0]]), NextElapseUSecRealtime: new GLib.Variant('t', 1797800000e6) } });
await until(() => schedule._dropdown.selected === 2 && shows('Next scan on'), 'and the row follows it');
schedule._dropdown.set_selected(0);
await until(() => !user.units[timer].active && !GLib.file_test(written, GLib.FileTest.EXISTS), 'Off removes it again');

ok(shows('sudo sh -c') && !rowOf('Watch folders all the time'), 'monitoring without a setup shows the command, not a switch');
ok(shows('adds your home folder') && !shows('your downloads folder'), 'without a downloads folder the command names the home folder');
GLib.file_set_contents(`${ETC}/etc/clamav/clamd.conf`, `${Mock.ARCH_CONF}OnAccessIncludePath /home/a\nOnAccessExcludeUname clamav\n`);
root.set('clamav-clamonacc.service', { exec: ['/usr/sbin/clamonacc', '-F', '--fdpass'] });
await until(() => rowOf('Watch folders all the time')?._switch.sensitive, 'after the setup there is a switch');
rowOf('Watch folders all the time')._switch.set_active(true);
await until(() => rowOf('Watch folders all the time')._switch.active, 'that turns monitoring on');
GLib.file_set_contents(`${ETC}/etc/clamav/clamd.conf`, `${Mock.ARCH_CONF}OnAccessIncludePath /home/a\nOnAccessMaxFileSize 0\n`);
root.set('clamav-clamonacc.service', { active: true });
await until(() => shows('adds no size limit') && !shows('up to 0'), 'a zero monitoring limit allows any size');
ok(rowOf('Watch folders all the time')._switch.active && shows("scanner's own account") && shows('sudo sh -c'),
    'active monitoring without an exclusion keeps the switch and shows how to fix it');
GLib.file_set_contents(`${ETC}/etc/clamav/clamd.conf`, `${Mock.ARCH_CONF}OnAccessIncludePath /ignored\nOnAccessMountPath /mnt\nOnAccessExcludeUname clamav\nOnAccessPrevention yes\n`);
root.set('clamav-clamonacc.service', { active: true });
await until(() => shows('File systems: /mnt') && !shows('/ignored') && shows('without blocking access'), 'mount monitoring overrides folders and prevention');
ok(!shows('sudo sh -c'), 'the setup command goes away when monitoring is ready');
root.set('clamav-daemon.service', { active: false });
root.set('clamav-clamonacc.service', { active: false });
await until(() => !rowOf('Watch folders all the time')._switch.sensitive && shows('Turn on "Keep the scanner ready" first'), 'without the scanner it is off and says why');

root.set('clamav-freshclam.service', { missing: true });
open(virus);
await until(() => shows('The update service is not installed.') && shows('Add the missing services'), 'a service in a separate package gets an install command');

// --- USB ---
root.set('usbguard.service', { masked: true });
open(usb);
await until(() => shows('It is not installed'), 'a mask left by a failed USBGuard installation does not count as installed');
ok(shows('Workspace never starts a program from a disk'), 'the disk facts are there without USBGuard');
Mock.fakePrograms(`${HOME}/usb`, { usbguard: 'exit 1' });
root.set('usbguard.service', { active: false, masked: false });
await until(() => shows('USB protection is off') && shows('usbguard generate-policy'), 'turned off, the setup command writes the rules first');
ok(shows('may stay blocked until you restart') && !shows('usbguard-dbus.service'), 'the off state warns about restart and omits the missing bridge');
ok(!rowOf('USBGuard'), 'and there is no switch that could lock the keyboard');
const guard = new Mock.FakeGuard(system, Mock.DEVICES());
root.set('usbguard.service', { active: true, enabled: true });
await until(() => rowOf('USBGuard') && shows('often in a package called usbguard-dbus'), 'without the D-Bus part it says so');
ok(shows('USBGuard applies its rules'), 'the active service makes no promise about the rules');
root.set('usbguard-dbus.service', { missing: false });
await until(() => shows('sudo systemctl enable --now usbguard-dbus.service'), 'an installed bridge replaces the missing package message');
root.set('usbguard-dbus.service', { missing: true });
await until(() => shows('often in a package called usbguard-dbus'), 'removing the bridge updates the row too');
guard.appear();
await until(() => rowOf('SanDisk Ultra'), 'the devices appear');
let wrong = false;
open(usb);
await until(() => (wrong ||= shows('answers Settings is')) || rowOf('SanDisk Ultra'), 'a page that opens later finds them too');
ok(!wrong, 'and never claims that a part is missing');
ok(!shows('xHCI') && shows('Free <b>iPhone</b>'), 'names are plain text and the ports of the computer are left out');
ok(!button('Block', rowOf('USB Receiver')).sensitive && shows('you could lock yourself out'), 'a keyboard cannot be blocked');
ok(!button('Block', rowOf('Bluetooth')).sensitive, 'a Bluetooth keyboard keeps its adapter');
ok(!button('Block', rowOf('USB2.1 Hub')).sensitive, 'a hub cannot be blocked');
guard.refuse = true;
button('Always allow').emit('clicked');
await until(() => shows('Permission was not given'), 'a refused permission says why');
guard.refuse = false;
button('Always allow').emit('clicked');
await until(() => !button('Always allow') && guard.calls.at(-1)?.join() === '9,0,true', 'allowing a device');
button('Block', rowOf('SanDisk Ultra')).emit('clicked');
await answer('Block');
await until(() => guard.calls.at(-1).join() === '6,1,true' && button('Allow once'), 'blocking a disk takes a second yes');
const protection = rowOf('USBGuard');
protection._switch.set_active(false);
await answer('Cancel');
await wait(200);
ok(protection._switch.active && root.units['usbguard.service'].active, 'Cancel keeps the protection on');
guard.vanish();
await until(() => !rowOf('SanDisk Ultra'), 'the list goes when the service goes');

root.calls.length = 0;
protection._switch.set_active(false);
await answer('Turn off');
await until(() => shows('USB protection is off'), 'turning off works without the bridge unit');
ok(!root.calls.some((c) => c.includes('usbguard-dbus.service')), 'no call tries to disable the missing bridge');

// --- snapshots ---
const launches = [];
const showSnapshots = (which, files = {}, mountinfo = Mock.BTRFS, name = 'Fedora') => {
    const dir = `${ETC}/${which}`;
    Mock.snapshotFiles(dir, files);
    open(snapshots, { mountinfo, snapshots: { root: dir, name, family: 'fedora', launch: (app) => launches.push(app.path) } });
};
const noSetup = () => !/ALLOW_USERS|TIMELINE_CREATE|create-config|install snapper|enable --now/.test(text())
    && !top().some((w) => w instanceof Gtk.Switch);
root.calls.length = 0;
showSnapshots('nothing', {}, Mock.EXT4);
await until(() => shows('unavailable on ext4'), 'ext4 without a snapshot service');
ok(!shows('Snapper') && !shows('openSUSE'), 'no unrelated setup or rollback directions');
showSnapshots('fedora');
await until(() => shows('sudo dnf install snapper'), 'Fedora with Btrfs can install Snapper');

const snapper = new Mock.FakeSnapper(system, [], Mock.SNAPSHOTS(14));
root.units['snapper-timeline.timer'] = Mock.HOURLY;
showSnapshots('empty', Mock.SNAP_BIN);
await until(() => shows("sudo snapper -c 'root' create-config '/'"), 'without a configuration there is a command');
snapper.configs = [Mock.CONFIG({ TIMELINE_CREATE: 'no', NUMBER_LIMIT_IMPORTANT: '15' })];
snapper.denied = true;
snapper.signal('ConfigCreated', new GLib.Variant('(s)', ['root']));
await until(() => shows("/usr/bin/pkexec /usr/bin/snapper -c 'root' list"), 'one read in a terminal when no manager is available');
ok(!shows('ALLOW_USERS') && !button('Create'), 'a private list never offers permanent access or creation');
const optional = top().find((w) => w instanceof Gtk.Expander && w.label === 'Optional hourly snapshots');
ok(optional && !optional.expanded, 'extra hourly snapshots start collapsed on a manual setup');
optional.expanded = true;
ok(shows('disk space') && shows('TIMELINE_CREATE=yes'), 'the optional command explains disk use');
root.set('snapper-boot.timer', { active: true });
await until(() => shows('snapshot at startup') && !shows('Optional hourly'), 'a startup timer suppresses the extra schedule');
root.set('snapper-boot.timer', { active: false });
showSnapshots('private', { '/usr/bin/snapper': Mock.SNAP_BIN['/usr/bin/snapper'] });
await until(() => shows('Ask an administrator') && !shows('pkexec'), 'no one-time command without an installed helper');

const hidden = window.get_child();
hidden.visible = false;
Mock.snapshotFiles(`${ETC}/private`, { '/usr/share/applications/btrfs-assistant.desktop': '' });
hidden.visible = true;
await until(() => button('Open Btrfs Assistant') && !shows('Ask an administrator'), 'returning to the page finds a newly installed manager');

// Exercise the real launcher with a private desktop entry and no application scope.
const probe = `${ETC}/probe`;
Mock.snapshotFiles(probe, {
    ...Mock.SNAP_BIN,
    '/usr/share/applications/btrfs-assistant.desktop': `[Desktop Entry]\nType=Application\nName=Probe\nExec=${probe}/check\n`,
    '/check': '#!/bin/sh\nprintf "%s|%s|%s" "$LD_PRELOAD" "$GSK_RENDERER" "$GLIBC_TUNABLES" > "$HOME/launch-env"\n',
});
open(snapshots, { mountinfo: Mock.BTRFS, snapshots: { root: probe } });
await until(() => button('Open Btrfs Assistant'), 'the probe entry offers the real launch button');
const env = {
    LD_PRELOAD: 'libgtk4-layer-shell.so.0', GSK_RENDERER: 'cairo', WORKSPACE_DEFAULT_GSK_RENDERER: 'cairo',
    GLIBC_TUNABLES: 'glibc.malloc.arena_max=2', WORKSPACE_DEFAULT_GLIBC_TUNABLES: '1',
    WORKSPACE_APP_SLICE: null, WORKSPACE_APP_PIDS_FILE: null,
};
const saved = Object.keys(env).map((key) => [key, GLib.getenv(key)]);
const setEnv = ([key, value]) => value === null ? GLib.unsetenv(key) : GLib.setenv(key, value, true);
try {
    Object.entries(env).forEach(setEnv);
    button('Open Btrfs Assistant').emit('clicked');
    await until(() => GLib.file_test(`${HOME}/launch-env`, GLib.FileTest.IS_REGULAR)
        && GLib.file_get_contents(`${HOME}/launch-env`)[1].length > 0, 'the probe launches');
    ok(new TextDecoder().decode(GLib.file_get_contents(`${HOME}/launch-env`)[1]) === '||',
        'the manager inherits neither the GTK4 preload nor the shell defaults');
} finally {
    saved.forEach(setEnv);
}

const homeMount = `${Mock.BTRFS}31 30 0:26 /@home ${HOME} rw - btrfs /dev/a rw\n`;
showSnapshots('cachy', Mock.CACHY, homeMount, 'CachyOS');
await until(() => shows('CachyOS takes snapshots before and after') && shows('Limine boot menu'), 'update hooks and Limine work without a running watcher');
ok(shows('50 recent') && shows('15 marked important') && !shows('5 hourly') && noSetup(), 'only relevant limits and no competing commands');
ok(!shows('pkexec') && !button('Create') && !launches.length, 'opening the page never starts an app or asks for permission');
button('Open Btrfs Assistant').emit('clicked');
button('Open Limine Restore').emit('clicked');
ok(launches[0].endsWith('/btrfs-assistant.desktop') && launches[1].endsWith('/limine-snapper-restore.desktop'), 'the system tools open on request');
top().find((w) => w instanceof Gtk.Expander && w.label === 'Home folder').expanded = true;
ok(shows("snapper -c 'home' create-config"), 'home setup appears only after expansion');
snapper.configs = [Mock.CONFIG({ TIMELINE_CREATE: 'no', NUMBER_CLEANUP: 'no' })];
snapper.signal('ConfigModified', new GLib.Variant('(s)', ['root']));
await until(() => shows('can fill the disk') && !shows('removes old snapshots automatically'),
    'timeline cleanup cannot remove snap-pac snapshots');
snapper.configs = [Mock.CONFIG({ TIMELINE_CREATE: 'no' })];
showSnapshots('suse', Mock.SUSE, Mock.BTRFS, 'openSUSE Tumbleweed');
await until(() => shows('Zypper') && shows('Snapper rollback') && button('Open YaST'), 'Tumbleweed offers YaST and its own GRUB rollback instructions');
ok(noSetup() && !shows('Limine'), 'no second setup on Tumbleweed');
button('Open YaST').emit('clicked');
ok(launches.at(-1).endsWith('/YaST2/org.opensuse.yast.Snapper.desktop'), 'the YaST snapshot module opens');

root.units['cron.service'] = { active: true };
for (const btrfs of [false, true]) {
    const mode = btrfs ? 'Btrfs' : 'rsync';
    showSnapshots(mode, Mock.TIMESHIFT(btrfs), btrfs ? Mock.BTRFS : Mock.EXT4);
    await until(() => shows(`Timeshift is set to take ${mode} snapshots daily`) && shows('is set to keep 5 daily'), `Timeshift schedule in ${mode} mode`);
    ok(noSetup() && !shows('unavailable') && shows('2 at startup') === btrfs, 'no competing setup or unsupported file system message');
    button('Open Timeshift').emit('clicked');
    ok(launches.at(-1).endsWith('/timeshift-gtk.desktop'), 'the Timeshift launcher opens');
}
root.set('cron.service', { active: false });
await until(() => shows('schedule is not running') && !shows('daily') && !shows('at startup'),
    'inactive cron hides the schedule and counts');
root.set('crond.service', { active: true });
await until(() => shows('5 daily') && shows('2 at startup'), 'a running crond restores the schedule');
const partialJobs = Mock.TIMESHIFT(true);
delete partialJobs['/etc/cron.d/timeshift-boot'];
showSnapshots('partial-timeshift', partialJobs);
await until(() => shows('5 daily') && !shows('at startup') && shows('part of the schedule'), 'the boot schedule needs its own cron file');
delete partialJobs['/etc/cron.d/timeshift-hourly'];
showSnapshots('missing-cron', partialJobs);
await until(() => shows('schedule is not running') && !shows('daily') && noSetup(), 'a JSON file alone cannot schedule Timeshift');
root.units['crond.service'] = { active: false };
root.units['cronie.service'] = { active: true };
showSnapshots('boot-only', { ...partialJobs, '/etc/cron.d/timeshift-boot': '@reboot root timeshift --create --scripted --tags B' });
await until(() => shows('2 at startup') && !shows('daily'), 'cronie can run the boot job independently');
showSnapshots('private-timeshift', { ...Mock.SNAP_BIN, '/etc/timeshift/timeshift.json': '{' });
await until(() => shows('could not read its schedule') && shows('50 recent'), 'a private or broken Timeshift file does not hide Snapper');
ok(noSetup(), 'an unknown schedule precludes a competing setup');
showSnapshots('other', {
    '/etc/yabsnap/configs/example.conf': '[DEFAULT]\nsource = /\ndest_prefix = /.snapshots/test-\nkeep_daily = 5',
    '/usr/share/libalpm/hooks/01-yabsnap-pacman-pre.hook': 'Exec = /usr/share/yabsnap/yabsnap.sh internal-preupdate',
    '/etc/btrbk/btrbk.conf': 'volume /mnt/disk',
    '/etc/grub.d/41_snapshots-btrfs': '#!/bin/sh\nexit 1',
});
root.units['yabsnap.timer'] = root.units['btrbk.timer'] = root.units['grub-btrfsd.service'] = { active: true };
await until(() => shows('before package changes and on a schedule') && shows('btrbk timer') && shows('grub-btrfs updates'), 'multiple existing snapshot tools remain visible');
ok(noSetup(), 'yabsnap and btrbk preclude a new setup');

root.units['grub-btrfsd.service'] = { missing: true };
showSnapshots('fedora-grub', { ...Mock.SNAP_BIN, '/etc/default/grub-btrfs/config': '# defaults' });
await until(() => shows('grub-btrfs can add'), 'the public configuration identifies grub-btrfs without access to grub.d');
root.units['grub-btrfsd.service'] = { active: true };
showSnapshots('grub-service', Mock.SNAP_BIN);
await until(() => shows('grub-btrfs updates'), 'the service alone identifies grub-btrfs');
showSnapshots('grub-disabled', { ...Mock.SNAP_BIN, '/etc/default/grub-btrfs/config': 'GRUB_BTRFS_DISABLE="true"' });
await until(() => shows('View snapshots') && !shows('grub-btrfs'), 'an explicit disable overrides the service');
root.units['grub-btrfsd.service'] = { missing: true };
showSnapshots('manual', Mock.SNAP_BIN);
await until(() => shows('View snapshots'), 'a private list shows the visible configuration');
snapper.denied = false;
snapper.configs = [Mock.CONFIG({ NUMBER_LIMIT: '2-50' })];
root.set('snapper-cleanup.timer', { active: false });
snapper.signal('ConfigModified', new GLib.Variant('(s)', ['root']));
await until(() => shows('number 14') && shows('4 older snapshots') && !shows('ALLOW_USERS='), 'with access the newest snapshots are listed');
ok(shows('2-50') && shows('cleanup timer is inactive'), 'a limit does not imply active cleanup');
ok(!shows('takes a snapshot every hour'), 'a timeline needs both the configuration and the timer');
ok(shows('pacman -Syu <b>linux</b>'), 'descriptions are plain text');
snapper.configs = [Mock.CONFIG({ NUMBER_LIMIT: '0' })];
snapper.signal('ConfigModified', new GLib.Variant('(s)', ['root']));
await until(() => !shows('2-50') && shows('0 recent'), 'cleanup can have a limit of zero');
snapper.configs = [Mock.CONFIG({ TIMELINE_CLEANUP: 'no' })];
root.set('snapper-cleanup.timer', { active: true });
snapper.signal('ConfigModified', new GLib.Variant('(s)', ['root']));
await until(() => shows('can fill the disk') && !shows('removes old snapshots automatically'),
    'number cleanup cannot remove timeline snapshots');
snapper.configs = [Mock.CONFIG({ TIMELINE_CLEANUP: 'no', NUMBER_CLEANUP: 'no' })];
snapper.signal('ConfigModified', new GLib.Variant('(s)', ['root']));
await until(() => shows('can fill the disk') && shows('no automatic limits'), 'disabled cleanup differs from a zero limit');
root.set('snapper-timeline.timer', { active: true, props: { TimersCalendar: new GLib.Variant('a(sst)', [['OnCalendar', '*-*-* 05:00:00', 0]]) } });
await until(() => shows('follows the system timer') && !shows('every hour'), 'a custom timeline is not described as hourly');
root.set('snapper-timeline.timer', { active: true, ...Mock.HOURLY });
await until(() => shows('takes a snapshot every hour'), 'the page follows the hourly timer');
ok(root.calls.length === 0 && noSetup(), 'no service or configuration changes');
snapper.broken = true;
button('Create').emit('clicked');
await until(() => shows('The system reported an error: create snapshot failed.'), 'a failed snapshot says why');
snapper.broken = false;
button('Create').emit('clicked');
await until(() => shows('number 15') && shows('Created in Settings'), 'a new snapshot appears');

top().find((w) => w instanceof Gtk.Entry).set_text('München\\test');
button('Create').emit('clicked');
await until(() => shows('number 16') && shows('München\\test'), 'the page decodes snapshot descriptions');
ok(snapper.snapshots.at(-1).description === 'M\\xc3\\xbcnchen\\\\test', 'Snapper gets escaped UTF-8 bytes and backslashes');

const getHome = GLib.get_home_dir;
try {
    Gio.File.new_for_path(`${HOME}/linked`).make_symbolic_link(files, null);
    GLib.get_home_dir = () => `${HOME}/linked`;
    snapper.configs = [{ ...Mock.CONFIG(), subvolume: files }];
    open(snapshots, { snapshots: { root: `${ETC}/manual` }, mountinfo: `${Mock.EXT4}31 30 0:26 /@home ${HOME} rw - btrfs /dev/a rw\n` });
    await until(() => shows('number 16'), 'a linked home has a Snapper configuration');
    ok(!shows('create-config'), 'the resolved home needs no duplicate configuration');
} finally {
    GLib.get_home_dir = getHome;
}

teardowns.forEach((fn) => fn());
window.destroy();
print(`security-pages: ${count} checks passed`);
System.exit(0);
