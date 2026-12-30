// GJS checks for faults.js: breadcrumbs written in place must read back exactly,
// whatever was in the file before, and a failed load is tried again by a new bar.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/faults.test.gjs

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { crumbClear, crumbMark, crumbReadStale, FaultLedger, startWatchdog } from '../faults.js';

function assert(condition, message) {
    if (!condition) throw new Error(message);
}

// The breadcrumb lives in XDG_RUNTIME_DIR, where the live bar keeps its own. GLib
// reads that variable once per process, before this module runs, so the test runs
// itself again in a child whose environment points at a scratch directory.
const CHILD = 'WORKSPACE_FAULTS_TEST_CHILD';
if (!GLib.getenv(CHILD)) {
    const scratch = GLib.dir_make_tmp('workspace-faults-test-XXXXXX');
    const self = GLib.filename_from_uri(import.meta.url)[0];
    let env = GLib.get_environ();
    env = GLib.environ_setenv(env, 'XDG_RUNTIME_DIR', scratch, true);
    env = GLib.environ_setenv(env, 'XDG_STATE_HOME', scratch, true);
    env = GLib.environ_setenv(env, CHILD, '1', true);
    // No gvfs: it would try to mount itself in the scratch runtime dir.
    env = GLib.environ_setenv(env, 'GIO_USE_VFS', 'local', true);
    const [, out, err, status] = GLib.spawn_sync(null, [GLib.find_program_in_path('gjs') ?? 'gjs', '-m', self],
        env, GLib.SpawnFlags.DEFAULT, null);
    const text = (bytes) => new TextDecoder().decode(bytes).trim();
    if (text(out)) print(text(out));
    if (text(err)) printerr(text(err));
    try { GLib.rmdir(scratch); } catch (e) { /* the child cleans up */ }
    GLib.spawn_check_wait_status(status); // throws, failing the test, on a child failure
} else {
    runChild();
}

function runChild() {

const dir = GLib.getenv('XDG_RUNTIME_DIR');
if (GLib.get_user_runtime_dir() !== dir || GLib.get_user_state_dir() !== dir || !GLib.path_get_basename(dir).startsWith('workspace-faults-test-'))
    throw new Error('not running in the scratch runtime dir; refusing to touch the live breadcrumb');

const crumbDir = GLib.build_filenamev([dir, 'workspace']);
const crumbPath = GLib.build_filenamev([crumbDir, 'bar-current-ext']);
const read = () => {
    const [, bytes] = GLib.file_get_contents(crumbPath);
    return new TextDecoder().decode(bytes);
};

try {
    // A previous bar died inside a callback of an extension with a long uuid.
    GLib.mkdir_with_parents(crumbDir, 0o700);
    GLib.file_set_contents(crumbPath, 'a-rather-long-extension-name@example.org\tenable\n');
    const stale = crumbReadStale();
    assert(stale?.uuid === 'a-rather-long-extension-name@example.org', `stale uuid: ${JSON.stringify(stale)}`);
    assert(stale.phase === 'enable', `stale phase: ${stale.phase}`);
    // Consumed: the longer old record must not show through the cleared one.
    assert(read().trim() === '', `after consume: ${JSON.stringify(read())}`);
    assert(crumbReadStale() === null, 'a consumed breadcrumb attributes nothing');

    // A short record over the long one reads back as itself.
    const t = crumbMark('clock@workspace', 'cb');
    assert(read().trim() === 'clock@workspace\tcb', `marked: ${JSON.stringify(read())}`);
    crumbClear(t);
    assert(read().trim() === '', `cleared: ${JSON.stringify(read())}`);

    // Nested entries: the file names the most recent one still running.
    const outer = crumbMark('taskbar@workspace', 'cb');
    const inner = crumbMark('x@y', 'import');
    assert(read().trim() === 'x@y\timport', `nested: ${JSON.stringify(read())}`);
    crumbClear(outer);
    assert(read().trim() === 'x@y\timport', `outer cleared first: ${JSON.stringify(read())}`);
    crumbClear(inner);
    assert(read().trim() === '', `both cleared: ${JSON.stringify(read())}`);

    // Records keep going in place: the file keeps its inode. A failed in-place
    // write switches to replacing the file, which renames a new one over it.
    const inode = () => Gio.File.new_for_path(crumbPath)
        .query_info('unix::inode', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null)
        .get_attribute_uint64('unix::inode');
    const t4 = crumbMark('clock@workspace', 'cb');
    const ino = inode();
    crumbClear(t4);
    const t5 = crumbMark('media@workspace', 'cb');
    assert(read().trim() === 'media@workspace\tcb', `in place: ${JSON.stringify(read())}`);
    assert(inode() === ino, 'records stopped going in place after a write');
    crumbClear(t5);

    // Deleted while a record is up: the same record, written again, recreates it.
    const t6 = crumbMark('clock@workspace', 'cb');
    GLib.unlink(crumbPath);
    const t7 = crumbMark('clock@workspace', 'cb');
    assert(read().trim() === 'clock@workspace\tcb', `same record after delete: ${JSON.stringify(read())}`);
    crumbClear(t7);
    crumbClear(t6);

    // Someone deletes the file while the bar runs: the next record recreates it.
    GLib.unlink(crumbPath);
    const t2 = crumbMark('clock@workspace', 'cb');
    assert(read().trim() === 'clock@workspace\tcb', `recreated: ${JSON.stringify(read())}`);
    crumbClear(t2);
    // Replaced by another writer (a new inode): the next record follows the path.
    GLib.file_set_contents(crumbPath, 'stale\tcb\n');
    const t3 = crumbMark('media@workspace', 'cb');
    assert(read().trim() === 'media@workspace\tcb', `followed the new file: ${JSON.stringify(read())}`);
    crumbClear(t3);

    // A process that dies mid-callback leaves a record the next start can parse.
    crumbMark('pinned-dock@workspace', 'cb');
    const [uuid, phase] = read().trim().split('\t');
    assert(uuid === 'pinned-dock@workspace' && phase === 'cb', `crash record: ${JSON.stringify(read())}`);

    // A failed load during an update turns an extension off for this process only.
    const reason = "load failed: 'dash-model.js' doesn't provide an export named: 'dashGap'";
    new FaultLedger().softStrike('dash@workspace', 'callback held the bar 1013ms');
    new FaultLedger().requarantine('dash@workspace', reason);
    let next = new FaultLedger();
    assert(!next.isQuarantined('dash@workspace'), 'a new bar does not try a failed load again');
    // The reason stays, so the host turns it off again if that load fails too.
    assert(next.reason('dash@workspace') === reason, `reason: ${next.reason('dash@workspace')}`);
    // Crashes and slow callbacks stay off until the user turns them back on.
    for (let i = 0; i < 3; i++) next.hardStrike('crash@x', 'crashed the bar during enable');
    for (let i = 0; i < 12; i++) next.softStrike('slow@x', 'callback held the bar 900ms');
    next = new FaultLedger();
    assert(next.isQuarantined('crash@x') && next.isQuarantined('slow@x'), 'a new bar lifted a real quarantine');

    // The start has more time than a bar that runs, so the bar asks for less only later.
    const { DATAGRAM } = Gio.SocketType;
    const systemd = new Gio.Socket({ family: Gio.SocketFamily.UNIX, type: DATAGRAM, protocol: Gio.SocketProtocol.DEFAULT });
    systemd.init(null);
    const path = GLib.build_filenamev([dir, 'notify']);
    systemd.bind(Gio.UnixSocketAddress.new(path), true);
    GLib.setenv('NOTIFY_SOCKET', path, true);
    const told = () => {
        const all = [];
        while (systemd.condition_check(GLib.IOCondition.IN) & GLib.IOCondition.IN)
            all.push(new TextDecoder().decode(systemd.receive_bytes(100, 0, null).get_data()));
        return all.join(' ');
    };
    startWatchdog();
    assert(told() === 'WATCHDOG=1', 'systemd hears of the start');
    const loop = GLib.MainLoop.new(null, false);
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 4500, () => { loop.quit(); return GLib.SOURCE_REMOVE; });
    loop.run();
    const first = told();
    assert(first.startsWith('WATCHDOG_USEC=15000000 WATCHDOG=1'), `told: ${first}`);
    assert(first.split('USEC').length === 2, 'it asks once');
    systemd.close();
    GLib.unlink(path);
} finally {
    for (const name of ['faults.json', '']) {
        const file = Gio.File.new_for_path(GLib.build_filenamev([crumbDir, 'bar', name]));
        try { file.delete(null); } catch (e) { /* not created */ }
    }
    try { GLib.unlink(crumbPath); } catch (e) { /* not written */ }
    try { GLib.rmdir(crumbDir); } catch (e) { /* not created */ }
    GLib.rmdir(dir);
}

print('faults.test.gjs: all assertions passed');
}
