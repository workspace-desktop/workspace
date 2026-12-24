// The Mouse & touchpad page against a fake org.workspacedesktop.Core on a PRIVATE bus and a
// private headless display (gtk4-broadwayd): a hardware read that answers late must
// not undo a Reset, and a second Reset restarts the wait before the next read. Then
// the settings of one mouse: they leave those of the others alone.
// Run: dbus-run-session -- gjs -m desktop/workspace-settings/tests/mouse-reset.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77 (the automake skip code).

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_MOUSE_TEST_CHILD';
if (!GLib.getenv(CHILD)) {
    // GLib reads the XDG dirs once per process and GTK needs a display, so the test
    // runs itself again with a scratch config and its own broadway display.
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: mouse-reset.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('workspace-mouse-test-XXXXXX');
    let display = null;
    let server = null;
    // broadwayd replaces sockets in XDG_RUNTIME_DIR, so it gets one of its own.
    const runtime = `${scratch}/runtime`;
    GLib.mkdir_with_parents(runtime, 0o700);
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE });
    launcher.setenv('XDG_RUNTIME_DIR', runtime, true);
    for (let i = 0; i < 5 && !server; i++) {
        display = `:${40 + Math.floor(Math.random() * 400)}`;
        // --unixsocket replaces the HTTP listener, which otherwise binds port 8080+N.
        const s = launcher.spawnv([broadwayd, '--unixsocket', `${scratch}/http-${i}.sock`, display]);
        GLib.usleep(300 * 1000);
        while (GLib.MainContext.default().iteration(false)) { /* notice an exit */ }
        if (s.get_identifier() !== null) server = s;
        else s.wait(null);
    }
    if (!server) throw new Error('could not start gtk4-broadwayd');
    try {
        GLib.mkdir_with_parents(`${scratch}/workspace`, 0o700);
        GLib.file_set_contents(`${scratch}/workspace/config.json`,
            JSON.stringify({ bars: [], input: { touchpad: { naturalScroll: true } } }));
        let env = GLib.get_environ();
        for (const [k, v] of [
            [CHILD, '1'], ['XDG_CONFIG_HOME', scratch], ['XDG_STATE_HOME', scratch],
            ['XDG_RUNTIME_DIR', runtime], ['GIO_USE_VFS', 'local'],
            ['GTK_A11Y', 'none'], ['GDK_DEBUG', 'no-portals'],
            ['GDK_BACKEND', 'broadway'], ['BROADWAY_DISPLAY', display],
        ]) env = GLib.environ_setenv(env, k, v, true);
        for (const k of ['WAYLAND_DISPLAY', 'DISPLAY', 'WORKSPACE_CONFIG']) env = GLib.environ_unsetenv(env, k);
        const self = GLib.filename_from_uri(import.meta.url)[0];
        const [, out, err, status] = GLib.spawn_sync(null,
            [GLib.find_program_in_path('gjs') ?? 'gjs', '-m', self], env, GLib.SpawnFlags.DEFAULT, null);
        const text = (bytes) => new TextDecoder().decode(bytes).trim();
        if (text(out)) print(text(out));
        if (text(err)) printerr(text(err));
        GLib.spawn_check_wait_status(status);
    } finally {
        // Only the broadwayd this test started, by its own handle.
        server.force_exit();
        server.wait(null);
        Gio.Subprocess.new(['rm', '-rf', '--', scratch], Gio.SubprocessFlags.NONE).wait(null);
    }
} else {
    await runChild();
}

async function runChild() {
    const assert = (ok, message) => { if (!ok) throw new Error(message); };
    const now = () => GLib.get_monotonic_time() / 1000;
    const wait = (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        resolve();
        return GLib.SOURCE_REMOVE;
    }));
    const until = async (ok, what) => {
        for (let i = 0; i < 100 && !ok(); i++) await wait(20);
        assert(ok(), what);
    };
    assert(GLib.path_get_basename(GLib.get_user_config_dir()).startsWith('workspace-mouse-test-'),
        'not running in the scratch config dir; refusing to touch the real config');

    // The fake Core: the first read answers 900 ms late with the value from before
    // the reset (on), every later one at once with the value after it (off).
    const LATE_MS = 900;
    const reads = [];
    const held = []; // answers the test lets go by hand, once it has set holding
    let holding = false;
    let lastReload = 0;
    let devices = [];
    const state = (natural) => JSON.stringify({
        mouse: { present: true, naturalScroll: false, scrollSpeed: 1, buttons: {} },
        touchpad: { present: true, naturalScroll: natural, scrollSpeed: 1, buttons: {} },
        devices,
    });
    const core = Gio.DBusExportedObject.wrapJSObject(`<node><interface name="org.workspacedesktop.Core1">
      <method name="GetInputState"><arg type="s" direction="out"/></method><method name="ReloadInput"/>
      <signal name="InputDevicesChanged"/>
    </interface></node>`, {
        GetInputStateAsync(_params, invocation) {
            const first = reads.length === 0;
            reads.push(now());
            if (holding) {
                held.push(() => invocation.return_value(new GLib.Variant('(s)', [state(first)])));
                return;
            }
            GLib.timeout_add(GLib.PRIORITY_DEFAULT, first ? LATE_MS : 1, () => {
                invocation.return_value(new GLib.Variant('(s)', [state(first)]));
                return GLib.SOURCE_REMOVE;
            });
        },
        ReloadInput() { lastReload = now(); },
    });
    core.export(Gio.DBus.session, '/org/workspacedesktop/Core');
    await new Promise((resolve, reject) => Gio.DBus.session.own_name('org.workspacedesktop.Core',
        Gio.BusNameOwnerFlags.DO_NOT_QUEUE, resolve, () => reject(new Error('org.workspacedesktop.Core is taken (not a private bus?)'))));

    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();
    const { default: page } = await import('../pages/mouse.js');
    const teardowns = [];
    const win = new Gtk.Window();
    const openPage = () => win.set_child(page.build({
        getWindow: () => win, oops: (m) => { throw new Error(m); }, onTeardown: (fn) => teardowns.push(fn),
    }));
    openPage();
    win.present();

    const all = (w, f, out = []) => {
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
            if (f(c)) out.push(c);
            all(c, f, out);
        }
        return out;
    };
    // The touchpad's switch is the second "Natural scrolling" row.
    const natural = () => {
        let r = all(win, (c) => c instanceof Gtk.Label && c.get_label() === 'Natural scrolling')[1];
        while (!all(r, (c) => c instanceof Gtk.Switch).length) r = r.get_parent();
        return all(r, (c) => c instanceof Gtk.Switch)[0];
    };
    const reset = () => all(win, (c) => c instanceof Gtk.Button && c.get_label() === 'Reset')[0].emit('clicked');

    const opened = now();
    await wait(100);
    assert(natural().get_active(), 'the saved value shows while the first read is under way');
    reset();
    assert(!natural().is_sensitive(), 'the controls are disabled until the reset has finished');
    await wait(60);
    reset(); // within the wait of the first: the next read must count from here
    await until(() => reads.length === 2, 'the resets read the hardware once more');
    assert(reads[1] - lastReload >= 120, `the read came ${Math.round(reads[1] - lastReload)} ms after the last reset`);
    await until(() => natural().is_sensitive(), 'the controls come back after the reset');
    assert(reads.length === 2, `one read for the page and one for both resets (got ${reads.length})`);
    assert(!natural().get_active(), 'after the reset the switch shows the hardware: off');

    await wait(Math.max(0, LATE_MS + 300 - (now() - opened)));
    assert(!natural().get_active(), 'the late first answer must not bring back the old value');

    for (const fn of teardowns.splice(0)) fn();

    // A first answer that arrives during the reset must not enable the controls early.
    GLib.file_set_contents(GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'config.json']),
        JSON.stringify({ bars: [], input: { touchpad: { naturalScroll: true } } }));
    reads.length = 0;
    holding = true;
    openPage();
    await until(() => held.length === 1, 'the page reads the hardware when it opens');
    reset();
    held.shift()();
    await until(() => held.length === 1, 'the reset reads the hardware again');
    assert(!natural().is_sensitive(), 'the controls stay disabled until the reset has its own answer');
    held.shift()();
    await until(() => natural().is_sensitive(), 'the controls come back after the reset');
    assert(!natural().get_active(), 'and show the hardware: off');

    for (const fn of teardowns.splice(0)) fn();

    // One mouse with settings of its own.
    const configPath = GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'config.json']);
    const saved = () => JSON.parse(new TextDecoder().decode(GLib.file_get_contents(configPath)[1]));
    const labels = () => all(win, (c) => c instanceof Gtk.Label).map((l) => l.get_label());
    const rowOf = (title) => {
        let r = all(win, (c) => c instanceof Gtk.Label && c.get_label() === title && c.get_mapped())[0];
        while (!r.has_css_class('settings-row')) r = r.get_parent();
        return r;
    };
    const control = (title, type) => all(rowOf(title), (c) => c instanceof type)[0];
    const pick = (i) => control('Device', Gtk.DropDown).set_selected(i);
    const names = () => {
        const model = control('Device', Gtk.DropDown).get_model();
        return Array.from({ length: model.get_n_items() }, (_, i) => model.get_string(i));
    };
    const mouse = (id, name, more = {}) => ({
        kind: 'mouse', id, name, present: true, speed: 0, accel: true, naturalScroll: false,
        leftHanded: false, middleEmulation: false, scrollSpeed: 1, buttons: {}, ...more,
    });
    holding = false;
    devices = [mouse('1b1c:2b2a', 'Sabre'), mouse('3285:0f03', 'GM-420', { middleEmulation: null })];
    GLib.file_set_contents(configPath, JSON.stringify({
        bars: [], input: { mouse: { leftHanded: false, buttons: { back: 'overview', 276: 'close' } }, keyboard: { repeatRate: 40 } },
    }));
    openPage();
    await until(() => labels().includes('Device'), 'the page lists the devices');
    assert(names().join() === 'All mice and touchpads,Sabre,GM-420', `the list: ${names()}`);

    pick(1);
    assert(!labels().includes('Touchpad'), 'a mouse shows no touchpad settings');
    control('Left-handed', Gtk.Switch).set_active(true);
    assert(saved().inputDevices.mouse['1b1c:2b2a'].leftHanded === true, 'saved for this mouse');
    assert(saved().input.mouse.leftHanded === false, 'the other mice keep their setting');
    assert(labels().includes('1 setting of its own') && labels().includes('Own settings: Sabre'), 'the page says so');
    assert(control('Back button', Gtk.DropDown).get_selected() === 1, 'the button does what it does on all mice');
    control('Back button', Gtk.DropDown).set_selected(0);
    assert(saved().inputDevices.mouse['1b1c:2b2a'].buttons.back === 'none', 'Send to app is written down here');
    control('Side button', Gtk.DropDown).set_selected(2);
    control('Side button', Gtk.DropDown).set_selected(0);
    assert(!('side' in saved().inputDevices.mouse['1b1c:2b2a'].buttons), 'but not when all mice do that already');

    assert(control('Extra button', Gtk.DropDown).get_selected() === 7, 'a button given by its number');
    control('Extra button', Gtk.DropDown).set_selected(0);
    assert(saved().inputDevices.mouse['1b1c:2b2a'].buttons.extra === 'none', 'Send to app counts for it too');

    pick(2);
    assert(!control('Left-handed', Gtk.Switch).get_active(), 'another mouse has its own page');
    assert(!labels().includes('Middle-click emulation'), 'a setting that this mouse does not have');
    pick(0);
    assert(!control('Left-handed', Gtk.Switch).get_active() && labels().includes('Touchpad'), 'all mice');
    assert(labels().includes('4 settings customized, 2 of them for single devices'), 'the count');

    control('Extra button', Gtk.DropDown).set_selected(0);
    assert(Object.keys(saved().input.mouse.buttons).join() === 'back', 'and on all mice');

    // A new mouse shows up in the open page, and one that goes away leaves it.
    pick(1);
    devices = [...devices, mouse('260d:1019', 'PERIMICE-520')];
    core.emit_signal('InputDevicesChanged', null);
    await until(() => names().length === 4, 'the new mouse is in the list');
    assert(control('Device', Gtk.DropDown).get_selected() === 1, 'the choice stays');
    devices = devices.slice(1);
    core.emit_signal('InputDevicesChanged', null);
    await until(() => names().length === 3, 'the old one is gone');
    assert(control('Device', Gtk.DropDown).get_selected() === 0, 'back to all mice');
    devices = [mouse('1b1c:2b2a', 'Sabre'), ...devices];
    core.emit_signal('InputDevicesChanged', null);
    await until(() => names().length === 4, 'it is back');

    // A slider value that still waits to be saved survives a redraw.
    const speeds = () => Object.entries(saved().inputDevices.mouse).map(([id, own]) => `${id} ${own.scrollSpeed}`);
    pick(1);
    control('Scroll speed', Gtk.Scale).set_value(2);
    pick(2);
    assert(speeds().join() === '1b1c:2b2a 2', `another device picked: ${speeds()}`);
    pick(1);
    holding = true;
    core.emit_signal('InputDevicesChanged', null);
    await until(() => held.length === 1, 'the page reads the devices again');
    control('Scroll speed', Gtk.Scale).set_value(3);
    held.shift()();
    holding = false;
    await wait(300);
    assert(speeds().join() === '1b1c:2b2a 3', `the list of devices redrawn: ${speeds()}`);
    assert(control('Scroll speed', Gtk.Scale).get_value() === 3, 'and the slider shows it');

    assert(control('Left-handed', Gtk.Switch).get_active(), 'with the settings it had');
    reset();
    await until(() => labels().includes('No settings of its own'), 'its settings are gone');
    assert(!('inputDevices' in saved()) && saved().input.mouse.buttons.back === 'overview', 'and only those');
    control('Left-handed', Gtk.Switch).set_active(true);
    pick(0);
    reset();
    await until(() => labels().includes('All devices use hardware defaults'), 'the reset of all');
    assert(!('inputDevices' in saved()) && !('mouse' in saved().input), 'covers single devices');
    assert(saved().input.keyboard.repeatRate === 40, 'the keyboard is not part of it');

    for (const fn of teardowns) fn();
    print('mouse-reset.test.gjs: all assertions passed');
}
