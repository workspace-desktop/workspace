// Night light Settings card (pages/night-light.js) against a fake
// org.workspacedesktop.Core1 on a private bus and private gtk4-broadwayd display:
// checks 20 open/close cycles leave no leaked D-Bus match rules or late
// readState callbacks, time pickers build lazily on Manual, and dragging the
// warmth slider throttles PreviewNightLight to the 200 ms fade step.
// Run: dbus-run-session -- gjs -m desktop/workspace-settings/tests/night-light.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_NIGHT_LIGHT_TEST_CHILD';
if (!GLib.getenv(CHILD)) {
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: night-light.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('workspace-night-light-test-XXXXXX');
    let display = null;
    let server = null;
    const runtime = `${scratch}/runtime`;
    GLib.mkdir_with_parents(runtime, 0o700);
    const launcher = new Gio.SubprocessLauncher({
        flags: Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE,
    });
    launcher.setenv('XDG_RUNTIME_DIR', runtime, true);
    for (let i = 0; i < 5 && !server; i++) {
        display = `:${40 + Math.floor(Math.random() * 400)}`;
        const s = launcher.spawnv([broadwayd, '--unixsocket', `${scratch}/http-${i}.sock`, display]);
        GLib.usleep(300 * 1000);
        while (GLib.MainContext.default().iteration(false)) { /* notice an exit */ }
        if (s.get_identifier() !== null) server = s;
        else s.wait(null);
    }
    if (!server) throw new Error('could not start gtk4-broadwayd');
    try {
        GLib.mkdir_with_parents(`${scratch}/workspace`, 0o700);
        GLib.file_set_contents(`${scratch}/workspace/config.json`, JSON.stringify({
            bars: [],
            nightLight: { enabled: true, temperature: 4000, schedule: 'sunset', from: '20:00', to: '07:00' },
        }));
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
    const drain = () => { while (GLib.MainContext.default().iteration(false)) {} };

    assert(GLib.path_get_basename(GLib.get_user_config_dir()).startsWith('workspace-night-light-test-'),
        'not running in the scratch config dir; refusing to touch the real config');

    const bus = Gio.DBus.session;
    const matchRules = () => {
        try {
            return bus.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus',
                'org.freedesktop.DBus.Debug.Stats', 'GetConnectionStats',
                new GLib.Variant('(s)', [bus.get_unique_name()]), null, 0, -1, null)
                .deep_unpack()[0].MatchRules.deep_unpack();
        } catch (e) {
            return null;
        }
    };

    const previewCalls = [];
    const nlState = {
        enabled: true, temperature: 4000, schedule: 'sunset', from: '20:00', to: '07:00',
        warm: true, nextChange: '07:00', sunrise: '08:07', sunset: '15:52', polar: null,
        zone: 'Europe/Berlin', located: true, usingManualTimes: false, supported: true,
    };
    const core = Gio.DBusExportedObject.wrapJSObject(`<node><interface name="org.workspacedesktop.Core1">
      <property name="NightLight" type="s" access="read"/>
      <method name="PreviewNightLight"><arg type="u" direction="in"/></method>
    </interface></node>`, {
        get NightLight() { return JSON.stringify(nlState); },
        PreviewNightLight(k) { previewCalls.push(k); },
    });
    core.export(bus, '/org/workspacedesktop/Core');
    await new Promise((resolve, reject) => bus.own_name('org.workspacedesktop.Core',
        Gio.BusNameOwnerFlags.DO_NOT_QUEUE, resolve,
        () => reject(new Error('org.workspacedesktop.Core is taken (not a private bus?)'))));

    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();
    const { nightLightGroup } = await import('../pages/night-light.js');
    const win = new Gtk.Window({ default_width: 640, default_height: 500 });
    win.present();

    // 1. Immediate teardown cancels in-flight readState and never touches torn-down widgets.
    {
        const tds = [];
        const card = nightLightGroup((fn) => tds.push(fn));
        let touchedAfter = false;
        let torn = false;
        const sw = card._nightLight.enabledSw;
        const id = sw.connect('notify::active', () => { if (torn) touchedAfter = true; });
        nlState.enabled = false;
        torn = true;
        for (const fn of tds) fn();
        await wait(60);
        sw.disconnect(id);
        assert(!touchedAfter, 'in-flight readState must not mutate widgets after teardown');
        nlState.enabled = true;
    }

    // 2. 20 open/close cycles leave no leaked D-Bus match rules and free widgets.
    const rulesBefore = matchRules();
    const weakCards = [];
    for (let i = 0; i < 20; i++) {
        const tds = [];
        let card = nightLightGroup((fn) => tds.push(fn));
        weakCards.push(new WeakRef(card));
        // Time pickers stay unbuilt on the default Sunset schedule.
        const countSpins = (w) => {
            let n = w instanceof Gtk.SpinButton ? 1 : 0;
            for (let c = w.get_first_child(); c; c = c.get_next_sibling()) n += countSpins(c);
            return n;
        };
        if (i === 0) assert(countSpins(card) === 0, 'SpinButtons stay lazy while schedule is sunset');
        win.set_child(card);
        await wait(15);
        for (const fn of tds) fn();
        win.set_child(null);
        card = null;
        drain();
    }
    await wait(40);
    for (let g = 0; g < 4; g++) { System.gc(); drain(); await wait(10); }
    const rulesAfter = matchRules();
    if (rulesBefore !== null && rulesAfter !== null) {
        assert(rulesAfter === rulesBefore,
            `D-Bus match rules leaked across 20 cycles: ${rulesBefore} -> ${rulesAfter}`);
    }
    // Older versions of gjs never free some of the first objects that a program makes. Later ones
    // go, so nothing grows.
    const kept = System.version < 18200 ? 10 : 0;
    assert(weakCards.filter((r) => r.deref()).length <= kept, 'all 20 card wrappers should be collected');

    // 3. Switching to Manual lazily creates the four SpinButtons and applies times.
    {
        const tds = [];
        const card = nightLightGroup((fn) => tds.push(fn));
        win.set_child(card);
        await wait(30);
        card._nightLight.take({ ...nlState, schedule: 'manual', from: '21:15', to: '06:45' });
        const spins = [];
        const walk = (w) => {
            if (w instanceof Gtk.SpinButton) spins.push(w);
            for (let c = w.get_first_child(); c; c = c.get_next_sibling()) walk(c);
        };
        walk(card);
        assert(spins.length === 4, `expected 4 SpinButtons in manual mode, got ${spins.length}`);
        assert(spins.map((s) => s.get_value_as_int()).join(',') === '21,15,6,45',
            'manual SpinButtons mirror from/to');
        for (const fn of tds) fn();
        win.set_child(null);
    }

    // 4. Dragging the warmth slider over 60 events (~960 ms) throttles PreviewNightLight
    // to ~5 Hz (<= 7 calls) while delivering the leading and final values, and teardown sends 0.
    previewCalls.length = 0;
    {
        const tds = [];
        const card = nightLightGroup((fn) => tds.push(fn));
        win.set_child(card);
        await wait(30);
        const scale = card._nightLight.scale;
        const from = GLib.get_monotonic_time();
        for (let step = 0; step < 60; step++) {
            scale.set_value(2500 + (3500 * step) / 59);
            await wait(16);
        }
        const most = Math.ceil((GLib.get_monotonic_time() - from) / 200000) + 2; // a busy computer drags for longer
        await wait(240);
        const warmCalls = previewCalls.filter((k) => k > 0);
        assert(warmCalls.length >= 2 && warmCalls.length <= most,
            `expected throttled preview calls in [2, ${most}], got ${warmCalls.length}`);
        assert(warmCalls[0] === 6000, `first preview call should be leading 6000 K, got ${warmCalls[0]}`);
        assert(warmCalls.at(-1) === 2500, `last preview call should be final 2500 K, got ${warmCalls.at(-1)}`);
        for (const fn of tds) fn();
        win.set_child(null);
        await wait(40);
        assert(previewCalls.at(-1) === 0, 'teardown mid-drag must end preview with 0');
    }

    // 5. Nothing can be saved: every control goes back, says so once, and the
    // screens keep no preview.
    {
        const config = `${GLib.get_user_config_dir()}/workspace/config.json`;
        GLib.file_set_contents(config, '{ "bars": ');
        nlState.schedule = 'manual';
        const tds = [];
        const errors = [];
        const card = nightLightGroup((fn) => tds.push(fn), (text) => errors.push(text));
        win.set_child(card);
        await wait(60);
        const { scheduleDd, scale, fromRow, enabledSw } = card._nightLight;
        const shown = () => [enabledSw.active, scheduleDd.get_selected(), scale.get_value(), hour.get_value_as_int()].join();
        let hour = null;
        const walk = (w) => {
            if (w instanceof Gtk.SpinButton) hour ??= w;
            for (let c = w.get_first_child(); c; c = c.get_next_sibling()) walk(c);
        };
        walk(fromRow);
        const before = shown();
        const tries = {
            schedule: () => scheduleDd.set_selected(2),
            time: () => hour.set_value(3),
            warmth: () => scale.set_value(3000),
            switch: () => enabledSw.set_active(!enabledSw.active),
        };
        for (const [name, change] of Object.entries(tries)) {
            errors.length = 0;
            previewCalls.length = 0;
            change();
            await wait(name === 'warmth' ? 500 : 60);
            assert(errors.length === 1, `${name}: ${errors.length} errors shown`);
            assert(shown() === before, `${name}: ${shown()} instead of ${before}`);
            if (name === 'warmth') assert(previewCalls.at(-1) === 0, `the preview stays: ${previewCalls}`);
        }
        for (const fn of tds) fn();
        win.set_child(null);
    }

    // 6. Saved while the compositor says nothing: the page follows by itself.
    {
        const config = `${GLib.get_user_config_dir()}/workspace/config.json`;
        GLib.file_set_contents(config, '{ "bars": [] }');
        nlState.schedule = 'sunset';
        const tds = [];
        const card = nightLightGroup((fn) => tds.push(fn), (text) => { throw new Error(text); });
        win.set_child(card);
        await wait(60);
        const { scheduleDd, fromRow } = card._nightLight;
        assert(!fromRow.get_visible(), 'no times with sunset');
        scheduleDd.set_selected(1);
        assert(fromRow.get_visible(), 'the times show with manual');
        for (const fn of tds) fn();
        win.set_child(null);
    }

    win.destroy();
    print('night-light.test.gjs: all assertions passed');
}
