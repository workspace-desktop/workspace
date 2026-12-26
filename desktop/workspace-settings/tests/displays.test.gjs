// The Displays page against a fake org.workspacedesktop.Outputs1 on a PRIVATE bus and a
// private headless display (gtk4-broadwayd), with a three-screen layout: picking
// another screen updates the rows in place, a click on the layout is not an edit,
// Join / Mirror rewrite the layout, a new size keeps the screens side by side, and
// Apply sends it with confirm.
// Run: dbus-run-session -- gjs -m desktop/workspace-settings/tests/displays.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77 (the automake skip code).

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_DISPLAYS_TEST_CHILD';
if (!GLib.getenv(CHILD)) {
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: displays.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('workspace-displays-test-XXXXXX');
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
        GLib.file_set_contents(`${scratch}/workspace/config.json`, JSON.stringify({ bars: [] }));
        let env = GLib.get_environ();
        for (const [k, v] of [
            [CHILD, '1'], ['XDG_CONFIG_HOME', scratch], ['XDG_STATE_HOME', scratch],
            ['XDG_RUNTIME_DIR', runtime], ['GIO_USE_VFS', 'local'],
            ['GTK_A11Y', 'none'], ['GDK_DEBUG', 'no-portals'],
            ['GDK_BACKEND', 'broadway'], ['BROADWAY_DISPLAY', display],
        ]) env = GLib.environ_setenv(env, k, v, true);
        for (const k of ['WAYLAND_DISPLAY', 'DISPLAY', 'WORKSPACE_CONFIG', 'LD_PRELOAD'])
            env = GLib.environ_unsetenv(env, k);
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
    const wait = (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        resolve();
        return GLib.SOURCE_REMOVE;
    }));
    const until = async (ok, what) => {
        for (let i = 0; i < 150 && !ok(); i++) await wait(20);
        assert(ok(), what);
    };
    assert(GLib.path_get_basename(GLib.get_user_config_dir()).startsWith('workspace-displays-test-'),
        'not running in the scratch config dir; refusing to touch the real config');

    // --- the pure layout helpers ---
    const lib = await import('../pages/displays.js');
    const fhd = [{ width: 1920, height: 1080, refresh_mhz: 60000, preferred: true },
        { width: 1920, height: 1080, refresh_mhz: 50000, preferred: false },
        { width: 1280, height: 720, refresh_mhz: 60000, preferred: false }];
    const out = (name, x, y, extra = {}) => ({
        name, make: 'GSM', model: name, serial: '', x, y, width: 1920, height: 1080,
        current_mode: { width: 1920, height: 1080, refresh_mhz: 60000 }, modes: fhd,
        orientation: 'normal', enabled: true, mirror_of: null, primary: false,
        mm_width: 477, mm_height: 268, scale: 1.0, ...extra,
    });
    // The user's three screens: a portrait one on the left, one rotated 180 on top,
    // the 1440p primary below it.
    const STATE = {
        backend: 'drm',
        outputs: [
            out('DP-1', 0, 800, { orientation: '90', width: 1080, height: 1920 }),
            out('DP-2', 1080, 0, { orientation: '180' }),
            out('DP-3', 1080, 1080, {
                width: 2560, height: 1440, primary: true,
                current_mode: { width: 2560, height: 1440, refresh_mhz: 119998 },
                modes: [{ width: 2560, height: 1440, refresh_mhz: 119998, preferred: false },
                    { width: 2560, height: 1440, refresh_mhz: 59951, preferred: true }, ...fhd],
            }),
        ],
    };
    {
        const w = lib.toWorking(STATE);
        assert(lib.logicalSize(w[0]).w === 1080 && lib.logicalSize(w[0]).h === 1920, 'a portrait screen is tall');
        assert(!lib.isMirrorMode(w), 'the three-screen layout is Join');
        assert(lib.mirrorAll(w) && w.filter((o) => o.mirror_of === 'DP-3').length === 2, 'Mirror copies the primary');
        assert(lib.isMirrorMode(w), 'and reads back as Mirror');
        lib.joinAll(w);
        assert(w.every((o) => !o.mirror_of) && w[1].x === 1080 && w[2].x === 3000, 'Join puts the screens in one row');
        assert(!lib.mirrorAll([w[0]]), 'one screen cannot mirror');
        // A screen that is off and copied DP-2 must not come back as the copy of a copy.
        const off = lib.toWorking(STATE);
        Object.assign(off[0], { mirror_of: 'DP-2', enabled: false });
        lib.mirrorAll(off);
        assert(off[0].mirror_of === null && off[1].mirror_of === 'DP-3', 'a screen that is off keeps no source');
        // Dropped inside a larger screen, it ends beside it.
        const inside = lib.toWorking({ outputs: [out('A', 0, 0, { width: 2560, height: 1440, modes: [{ width: 2560, height: 1440, refresh_mhz: 60000 }], current_mode: { width: 2560, height: 1440, refresh_mhz: 60000 } }), out('B', 200, 200)] });
        lib.snapAndResolve(inside, inside[1]);
        assert(inside[1].y === 1440 && inside[0].y === 0, `below the larger one, not over it: ${inside[1].x},${inside[1].y}`);
        // Every change leaves the screens side by side: a gap would stop the pointer, and
        // the Core refuses an overlap.
        const places = (outputs, change) => {
            const w = lib.toWorking({ outputs });
            change(w);
            return w.filter((o) => o.enabled).map((o) => `${o.x},${o.y}`).join(' ');
        };
        const resize = (i, values) => (w) => {
            const old = lib.logicalSize(w[i]);
            Object.assign(w[i], values);
            lib.followSize(w, w[i], old);
        };
        const without = (i) => (w) => { w[i].enabled = false; lib.settle(w); };
        const row = [out('A', 0, 0), out('B', 1920, 0), out('C', 3840, 0)];
        const below = [out('A', 0, 0), out('B', 1920, 0), out('L', 960, 1080)];
        for (const [what, outputs, change, want] of [
            ['a smaller screen on top', STATE.outputs, resize(1, { scale: 1.5 }), '0,800 1080,0 1080,720'],
            ['a smaller screen on the left', STATE.outputs, resize(0, { scale: 1.25 }), '0,800 864,0 864,1080'],
            ['a turned screen', STATE.outputs, resize(0, { orientation: 'normal' }), '0,800 1920,0 1920,1080'],
            ['a larger screen', [out('A', 0, 0, { scale: 1.5 }), out('B', 1280, 0)], resize(0, { scale: 1 }), '0,0 1920,0'],
            ['a size with a fraction', row, resize(0, { scale: 1.75 }), '0,0 1098,0 3018,0'],
            ['one below two, where only one got smaller', below, resize(0, { scale: 1.5 }), '0,0 1280,0 960,1080'],
            ['a size that is not used', row, (w) => { w[1].mirror_of = 'A'; resize(1, { scale: 2 })(w); }, '0,0 1920,0 3840,0'],
            ['the middle one is off', row, without(1), '0,0 1920,0'],
            ['the middle one is on again', row, (w) => { without(1)(w); w[1].enabled = true; lib.joinIn(w, w[1]); }, '0,0 3840,0 1920,0'],
            ['the last one is on again', row, (w) => { without(2)(w); w[2].enabled = true; lib.joinIn(w, w[2]); }, '0,0 1920,0 3840,0'],
            ['no copy any more', [row[0], out('B', 0, 0)], (w) => lib.joinIn(w, w[1]), '0,0 1920,0'],
            ['dropped far away', [row[0], out('B', 5000, 300)], (w) => lib.snapAndResolve(w, w[1]), '0,0 1920,300'],
            ['the middle one is dropped at the end', row, (w) => { w[1].x = 5800; lib.snapAndResolve(w, w[1]); }, '0,0 3840,0 1920,0'],
            ['only at a corner', [row[0], out('B', 1920, 1070)], (w) => lib.settle(w), '0,0 1920,1016'],
        ]) {
            const got = places(outputs, change);
            assert(got === want, `${what}: ${got}, not ${want}`);
        }
        assert(lib.scalesFor({ scale: 1.3 }).includes(1.3), 'a hand-edited scale shows as itself');
        assert(lib.ratesFor(w[2])[0].refresh_mhz === 119998, 'the fastest rate comes first');
        const near = [{ refresh_mhz: 60000 }, { refresh_mhz: 59940 }];
        assert(lib.rateIndex(near, { refresh_mhz: 59940 }) === 1, '59.94 Hz shows as itself next to 60 Hz');
        assert(lib.rateIndex(near, { refresh_mhz: 59990 }) === 0, 'a rate a little off shows the nearest');
        assert(lib.rateIndex(near, { refresh_mhz: 75000 }) === -1, 'a rate far off matches nothing');
    }

    // --- the fake Core ---
    const applied = [];
    const answers = []; // what the Core says next, instead of ok
    const called = [];
    const answer = (name) => {
        called.push(name);
        return answers.shift() ?? 'ok';
    };
    const core = Gio.DBusExportedObject.wrapJSObject(`<node><interface name="org.workspacedesktop.Outputs1">
      <method name="GetState"><arg type="s" direction="out"/></method>
      <method name="Apply"><arg type="s" direction="in"/><arg type="s" direction="out"/></method>
      <method name="Confirm"><arg type="s" direction="out"/></method>
      <method name="Revert"><arg type="s" direction="out"/></method>
      <signal name="Changed"/>
    </interface></node>`, {
        GetState() { return JSON.stringify(STATE); },
        Apply(json) { applied.push(JSON.parse(json)); return answers.shift() ?? 'ok'; },
        Confirm() { return answer('Confirm'); },
        Revert() { return answer('Revert'); },
    });
    core.export(Gio.DBus.session, '/org/workspacedesktop/Outputs');
    await new Promise((resolve, reject) => Gio.DBus.session.own_name('org.workspacedesktop.Core',
        Gio.BusNameOwnerFlags.DO_NOT_QUEUE, resolve, () => reject(new Error('org.workspacedesktop.Core is taken (not a private bus?)'))));

    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();
    const teardowns = [];
    const problems = [];
    const win = new Gtk.Window({ default_width: 760, default_height: 900 });
    const pageWidget = lib.default.build({
        getWindow: () => win, oops: (m) => problems.push(m), onTeardown: (fn) => teardowns.push(fn),
    });
    win.set_child(pageWidget);
    win.present();
    const d = pageWidget._displays;
    await until(() => d.working() !== null && d.screenRows().size === 3, 'the page loads the three screens');

    const all = (w, f, found = []) => {
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
            if (f(c)) found.push(c);
            all(c, f, found);
        }
        return found;
    };
    const switches = () => all(pageWidget, (c) => c instanceof Gtk.Switch);
    const dropDowns = () => all(pageWidget, (c) => c instanceof Gtk.DropDown);

    assert(d.detailTitle.get_label().includes('DP-1'), 'the first screen is selected at first');
    assert(!d.identifyRow.get_visible(), 'no Identify without gtk4-layer-shell');
    assert(d.modeControl.buttons[0].get_active(), 'Join is the current mode');
    const before = [...switches(), ...dropDowns()];
    const rows = [...d.screenRows().values()].map((r) => r.btn);

    // Pick screen 3 from the list.
    d.screenRows().get('DP-3').btn.emit('clicked');
    await wait(50);
    const after = [...switches(), ...dropDowns()];
    assert(after.length === before.length && after.every((w, i) => w === before[i]),
        'picking another screen keeps every switch and drop-down');
    assert([...d.screenRows().values()].every((r, i) => r.btn === rows[i]), 'and every list row');
    assert(d.detailTitle.get_label().startsWith('3.'), 'the detail card shows screen 3');
    assert(d.resolution.get_model().get_string(0) === '2560 × 1440', 'with its own resolutions');
    assert(d.screenRows().get('DP-3').btn.has_css_class('selected'), 'its list row is marked');
    assert(!d.screenRows().get('DP-1').btn.has_css_class('selected'), 'and the old one is not');
    assert(d.primarySwitch.get_active() && !d.primarySwitch.is_sensitive(),
        'the primary screen cannot switch primary off');
    assert(!d.isDirty(), 'picking a screen is not an edit');

    // A click on a tile selects it and changes nothing else.
    d.dragTile('DP-2', 0, 0);
    await wait(20);
    assert(d.detailTitle.get_label().startsWith('2.'), 'a click on tile 2 selects screen 2');
    assert(!d.isDirty() && !d.applySensitive(), 'a click on the layout is not an edit');
    assert(d.working()[1].x === 1080 && d.working()[1].y === 0, 'and leaves the screen where it was');
    // A real drag is an edit, and the layout stays in one piece at the origin.
    d.dragTile('DP-2', 400, 0);
    assert(d.isDirty() && d.applySensitive(), 'a drag is an edit');
    assert(Math.min(...d.working().map((o) => o.x)) === 0 && Math.min(...d.working().map((o) => o.y)) === 0,
        'the layout starts at the origin after a drag');

    // Mirror, then Join.
    d.modeControl.buttons[1].set_active(true);
    assert(d.working().filter((o) => o.mirror_of === 'DP-3').length === 2, 'Mirror copies the primary');
    assert(d.isDirty(), 'Mirror is an edit');
    d.modeControl.buttons[0].set_active(true);
    assert(d.working().every((o) => !o.mirror_of), 'Join clears every mirror');

    // Move the primary to screen 1.
    d.select('DP-1');
    await wait(20);
    assert(!d.primarySwitch.get_active() && d.primarySwitch.is_sensitive(), 'screen 1 can become primary');
    d.primarySwitch.set_active(true);
    assert(d.working().filter((o) => o.primary).map((o) => o.name).join() === 'DP-1', 'one primary: screen 1');

    // A new scale moves the screens beside it.
    d.modeControl.buttons[1].set_active(true);
    d.modeControl.buttons[0].set_active(true);
    d.scale.widget.set_selected(d.scale.scales.indexOf(1.5));
    assert(d.working().map((o) => o.x).join() === '0,720,2640', `the row closes up: ${d.working().map((o) => o.x)}`);

    // The Core says no: the page shows why, and there is nothing to keep.
    answers.push('error: no such mode');
    d.apply();
    await until(() => problems.length === 1, 'a refused Apply is told');
    assert(problems[0] === 'no such mode' && !d.question() && d.isDirty(), 'the edits stay');

    // Apply sends the layout with confirm, and a window asks to keep it.
    d.apply();
    await until(() => applied.length === 2 && d.question(), 'Apply reaches the Core and asks to keep');
    applied.shift();
    assert(applied[0].confirm === true, 'Apply asks the Core for its revert watchdog');
    assert(applied[0].outputs.filter((o) => o.primary).map((o) => o.name).join() === 'DP-1', 'Apply sends the new primary');
    assert(applied[0].outputs.every((o) => Array.isArray(o.position) && o.mode), 'every screen has a position and a mode');
    assert(applied[0].outputs.map((o) => o.position[0]).join() === '0,720,2640', 'and the new places');
    assert(/^The old ones come back in (30|29) seconds\.$/.test(d.question()._text.label), 'the time left');

    // A screen is unplugged while the question shows. The page follows after the answer.
    STATE.outputs.pop();
    core.emit_signal('Changed', null);
    await wait(100);
    assert(d.question() && d.screenRows().size === 3, 'the question stays');
    answers.push('error: no connection');
    d.question()._buttons[1].emit('clicked');
    await until(() => problems.length === 2, 'an answer that did not arrive is told');
    assert(d.question(), 'and the question stays for another try');
    d.question()._buttons[1].emit('clicked');
    await until(() => !d.question() && d.screenRows().size === 2, 'Keep shows the screens there are now');
    assert(called.join() === 'Confirm,Confirm', 'Keep confirms');

    // Go back asks the Core for the old arrangement.
    d.dragTile('DP-2', 400, 0);
    d.apply();
    await until(() => d.question(), 'the next question');
    d.question()._buttons[0].emit('clicked');
    await until(() => !d.question() && !d.isDirty(), 'Go back shows the old arrangement');
    assert(called.at(-1) === 'Revert', 'Go back reverts');

    // Closing the question goes back too. It stays until the Core has done so.
    d.dragTile('DP-2', 400, 0);
    d.apply();
    await until(() => d.question(), 'one more question');
    answers.push('error: no connection');
    d.question().close();
    await until(() => problems.length === 3, 'an answer that did not arrive is told again');
    assert(d.question(), 'and the closed question is still there');
    d.question().close();
    await until(() => !d.question() && !d.isDirty(), 'closing it shows the old arrangement');
    assert(called.slice(2).join() === 'Revert,Revert,Revert', 'closing it reverts');

    // Closing Settings takes the question along. The Core goes back by itself.
    d.dragTile('DP-2', 400, 0);
    d.apply();
    await until(() => d.question(), 'the last question');

    for (const fn of teardowns) fn();
    assert(!d.question() && called.length === 5, 'no answer from a closed page');
    win.destroy();
    print('displays.test.gjs: all assertions passed');
}
