// Quick settings Voice pill (buildVoice) against a fake org.workspacedesktop.Core1 on a
// private bus and a private gtk4-broadwayd display: it has no place while Voice
// is off, calls ToggleVoice once per click and only follows the Core's state.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/voice.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_QS_VOICE_TEST_CHILD';
if (!GLib.getenv(CHILD)) {
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: voice.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('workspace-qs-voice-test-XXXXXX');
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
    const bus = Gio.DBus.session;
    let state = 'unavailable';
    let toggles = 0;
    const core = Gio.DBusExportedObject.wrapJSObject(`<node><interface name="org.workspacedesktop.Core1">
      <property name="Voice" type="s" access="read"/>
      <method name="ToggleVoice"/>
    </interface></node>`, {
        get Voice() { return state; },
        ToggleVoice() { toggles++; },
    });
    core.export(bus, '/org/workspacedesktop/Core');
    await new Promise((resolve, reject) => bus.own_name('org.workspacedesktop.Core',
        Gio.BusNameOwnerFlags.DO_NOT_QUEUE, resolve,
        () => reject(new Error('org.workspacedesktop.Core is taken (not a private bus?)'))));
    const publish = (next) => {
        state = next;
        core.emit_property_changed('Voice', new GLib.Variant('s', next));
        core.flush();
    };

    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();
    const { buildVoice, pillText } = await import('../extensions/system-control@workspace/extension.js');

    // A long line under the name of a pill must not make the panel wider.
    const text = pillText(Gtk, 'AI workspaces');
    text.sub.set_label('Locked');
    text.sub.set_visible(true);
    const width = () => text.v.measure(Gtk.Orientation.HORIZONTAL, -1)[1];
    const short = width();
    text.sub.set_label('Locked while Some Game With A Very Long Window Title (DEBUG) is open');
    assert(width() === short, `the line made the pill ${width()} px wide instead of ${short}`);
    const open = [];
    const close = [];
    let isOpen = false;
    const cancel = new Gio.Cancellable();
    const ctx = {
        Gtk, Gio, GLib,
        connect: (o, s, f) => o.connect(s, f),
        logError: (e, m) => { throw new Error(`${m}: ${e}`); },
    };
    const life = {
        cancel,
        alive: () => !cancel.is_cancelled(),
        onCleanup: () => {},
        onOpen: (fn) => open.push(fn),
        onClose: (fn) => close.push(fn),
        isOpen: () => isOpen,
    };
    let parts = null;
    const pill = (_icon, text) => {
        const b = new Gtk.ToggleButton({ label: text });
        parts = { w: b, b, sub: new Gtk.Label({ visible: false }) };
        return parts;
    };
    const placed = [];
    const show = async (on) => {
        isOpen = on;
        for (const h of on ? open : close) h();
        await wait(80);
    };

    buildVoice(ctx, life, pill, (w) => placed.push(w));
    await show(true);
    assert(placed.length === 0, 'no pill while Voice is turned off');

    publish('off');
    await wait(80);
    assert(placed.length === 1 && parts.w.visible && !parts.b.active && !parts.sub.visible, 'the pill appears, off');

    // The click asks the Core. The pill turns on only when the Core listens.
    parts.b.set_active(true);
    await wait(120);
    assert(toggles === 1 && !parts.b.active, `one call and no early on state, got ${toggles}`);
    publish('on');
    await wait(80);
    assert(parts.b.active && parts.sub.label === 'Listening' && parts.sub.visible, 'on');
    publish('muted');
    await wait(80);
    assert(parts.b.active && parts.sub.label === 'Muted', 'muted');
    assert(toggles === 1, 'a state from the Core never calls it back');

    // Closed panels do not follow the bus. Opening reads the state again.
    await show(false);
    publish('off');
    await wait(80);
    assert(parts.b.active, 'no updates while closed');
    await show(true);
    assert(!parts.b.active && placed.length === 1, 'the open panel is up to date');
    publish('unavailable');
    await wait(80);
    assert(!parts.w.visible, 'gone after Voice is turned off');
    print('OK voice pill');
    System.exit(0);
}
