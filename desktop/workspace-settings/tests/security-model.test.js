// The parsers and rules behind the Security pages, for every distribution variant.
// Needs no bus and no display: gjs -m desktop/workspace-settings/tests/security-model.test.js

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const scratch = GLib.dir_make_tmp('security-model-XXXXXX');
for (const key of ['HOME', 'XDG_CONFIG_HOME', 'XDG_STATE_HOME', 'XDG_DATA_HOME', 'XDG_RUNTIME_DIR']) {
    GLib.mkdir_with_parents(`${scratch}/${key}`, 0o700);
    GLib.setenv(key, `${scratch}/${key}`, true);
}
const Clam = await import('../lib/security/clamav.js');
const Scan = await import('../lib/security/scan.js');
const Units = await import('../lib/security/units.js');
const Service = await import('../lib/security/scan-service.js');
const Quarantine = await import('../lib/security/quarantine.js');
const Snap = await import('../lib/security/snapper.js');
const { parseDevice, setupCommand } = await import('../lib/security/usbguard.js');
const { distroFamily, installCommand } = await import('../lib/security/distro.js');

let count = 0;
const same = (actual, expected, what) => {
    const [a, b] = [JSON.stringify(actual), JSON.stringify(expected)];
    if (a !== b) throw new Error(`${what}\n  got      ${a}\n  expected ${b}`);
    print(`ok ${++count} - ${what}`);
};
const sh = (script, ...args) => {
    const [, out, err, status] = GLib.spawn_sync(null, ['sh', '-c', script, 'sh', ...args], null, GLib.SpawnFlags.SEARCH_PATH, null);
    const text = (b) => new TextDecoder().decode(b);
    return { out: text(out), err: text(err), ok: status === 0 };
};
const write = (path, text) => {
    GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o755);
    GLib.file_set_contents(path, text);
};
const read = (path) => new TextDecoder().decode(GLib.file_get_contents(path)[1]);

// --- distributions ---
same(['cachyos|arch', 'fedora|', 'opensuse-tumbleweed|opensuse suse', 'ubuntu|debian', 'linuxmint|ubuntu debian', 'nixos|']
    .map((s) => distroFamily(...s.split('|'))), ['arch', 'fedora', 'suse', 'debian', 'debian', null], 'distribution families');
same(installCommand('clamav', 'fedora'), 'sudo dnf install clamav clamd clamav-freshclam', 'Fedora splits ClamAV into three packages');
same(installCommand('usbguard', 'debian').startsWith('sudo systemctl mask usbguard.service && '), true,
    'Debian would start USBGuard without rules, so it is masked before the installation');
same(installCommand('usbguard', 'suse'), 'sudo zypper install usbguard usbguard-tools', 'openSUSE needs the command line tools too');
same(installCommand('snapper', null), null, 'no made-up command on an unknown distribution');

// --- definitions ---
const header = 'ClamAV-VDB:14 Dec 2026 06-24 +0000:28211:355834:90:X:X:svc.clamav-publisher:1797229495      ';
same(Clam.parseDefinitionsHeader(header), { version: 28211, signatures: 355834, built: 1797229495 }, 'definitions header');
same(['', 'nonsense', 'ClamAV-VDB:a:b:c', header.replace('1797229495', 'soon')].map(Clam.parseDefinitionsHeader),
    [null, null, null, null], 'broken definitions headers');
same([0, 1, 7, 8].map((d) => Clam.definitionsAge({ built: 1000 }, 1000 + d * 86400).old), [false, false, false, true], 'older than 7 days is too old');

// --- clamd.conf and monitoring, per package ---
const service = (line) => ({ unit: 'clamav-clamonacc.service', type: { ExecStart: [[line.split(' ')[0], line.split(' '), false]] } });
const arch = service('/usr/sbin/clamonacc -F --log=/var/log/clamav/clamonacc.log --move=/root/quarantine');
const fedora = service('/usr/sbin/clamonacc -F --config-file=/etc/clamd.d/scan.conf');
const suse = { ...service('/usr/sbin/clamonacc --ping 30:10 --wait --fdpass'), unit: 'clamonacc.service' };
const conf = Clam.parseClamdConf('# User nobody\nUser clamav\n#OnAccessIncludePath /home\nLocalSocket /run/clamav/clamd.ctl\n');
same(conf, { user: ['clamav'], localsocket: ['/run/clamav/clamd.ctl'] }, 'comments in clamd.conf are not settings');
const fresh = Clam.onAccessState(conf, arch);
same([fresh.ready, fresh.canRead, fresh.moves], [false, false, '/root/quarantine'], 'a fresh Arch or Debian setup is not ready and moves finds');
const full = Clam.parseClamdConf('User vscan\nOnAccessIncludePath /home/a/My Files\nonaccessexcludeuname vscan\nOnAccessPrevention yes');
same(Clam.onAccessState(full, suse).ready, true, 'openSUSE passes files to the scanner, so it is ready');
same(Clam.onAccessState(full, fedora).ready, false, 'Fedora does not, so private files stay unread');
same([Clam.onAccessState(full, suse).blocks, Clam.onAccessState(full, suse).folders], [true, ['/home/a/My Files']], 'prevention and folders');
same(Clam.onAccessState(Clam.parseClamdConf('OnAccessIncludePath /x'), suse).ready, false, 'without an excluded account it would scan its own reads');
const excluding = (line) => Clam.onAccessState(Clam.parseClamdConf(`User nobody\nOnAccessIncludePath /x\n${line}`), suse).excluded;
const nobody = sh('id -u nobody').out.trim();
same(['OnAccessExcludeUname nobody', `OnAccessExcludeUID ${nobody}`, 'OnAccessExcludeUname editor', 'OnAccessExcludeRootUID yes', 'OnAccessExcludeUID 1',
    `OnAccessExcludeUID 0\nOnAccessExcludeUID ${nobody}`].map(excluding),
    [true, true, false, false, false, false], "only the scanner's own account counts as excluded");

// Run each setup command with a fake sudo against a copy of /etc, then read the result.
write(`${scratch}/bin/sudo`, '#!/bin/sh\nshift 2\nscript=$(printf "%s" "$1" | sed "s|/etc/systemd|$ETC/systemd|g"); shift\nPATH="$FAKE:$PATH" exec sh -c "$script" "$@"\n');
write(`${scratch}/bin/systemctl`, '#!/bin/sh\necho "$@" >> "$ETC/calls"\n');
sh('chmod +x "$1"/*', `${scratch}/bin`);
for (const [name, unit, user] of [['arch', arch, 'clamav'], ['fedora', fedora, 'clamscan'], ['suse', suse, 'vscan']]) {
    const etc = `${scratch}/${name} etc`;
    write(`${etc}/clamd.conf`, `User ${user}`);
    const folder = `/home/o'neil/a "b" $(touch ${etc}/owned)`;
    const command = Clam.onAccessSetupCommand({
        folder, conf: Clam.parseClamdConf(read(`${etc}/clamd.conf`)), confPath: `${etc}/clamd.conf`, unit, scannerUnit: 'clamd.service',
    });
    same(sh('bash -n -c "$1"', command).ok, true, `${name}: the monitoring command parses`);
    const run = sh(`export PATH="$1/bin:$PATH" FAKE="$1/bin" ETC="$2"\n${command}`, scratch, etc);
    if (!run.ok) throw new Error(`${name}: ${run.err}`);
    const exec = read(`${etc}/systemd/system/${unit.unit}.d/workspace.conf`).trim().split('\n').at(-1);
    const after = { ...unit, type: { ExecStart: [['', exec.replace('ExecStart=', '').split(' '), false]] } };
    const state = Clam.onAccessState(Clam.parseClamdConf(read(`${etc}/clamd.conf`)), after);
    same([state.ready, state.folders, state.runsAs, state.moves], [true, [folder], user, null], `${name}: the setup command makes monitoring ready`);
    same(GLib.file_test(`${etc}/owned`, GLib.FileTest.EXISTS), false, `${name}: a folder name is never run as a command`);
    same(read(`${etc}/calls`), 'daemon-reload\ntry-restart clamd.service\n', `${name}: it reloads systemd and the scanner`);
}
write(`${scratch}/scan.conf`, '#LocalSocket /run/clamd.scan/clamd.sock\n');
sh(Clam.socketCommand(`${scratch}/scan.conf`).replace('sudo ', ''));
same(Clam.parseClamdConf(read(`${scratch}/scan.conf`)).localsocket, ['/run/clamd.scan/clamd.sock'], 'Fedora: the socket command turns the line on');

// --- scanner output ---
same([
    '/a/eicar: x FOUND.txt: Eicar-Test-Signature FOUND', '/a/ok: OK', '/a/x: Foo FOUND: OK', '/a/empty: Empty file', '/a/link: Symbolic link',
    '/a/noread: Failed to open file', '/a/noread: Access denied', 'line: X FOUND', 'ERROR: Could not connect to clamd on LocalSocket /x: No such file',
    'LibClamAV Error: cl_load: No such file', 'WARNING: /a/pipe: Not supported file type', '',
].map((l) => Scan.parseLine(l)?.kind ?? null),
['found', 'clean', 'clean', 'clean', null, 'unreadable', 'unreadable', null, 'fatal', 'fatal', null, null], 'lines of clamscan and clamdscan');
same(Scan.parseLine('/a/eicar: x FOUND.txt: Eicar-Test-Signature FOUND').path, '/a/eicar: x FOUND.txt', 'a path may hold the words of a result');
const lines = [];
const reader = Scan.lineReader((l) => lines.push(l));
const bytes = new TextEncoder().encode('/ä: OK\n/b: OK\n/last');
for (const b of bytes) reader.push(new Uint8Array([b]));
reader.end();
same(lines, ['/ä: OK', '/b: OK', '/last'], 'output in single bytes keeps its characters');

// --- what find lists ---
const tree = `${scratch}/tree`;
for (const f of ['a.txt', '-dash', 'skip [me]/b.txt', 'skip m/c.txt', 'new\nline', 'sub/d']) write(`${tree}/${f}`, 'x');
const choice = { folders: [tree], exclude: [`${tree}/skip [me]`] };
const find = (options) => sh('exec "$@"', ...Scan.findArgs(choice, options), '-printf', '%f|').out.split('|').filter(Boolean).sort();
same(find(), ['-dash', 'a.txt', 'c.txt', 'd'], 'a folder to leave out is matched by name, not as a pattern');
same(find({ odd: true }), ['new\nline'], 'names with a line break are counted apart');
sh('ln -s "$1" "$2"', tree, `${scratch}/chosen`);
const linked = { folders: [`${scratch}/chosen`], exclude: [] };
same(sh('exec "$@"', ...Scan.countFindArgs(linked)).out.length, 6, 'the count follows a chosen folder link');
same(sh('exec "$@"', ...Scan.findArgs(linked), '-printf', '.').out, '.....', 'the service follows the chosen link too');
const combined = sh('exec "$@"', ...Scan.countFindArgs(choice)).out;
same([combined.replace(/[^.]/g, '').length, combined.replace(/[^o]/g, '').length], [4, 1], 'single find pass counts normal and line-break names');
same(Scan.programArgs(choice).includes(`--exclude-dir=^${tree}/skip \\[me\\](/|$)`), true, 'clamscan gets an escaped expression');
same(Scan.programArgs(choice).includes('--max-dir-recursion=2048'), true, 'clamscan descends beyond the default 15 levels');
same(Scan.cleanFolders(['/a/../b', '/b', 'relative', '/x\ny', 7]), ['/b'], 'only plain absolute folders are kept');
same(Scan.cleanFolders(null), [], 'a broken list is empty');

// --- files Settings keeps ---
same(Scan.loadChoice().folders, [GLib.get_home_dir()], 'the home folder is the default');
Scan.saveChoice({ folders: ['/a', '/a'], exclude: [] });
same(Scan.loadChoice(), { folders: ['/a'], exclude: [] }, 'an empty list to leave out stays empty');
write(Scan.RESULT_PATH, '{"state":"odd","finds":[{"path":1},{"path":"/a","virus":"V"}],"scanned":-4}');
same([Scan.readScan(Scan.RESULT_PATH).state, Scan.readScan(Scan.RESULT_PATH).finds, Scan.readScan(Scan.RESULT_PATH).scanned],
    ['failed', [{ path: '/a', virus: 'V' }], 0], 'a damaged result file reads as failed');
same(Scan.readScan(Scan.RESULT_PATH).issues, [], 'older scan results have no recorded gaps');
same(Scan.readScan('/nonexistent'), null, 'no result yet');

// --- systemd ---
same(Units.unitPath('clamd@scan.service'), '/org/freedesktop/systemd1/unit/clamd_40scan_2eservice', 'unit paths as systemd writes them');
same(Units.execQuote('/a b/%h$x"\\'), '"/a b/%%h$$x\\"\\\\"', 'ExecStart quoting');
const files = Service.scheduleFiles('weekly');
same([files[Service.SCHEDULED_UNIT].includes('ConditionACPower=true'), files[Service.TIMER_UNIT].includes('OnCalendar=Mon *-*-* 13:00')], [true, true], 'the weekly timer');
if (GLib.find_program_in_path('systemd-analyze')) {
    for (const [name, text] of Object.entries(files)) write(`${scratch}/units/${name}`, text);
    const check = sh('cd "$1" && exec systemd-analyze --user verify ./*.timer ./*.service', `${scratch}/units`);
    // A container without a system bus can print unrelated diagnostics.
    const warnings = (text) => text.split('\n').filter((line) => Object.keys(files).some((name) => line.includes(name)));
    same([check.ok, warnings(check.err)], [true, []], 'systemd accepts the unit files');
    const warning = `${Service.TIMER_UNIT}:4: Unknown key`;
    same(warnings(`Failed to connect to system bus: No such file or directory\n${warning}\n`), [warning],
        'the system bus warning does not hide a unit warning');
}

// --- quarantine ---
const bad = `${scratch}/bad <b>file</b>`;
write(bad, 'virus');
sh('chmod 755 "$1"', bad);
await Quarantine.quarantine({ path: bad, virus: 'V' });
const [kept] = Quarantine.listQuarantine();
const stored = `${Scan.QUARANTINE_DIR}/${kept.id}.file`;
same([GLib.file_test(bad, GLib.FileTest.EXISTS), kept.path, sh('stat -c %a "$1" "$2"', stored, Scan.QUARANTINE_DIR).out], [false, bad, '400\n700\n'],
    'a quarantined file leaves its place and cannot run');
write(bad, 'newer');
const refused = await Quarantine.putBack(kept).then(() => '', (e) => e.message);
same([refused.startsWith('There is already'), read(bad)], [true, 'newer'], 'putting back never replaces a file');
GLib.unlink(bad);
await Quarantine.putBack(kept);
same([read(bad), sh('stat -c %a "$1"', bad).out, Quarantine.listQuarantine()], ['virus', '755\n', []], 'putting back restores the file and its mode');
sh('ln -s "$1" "$2"', bad, `${scratch}/link`);
same(await Quarantine.quarantine({ path: `${scratch}/link`, virus: 'V' }).then(() => 'moved', () => 'refused'), 'refused', 'a link is not moved');
sh('ln "$1" "$2"', bad, `${scratch}/second`);
same([await Quarantine.quarantine({ path: bad, virus: 'V' }).then(() => '', (e) => e.message.split(',')[0]), sh('stat -c %a "$1"', bad).out],
    ['This file has more than one name', '755\n'], 'a file with a second name keeps its place and mode');
GLib.unlink(`${scratch}/second`);
// The folder of a find turns into a link to a folder with a file of the same name.
write(`${scratch}/found/key`, 'virus');
write(`${scratch}/private/key`, 'precious');
const swapped = { path: `${scratch}/found/key`, virus: 'V', folder: Scan.folderOf(`${scratch}/found/key`), mount: Scan.mountOf(`${scratch}/found/key`) };
GLib.rename(`${scratch}/found`, `${scratch}/found.old`);
sh('ln -s "$1" "$2"', `${scratch}/private`, `${scratch}/found`);
same([(await Quarantine.quarantine(swapped).then(() => '', (e) => e.message)).split('.')[0], read(`${scratch}/private/key`), Quarantine.listQuarantine()],
    ['The folder has changed since the scan', 'precious', []], 'a link in place of the folder cannot move another file');
GLib.unlink(`${scratch}/found`);
GLib.rename(`${scratch}/found.old`, `${scratch}/found`);
await Quarantine.quarantine(swapped);
for (const item of Quarantine.listQuarantine()) Quarantine.deleteForGood(item);
same(GLib.file_test(swapped.path, GLib.FileTest.EXISTS), false, 'in the unchanged folder it moves');

// A report stays while the disk is away, and goes when only the folder is gone.
const lost = `${scratch}/lost/file`;
same([Scan.stillReported({ path: lost, mount: Scan.mountOf(lost) }), Scan.stillReported({ path: lost, mount: `${Scan.mountOf(lost)}2` }), Scan.stillReported({ path: bad })],
    [false, true, true], 'a deleted folder ends a report, and another disk in the same place does not');
same(Scan.mountOf(lost), Scan.mountOf(`${scratch}/lost/deeper/file`), 'the same disk has the same number');

// A cross-device move copies first. A read-only folder prevents the final unlink.
if (GLib.file_test('/dev/shm', GLib.FileTest.IS_DIR) && sh('test -w /dev/shm && test "$(id -u)" != 0').ok) {
    const dir = sh('mktemp -d /dev/shm/security-test-XXXXXX').out.trim();
    if (!dir) throw new Error('Cannot create a test folder');
    try {
        write(`${dir}/original`, 'virus');
        GLib.chmod(dir, 0o500);
        const moved = await Quarantine.quarantine({ path: `${dir}/original`, virus: 'V' }).then(() => true, () => false);
        same([moved, read(`${dir}/original`), sh('ls -A "$1"', Scan.QUARANTINE_DIR).out], [false, 'virus', ''],
            'a failed move leaves no copy in quarantine');
        GLib.chmod(dir, 0o700);
        await Quarantine.quarantine({ path: `${dir}/original`, virus: 'V' });
        await Quarantine.putBack(Quarantine.listQuarantine()[0]);
        same(read(`${dir}/original`), 'virus', 'a file can go back across file systems');
    } finally {
        GLib.chmod(dir, 0o700);
        GLib.unlink(`${dir}/original`);
        GLib.rmdir(dir);
    }
}
// A different file can take the old name before the move reports an error.
const local = Object.getPrototypeOf(Gio.File.new_for_path(bad));
const finishMove = local.move_finish;
try {
    local.move_finish = function (result) {
        finishMove.call(this, result);
        write(bad, 'new');
        throw new Error('Move failed');
    };
    const moved = await Quarantine.quarantine({ path: bad, virus: 'V' }).then(() => true, () => false);
    const [copy] = Quarantine.listQuarantine();
    same([moved, read(bad), copy && read(`${Scan.QUARANTINE_DIR}/${copy.id}.file`)], [false, 'new', 'virus'],
        'a replacement at the old name does not cost the original file or its note');
    Quarantine.deleteForGood(copy);
} finally {
    local.move_finish = finishMove;
}
const chmod = GLib.chmod;
try {
    GLib.chmod = (path, mode) => mode === 0o400 ? -1 : chmod(path, mode);
    same(await Quarantine.quarantine({ path: bad, virus: 'V' }).then(() => true, () => false), false,
        'quarantine reports a failure to remove execute permission');
    GLib.chmod = chmod;
    await Quarantine.quarantine({ path: bad, virus: 'V' });
    const [item] = Quarantine.listQuarantine();
    GLib.chmod = () => -1;
    same(await Quarantine.putBack(item).then(() => true, () => false), false, 'a failure to restore permissions is reported');
    same(Quarantine.listQuarantine(), [item], 'the saved mode stays available for a retry');
    GLib.chmod = chmod;
    await Quarantine.putBack(item);
} finally {
    GLib.chmod = chmod;
}

const oldDir = `${scratch}/old`;
const oldFile = `${oldDir}/sample`;
write(oldFile, 'original');
await Quarantine.quarantine({ path: oldFile, virus: 'V' });
const [saved] = Quarantine.listQuarantine();
const finishCopy = local.copy_finish;
try {
    local.copy_finish = function (result) {
        finishCopy.call(this, result);
        throw new Error('No space left');
    };
    const restored = await Quarantine.putBack(saved).then(() => true, () => false);
    same([restored, sh('ls -A "$1"', oldDir).out, Quarantine.listQuarantine()], [false, '', [saved]],
        'a failed restore leaves no partial file and keeps the note for a retry');
} finally {
    local.copy_finish = finishCopy;
}
sh('mv "$1" "$1.saved" && ln -s "$2" "$1"', oldDir, tree);
const redirected = await Quarantine.putBack(saved).then(() => true, () => false);
same([redirected, GLib.file_test(`${tree}/sample`, GLib.FileTest.EXISTS), Quarantine.listQuarantine()], [false, false, [saved]],
    'putting back refuses a link to a different folder');
GLib.unlink(oldDir);
GLib.rename(`${oldDir}.saved`, oldDir);
const plainChmod = GLib.chmod;
try {
    GLib.chmod = (...args) => { write(oldFile, 'saved meanwhile'); return plainChmod(...args); };
    const late = await Quarantine.putBack(saved).then(() => '', (e) => e.message);
    same([late.startsWith('There is already'), read(oldFile), sh('ls -A "$1"', oldDir).out, Quarantine.listQuarantine()],
        [true, 'saved meanwhile', 'sample\n', [saved]], 'a file saved during the restore is not replaced');
    GLib.unlink(oldFile);
    GLib.chmod = (path, mode) => {
        const changed = plainChmod(path, mode);
        GLib.unlink(path);
        return changed;
    };
    const gone = await Quarantine.putBack(saved).then(() => '', (e) => e.message);
    same([gone.includes('still in quarantine'), GLib.file_test(oldFile, GLib.FileTest.EXISTS), Quarantine.listQuarantine()],
        [true, false, [saved]], 'when another program takes the new file, the copy in quarantine stays');
    GLib.chmod = (...args) => { plainChmod(Scan.QUARANTINE_DIR, 0o500); return plainChmod(...args); };
    const stuck = await Quarantine.putBack(saved).then(() => '', (e) => e.message);
    same([stuck.startsWith('The file is back'), read(oldFile)], [GLib.get_user_name() !== 'root', 'original'],
        'a copy that stays in quarantine is mentioned');
} finally {
    GLib.chmod = plainChmod;
    GLib.chmod(Scan.QUARANTINE_DIR, 0o700);
    GLib.unlink(oldFile);
}
await Quarantine.putBack(saved);
same(read(oldFile), 'original', 'the restore can be retried in the original folder');

// --- USBGuard ---
const rule = 'block id 046d:c52b serial "" name "USB \\"Receiver\\" <b>\\x0a" hash "a=" with-interface { 03:01:01 03:01:02 } with-connect-type "hotplug"';
const keyboard = parseDevice(7, rule);
same([keyboard.allowed, keyboard.name, keyboard.usbId, keyboard.isInput, keyboard.isStorage], [false, 'USB "Receiver" <b>', '046d:c52b', true, false], 'a USBGuard device rule');
same(parseDevice(1, 'allow id 1d6b:0002 name "xHCI" via-port "usb1" with-interface 09:00:00').isPort, true, 'the ports of the computer');
same(parseDevice(4, 'allow id 1d6b:0002 name "Device" via-port "1-3" with-interface 09:00:00').isPort, false,
    'an external device with the root hub ID stays visible');
same(parseDevice(2, 'allow id 0781:5581 name "with-interface { 03:01:01 }" with-interface 08:06:50').isInput, false, 'a device name cannot fake its kind');
same(parseDevice(3, '').allowed, false, 'an empty rule is not allowed');
// Every step of the setup has to stop the rest when it fails.
write(`${scratch}/usb/usbguard`, '#!/bin/sh\nexit ${FAIL:-0}\n');
write(`${scratch}/usb/sudo`, '#!/bin/sh\nexec "$@"\n');
write(`${scratch}/usb/systemctl`, '#!/bin/sh\necho "$@" >> "$LOG"\n');
write(`${scratch}/usb/install`, '#!/bin/sh\ncat "$4" > "$LOG.rules"\necho "install" >> "$LOG"\n');
sh('chmod +x "$1"/*', `${scratch}/usb`);
write(`${scratch}/usb/devices/usb1/idVendor`, '1d6b');
write(`${scratch}/usb/devices/1-2/idVendor`, '1234');
const setup = (bridge, fail = 0) => {
    const command = setupCommand(bridge).replace('/sys/bus/usb/devices', `${scratch}/usb/devices`)
        .replace('/etc/usbguard', `${scratch}/usb`).replace('/tmp/usbguard.', `${scratch}/usb/tmp.`);
    same(sh('bash -n -c "$1"', command).ok, true, 'the USB setup command parses');
    return sh(`export PATH="$1/usb:$PATH" LOG="$1/usb-log" FAIL=${fail}\n${command}`, scratch);
};
for (const fail of [1, 0]) setup(true, fail);
const policy = (lines) => {
    write(`${scratch}/usb/usbguard`, `#!/bin/sh\ntest "$*" = "generate-policy -P" || exit 1\n${lines}\n`);
    GLib.chmod(`${scratch}/usb/usbguard`, 0o755);
};
policy('echo "allow id 1d6b:0002"');
same(setup(false).err.includes('Setup stopped'), true, 'a policy that missed the keyboard stops setup');
same(GLib.file_test(`${scratch}/usb-log`, GLib.FileTest.EXISTS), false, 'without all rules the setup command never starts USBGuard');
const deviceRule = String.raw`allow id 1234:5678 name "Keyboard parent-hash \"fake\" with-connect-type \"fake\"" hash "own="`;
policy(`printf "%s\\n" 'allow id 1d6b:0002' '${deviceRule} parent-hash "hub=" with-interface { 03:01:01 03:01:02 } with-connect-type "unknown"'`);
for (const bridge of [false, true]) {
    const units = bridge ? 'usbguard.service usbguard-dbus.service' : 'usbguard.service';
    same(setup(bridge).ok, true, 'setup asks for rules without port numbers');
    same(read(`${scratch}/usb-log.rules`), `allow id 1d6b:0002\n${deviceRule} with-interface { 03:01:01 03:01:02 }\n`,
        'the rule keeps the device hash and the quoted name but drops the hub and the kind of port');
    same(read(`${scratch}/usb-log`).trim().split('\n').slice(-4),
        ['install', 'unmask usbguard.service', `enable ${units}`, `restart ${units}`], 'setup writes the rules first and starts only installed units');
}

// --- snapper ---
const mounts = '30 1 0:25 /@ / rw shared:1 - btrfs /dev/a rw\n31 30 0:26 /@home /home rw shared:2 - btrfs /dev/a rw\n'
    + '32 31 8:1 / /home/a\\040b rw - ext4 /dev/b rw\n33 30 0:3 / /homework rw - tmpfs t rw\n';
same([Snap.fileSystemOf('/', mounts), Snap.fileSystemOf('/home/x', mounts), Snap.fileSystemOf('/home/a b', mounts).type, Snap.fileSystemOf('/x', '').type],
    [{ point: '/', type: 'btrfs', root: '/@', source: '/dev/a', path: '/' }, { point: '/home', type: 'btrfs', root: '/@home', source: '/dev/a', path: '/home/x' }, 'ext4', null], 'file systems from mountinfo');
same(Snap.fileSystemOf(`${scratch}/chosen/sub`, `${mounts}34 1 0:4 / ${tree} rw - ext4 /dev/c rw\n`).type, 'ext4',
    'a linked parent of the home folder uses the target mount');
same(Snap.fileSystemOf(`${scratch}/chosen/sub`, mounts).path, `${tree}/sub`, 'a linked home keeps its resolved path for Snapper');
same(['0', undefined].map((n) => Snap.parseConfig(['root', '/', n ? { NUMBER_LIMIT: n } : {}]).numberLimit), ['0', null],
    'a cleanup limit of zero differs from an absent limit');
const config = Snap.parseConfig(['root', '/', {
    ALLOW_USERS: 'anna', TIMELINE_CREATE: 'no', TIMELINE_CLEANUP: 'yes', NUMBER_CLEANUP: 'yes', NUMBER_LIMIT: '2-50', TIMELINE_LIMIT_DAILY: '7', TIMELINE_LIMIT_YEARLY: '0',
}]);
same([config.timeline, config.numberLimit, config.limits], [false, '2-50', [['daily', '7']]], 'a snapper configuration');
same(Snap.parseConfig(['root', '/M\\xc3\\xbcnchen', {}]).subvolume, '/München', 'Snapper sends escaped folder names');
const Mock = await import('./security-mocks.js');
const discover = async (test, files) => {
    const dir = `${scratch}/${test}`;
    Mock.snapshotFiles(dir, { ...Mock.SNAP_BIN, ...files });
    return Snap.discover(true, dir);
};
same((await discover('disabled-pac', { ...Mock.PAC_HOOKS, '/etc/snap-pac.ini': '[root]\nsnapshot = False' })).hook,
    null, 'snap-pac can be disabled for root');
same((await discover('masked-pac', { ...Mock.PAC_HOOKS, '/etc/pacman.d/hooks/05-snap-pac-pre.hook': '' })).hook,
    null, 'a local pacman hook overrides the packaged one');
const dnf = { '/etc/dnf/plugins/snapper.conf': '[main]\nenabled = 1\nsnapper_config = root' };
same((await discover('dnf4', dnf)).hook, 'DNF 4', 'the DNF 4 plugin');
same((await discover('disabled-dnf', { ...dnf, '/etc/dnf/dnf.conf': '[main]\nplugins=False' })).hook,
    null, 'disabled DNF plugins');
const actions = {
    '/etc/dnf/libdnf5-plugins/actions.conf': '[main]\nname = actions\nenabled = 1',
    '/etc/dnf/libdnf5-plugins/actions.d/snapshot.actions':
        'pre_transaction::::/usr/bin/sh -c echo\\ "tmp.pre=$(snapper\\ create\\ -t\\ pre)"\npost_transaction::::/usr/bin/snapper create -t post',
};
same((await discover('dnf5', actions)).hook, 'DNF 5', 'the DNF 5 actions example');
const [plugin, both] = Object.keys(actions);
const [first, second] = [/^pre.*$/m, /^post.*$/m].map((line) => actions[both].match(line)[0]);
same((await discover('dnf5-two', { [plugin]: actions[plugin], '/etc/dnf/libdnf5-plugins/actions.d/10.actions': first, '/etc/dnf/libdnf5-plugins/actions.d/90.actions': second })).hook,
    'DNF 5', 'the DNF 5 actions in two files');
same((await discover('disabled-actions', { ...actions, '/etc/dnf/libdnf5-plugins/actions.conf': '[main]\nenabled = 0' })).hook,
    null, 'disabled DNF 5 actions');
const apt = { '/etc/apt/apt.conf.d/80snapper': '  DPkg::Pre-Invoke { "snapper create -t pre"; };\nDPkg::Post-Invoke { "snapper create -t post"; };' };
same((await discover('debian', apt)).hook, 'APT', 'the Debian APT hooks');
same((await discover('disabled-apt', { ...apt, '/etc/default/snapper': 'DISABLE_APT_SNAPSHOT="yes"' })).hook,
    null, 'the Debian opt-out');
same((await discover('disabled-grub', { ...Mock.SUSE, '/etc/default/grub': 'SUSE_BTRFS_SNAPSHOT_BOOTING=false' })).suse,
    false, 'the GRUB script alone does not mean rollback is enabled');
same(Snap.timeshiftConfig('{"do_first_run":"true","btrfs_mode":"false"}'), null, 'no schedule inferred from first-run defaults');
same(Snap.timeshiftConfig('{"btrfs_mode":false,"schedule_weekly":"true","count_weekly":3,"schedule_daily":"false"}'),
    { mode: 'rsync', schedule: [['weekly', 3]] }, 'Timeshift booleans, strings and counts');
const rawSnapshots = new GLib.Variant('(a(uquxussa{ss}))', [[
    [0, 0, 0, -1, 0, 'current', '', {}],
    [5, 1, 0, 1797000500, 0, 'before', 'number', { important: 'yes' }],
    [12, 2, 5, 1797001200, 0, 'after', 'n\\x75mber', {}],
    [3, 0, 0, 1797000300, 0, 'timeline', 'timeline', {}],
    [9, 0, 0, 1797000900, 0, 'mid', 'number', {}],
]]);
same(Snap.unpackSnapshots(rawSnapshots, 2), {
    total: 4,
    newest: [
        { num: 12, type: 'after a change', date: 1797001200, description: 'after', cleanup: 'number' },
        { num: 9, type: 'single', date: 1797000900, description: 'mid', cleanup: 'number' },
    ],
}, 'snapshot unpacking skips snapshot 0 and keeps only the newest entries');

// GJS uses a whole processor core while a top-level await waits, so a scan must not.
const runner = read(GLib.filename_from_uri(import.meta.url)[0].replace(/tests\/[^/]*$/, 'tools/virus-scan.js'));
same(/^(?:await|\S.*[=(] *await)\b/m.test(runner), false, 'the scan waits in a main loop');

// One short reply per file must not keep its memory until the scan ends.
const memory = () => Number(/VmRSS:\s+(\d+)/.exec(read('/proc/self/status'))[1]) / 1024;
const replies = Gio.Subprocess.new(['python3', '-c',
    'import os, time\nfor i in range(40000):\n    os.write(1, b"/a/file: OK\\n")\n    time.sleep(0.00002)'],
Gio.SubprocessFlags.STDOUT_PIPE);
const before = memory();
let received = 0;
await Scan.readAll(replies.get_stdout_pipe(), (b) => { received += b.toArray().length; });
same(received, 40000 * 12, 'every reply arrives');
const grown = memory() - before;
same(grown < 60, true, `40000 replies grew the scan by ${Math.round(grown)} MB`);

GLib.spawn_sync(null, ['rm', '-rf', '--', scratch], null, GLib.SpawnFlags.SEARCH_PATH, null);
print(`security-model: ${count} checks passed`);
