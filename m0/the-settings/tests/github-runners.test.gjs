// Run with a private bus and PID namespace, like github-runners.test.py.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { observe, act, confirmation, request } from '../lib/github-runners.js';
import { unitPath } from '../lib/security/units.js';

const read = file => new TextDecoder().decode(GLib.file_get_contents(file)[1]);
if (read('/proc/1/comm').trim() === 'systemd' || !GLib.getenv('DBUS_SESSION_BUS_ADDRESS'))
    throw new Error('Run this test in a fresh PID namespace with a private bus.');
const home = GLib.dir_make_tmp('workspace-runner-test-XXXXXX');
const folder = home + '/runner';
const write = (file, contents) => GLib.file_set_contents(file, contents);
const sleep = n => new Promise(resolve => GLib.timeout_add(0, n, () => { resolve(); return false; }));
async function until(test) {
    for (let i = 0; i < 100; i++) {
        if (test()) return;
        await sleep(30);
    }
    throw new Error('Timeout waiting for ' + test);
}
for (const name of ['HOME', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME']) GLib.setenv(name, home, true);
GLib.setenv('PATH', home + ':/usr/bin:/bin', true);
GLib.mkdir_with_parents(folder + '/_diag', 0o700);
GLib.mkdir_with_parents(folder + '/bin', 0o700);
write(folder + '/config.sh', '#!/bin/sh\nexit 0');
write(folder + '/.runner', JSON.stringify({ agentName: 'desktop', gitHubUrl: 'https://github.com/group/test' }));
function executable(path, text) {
    write(path, text);
    GLib.spawn_sync(null, ['/usr/bin/chmod', '700', path], null, 0, null);
}
executable(home + '/systemctl', '#!/bin/sh\nexit 0');
const bus = Gio.DBus.session;
let subscribed = false, current, error;
const manager = Gio.DBusExportedObject.wrapJSObject(
    '<node><interface name="org.freedesktop.systemd1.Manager"><method name="Subscribe"/></interface></node>',
    { Subscribe() { subscribed = true; } });
manager.export(bus, '/org/freedesktop/systemd1');
const name = Gio.bus_own_name_on_connection(bus, 'org.freedesktop.systemd1', 0, null, null);
const observer = observe(rows => { current = rows[0]; }, e => { error = e; printerr(e); });
const processes = [];
function fake(kind) {
    const binary = folder + '/bin/Runner.' + kind;
    GLib.spawn_sync(null, ['/usr/bin/cp', '/usr/bin/python3', binary], null, 0, null);
    write(folder + '/run', 'import time; time.sleep(20)');
    const launch = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDERR_SILENCE });
    launch.set_cwd(folder);
    const child = launch.spawnv([binary, 'run']);
    processes.push(child);
    return child;
}
try {
    await until(() => subscribed && current?.state === 'Off');
    if (!confirmation([current], 'start')) throw new Error('Missing trust prompt');
    const listener = fake('Listener');
    // No log write. The systemd signal alone must refresh the bar.
    bus.emit_signal(null, unitPath('workspace-runner-' + current.id + '.service'),
        'org.freedesktop.DBus.Properties', 'PropertiesChanged',
        new GLib.Variant('(sa{sv}as)', ['org.freedesktop.systemd1.Unit', {}, []]));
    await until(() => current.listener && current.state === 'Connecting to GitHub');
    write(folder + '/_diag/Runner_test.log', 'Listening for Jobs');
    await until(() => current.state === 'Waiting for work');
    const worker = fake('Worker');
    write(folder + '/_diag/Worker_test.log', 'start');
    write(folder + '/_diag/Runner_test.log', 'Listening for Jobs\nRunning job: fake');
    await until(() => current.job === 'fake');
    if (!confirmation([current], 'stop')?.choices.some(c => c[1] === 'after'))
        throw new Error('Missing stop confirmation');
    worker.force_exit();
    await until(() => !current.worker && current.state === 'Waiting for work');
    await act([current], 'stop');
    await until(() => !listener.get_identifier() && !current.on);
    const review = await request({ action: 'review', text: './config.sh --url https://github.com/group/test --token SAMPLE' });
    if (JSON.stringify(review).includes('SAMPLE')) throw new Error('Token in review');
    if (error) throw new Error(error);
    print('PASS: systemd signal, log notification, worker exit, stop, redacted review');
} finally {
    observer.close();
    for (const p of processes) if (p.get_identifier()) p.force_exit();
    Gio.bus_unown_name(name);
    manager.unexport();
}
