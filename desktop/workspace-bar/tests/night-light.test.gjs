// Quick settings night light card (buildNightLight) against a fake
// org.workspacedesktop.Core1 on a private bus and private gtk4-broadwayd display:
// checks lazy dropdown construction, single Properties.Get on first open, zero
// D-Bus match rules while closed, warmth slider preview throttling to 200 ms,
// and flush + preview cancellation when closing mid-drag.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/night-light.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_QS_NIGHT_LIGHT_TEST_CHILD';
if (!GLib.getenv(CHILD)) {
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: night-light.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('workspace-qs-nl-test-XXXXXX');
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
        // The socket's name counts one up from the display's.
        const socket = `${runtime}/broadway${Number(display.slice(1)) + 1}.socket`;
        for (let n = 0; n < 50 && !GLib.file_test(socket, GLib.FileTest.EXISTS); n++) GLib.usleep(20 * 1000);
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

    assert(GLib.path_get_basename(GLib.get_user_config_dir()).startsWith('workspace-qs-nl-test-'),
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

    let getCalls = 0;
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
        get NightLight() { getCalls++; return JSON.stringify(nlState); },
        PreviewNightLight(k) { previewCalls.push(k); },
    });
    core.export(bus, '/org/workspacedesktop/Core');
    await new Promise((resolve, reject) => bus.own_name('org.workspacedesktop.Core',
        Gio.BusNameOwnerFlags.DO_NOT_QUEUE, resolve,
        () => reject(new Error('org.workspacedesktop.Core is taken (not a private bus?)'))));

    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();
    const { buildNightLight } = await import('../extensions/system-control@workspace/extension.js');

    const cleanups = [];
    const openHooks = [];
    const closeHooks = [];
    let isOpen = false;
    const cancel = new Gio.Cancellable();
    const ctx = {
        Gtk, Gio, GLib,
        connect: (o, s, f) => o.connect(s, f),
        onCleanup: (fn) => cleanups.push(fn),
        logError: (e, m) => { throw new Error(`${m}: ${e}`); },
        spawnDetached: () => {},
    };
    const life = {
        cancel,
        alive: () => !cancel.is_cancelled(),
        onCleanup: (fn) => cleanups.push(fn),
        onOpen: (fn) => openHooks.push(fn),
        onClose: (fn) => closeHooks.push(fn),
        isOpen: () => isOpen,
    };

    const countWidgets = (w) => {
        if (!w) return 0;
        let n = 1;
        for (let c = w.get_first_child?.(); c; c = c.get_next_sibling?.()) n += countWidgets(c);
        return n;
    };
    const findWidget = (w, pred) => {
        if (!w) return null;
        if (pred(w)) return w;
        for (let c = w.get_first_child?.(); c; c = c.get_next_sibling?.()) {
            const r = findWidget(c, pred);
            if (r) return r;
        }
        return null;
    };

    let placedRev = null;
    let placedChev = null;
    const pill = (_iconName, text, detail = null) => {
        const b = new Gtk.ToggleButton();
        const l = new Gtk.Label({ label: text });
        const sub = new Gtk.Label({ visible: false });
        const chev = new Gtk.ToggleButton();
        const rev = new Gtk.Revealer();
        if (detail) rev.set_child(detail);
        chev.connect('toggled', () => rev.set_reveal_child(chev.get_active()));
        const wrap = new Gtk.Box();
        wrap.append(b);
        wrap.append(chev);
        placedChev = chev;
        return { w: wrap, b, l, sub, rev, chev };
    };

    const rulesBase = matchRules();

    // 1. Direct click open sends one Get, leaves dropdown lazy until chevron opens.
    isOpen = true;
    buildNightLight(ctx, life, pill, (_w, rev) => { placedRev = rev; });
    for (const h of openHooks) h();
    await wait(60);
    assert(getCalls === 1, `expected 1 Properties.Get on first open, got ${getCalls}`);
    assert(countWidgets(placedRev) === 2, `dropdown should stay lazy before chevron click, got ${countWidgets(placedRev)} widgets`);
    assert(findWidget(placedRev, (w) => w instanceof Gtk.Scale) === null, 'scale should not exist before chevron click');

    // 2. Closing the panel removes the D-Bus signal watch (0 extra match rules while closed).
    isOpen = false;
    for (const h of closeHooks) h();
    await wait(30);
    const rulesClosed = matchRules();
    if (rulesBase !== null && rulesClosed !== null) {
        assert(rulesClosed === rulesBase, `expected 0 match rules while closed, got ${rulesClosed - rulesBase}`);
    }

    // 3. Reopening and expanding the chevron builds the dropdown and syncs state.
    isOpen = true;
    for (const h of openHooks) h();
    await wait(40);
    placedChev.set_active(true);
    await wait(30);
    const scale = findWidget(placedRev, (w) => w instanceof Gtk.Scale);
    assert(scale !== null, 'scale builds when chevron opens');
    // Right is warmer and the fill starts at the left: 4000 K is 2000 K of warmth.
    assert(!scale.get_inverted() && Math.round(scale.get_value()) === 4500, `scale synced to 4000 K, got ${scale.get_value()}`);
    assert(findWidget(placedRev, (w) => w instanceof Gtk.Label && w.get_label() === '4000 K'), 'the menu names the warmth');

    // 4. Dragging the slider over 60 events throttles PreviewNightLight to ~5 Hz.
    previewCalls.length = 0;
    for (let step = 0; step < 60; step++) {
        scale.set_value(2500 + (3500 * step) / 59);
        await wait(16);
    }
    await wait(240);
    const warmCalls = previewCalls.filter((k) => k > 0);
    assert(warmCalls.length >= 2 && warmCalls.length <= 7,
        `expected throttled preview calls in [2, 7], got ${warmCalls.length}`);
    assert(warmCalls[0] === 6000, `leading call should be 6000 K, got ${warmCalls[0]}`);
    assert(warmCalls.at(-1) === 2500, `trailing call should be 2500 K, got ${warmCalls.at(-1)}`);

    // A warmth that could not be saved goes back once the preview ends.
    const config = `${GLib.get_user_config_dir()}/workspace/config.json`;
    const [, good] = GLib.file_get_contents(config);
    GLib.file_set_contents(config, 'not JSON');
    scale.set_value(5000); // 3500 K
    for (let n = 0; n < 60 && Math.round(scale.get_value()) !== 4500; n++) await wait(50);
    assert(Math.round(scale.get_value()) === 4500, `an unsaved warmth goes back to 4000 K, got ${scale.get_value()}`);
    GLib.file_set_contents(config, good);

    // 5. Closing mid-drag flushes the pending warmth save and ends the preview at once.
    scale.set_value(5300); // 3200 K
    await wait(20);
    isOpen = false;
    for (const h of closeHooks) h();
    await wait(40);
    assert(previewCalls.at(-1) === 0, 'closing panel mid-drag must end preview with 0');
    const [, cfgBytes] = GLib.file_get_contents(`${GLib.get_user_config_dir()}/workspace/config.json`);
    const saved = JSON.parse(new TextDecoder().decode(cfgBytes));
    assert(saved.nightLight.temperature === 3200,
        `closing panel mid-drag must flush saved temperature 3200, got ${saved.nightLight.temperature}`);

    cancel.cancel();
    for (const fn of cleanups) fn();
    await wait(30);
    const rulesEnd = matchRules();
    if (rulesBase !== null && rulesEnd !== null) {
        assert(rulesEnd === rulesBase, `cleanup left match rules behind: ${rulesEnd - rulesBase}`);
    }
    print('qs night-light.test.gjs: all assertions passed');
}
