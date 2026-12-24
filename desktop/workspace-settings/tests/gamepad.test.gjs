// The Game controller page against a fake org.workspacedesktop.Core on a PRIVATE bus and a
// private headless display (gtk4-broadwayd): what it writes to config.json, what it
// says about a controller, and that it listens only while it is on screen.
// Run: dbus-run-session -- gjs -m desktop/workspace-settings/tests/gamepad.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77 (the automake skip code).

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_GAMEPAD_TEST_CHILD';
if (!GLib.getenv(CHILD)) {
    // GLib reads the XDG dirs once per process and GTK needs a display, so the test
    // runs itself again with a scratch config and its own broadway display.
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: gamepad.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('workspace-gamepad-test-XXXXXX');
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
            JSON.stringify({ bars: [], shell: { accent: '#e66100' }, labs: { voice: true } }));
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
    const same = (a, b, what) => assert(JSON.stringify(a) === JSON.stringify(b),
        `${what}: ${JSON.stringify(a)}, not ${JSON.stringify(b)}`);
    const wait = (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        resolve();
        return GLib.SOURCE_REMOVE;
    }));
    const until = async (ok, what) => {
        for (let i = 0; i < 100 && !ok(); i++) await wait(20);
        assert(ok(), what);
    };
    assert(GLib.path_get_basename(GLib.get_user_config_dir()).startsWith('workspace-gamepad-test-'),
        'not running in the scratch config dir; refusing to touch the real config');
    const path = GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'config.json']);
    const config = () => JSON.parse(new TextDecoder().decode(GLib.file_get_contents(path)[1]));

    // --- The model ---
    const lib = await import('../lib/gamepads.js');
    const { pictureLabels, default: page } = await import('../pages/gamepad.js');

    // The names and defaults are the Core's, read from its source.
    const root = GLib.path_get_dirname(GLib.path_get_dirname(GLib.path_get_dirname(
        GLib.filename_from_uri(import.meta.url)[0])));
    const source = (f) => new TextDecoder().decode(GLib.file_get_contents(`${root}/workspace-core/src/${f}`)[1]);
    const map = source('gamepad/map.rs');
    const names = [...map.matchAll(/\("([a-z-]+)", Do::/g)].map((m) => m[1]);
    const shell = [...source('gesture_bind.rs').matchAll(/ShellAction::\w+ => "([a-z-]+)"/g)].map((m) => m[1]);
    assert(names.length === 16 && shell.length === 12, `the Core has ${names.length} and ${shell.length} actions`);
    same(lib.ACTIONS.map(([id]) => id).sort(), [...names, ...shell].sort(), 'the actions');
    const controls = [...map.matchAll(/^ {12}\w+ => "([a-z0-9]+)",$/gm)].map((m) => m[1]);
    same(Object.keys(lib.DEFAULTS).sort(), controls.sort(), 'the controls');

    same(lib.normalizeGamepad(null).buttons, lib.DEFAULTS, 'no section is all defaults');
    const odd = lib.normalizeGamepad({ enabled: 'yes', pointerSpeed: 99, scrollSpeed: 'x', buttons: { a: 'nope', b: 'tab' } });
    same([odd.enabled, odd.pointerSpeed, odd.scrollSpeed, odd.buttons.a, odd.buttons.b],
        [false, 4, 1, 'enter', 'tab'], 'wrong values cost only themselves');
    same(lib.parsePads('nonsense'), [], 'broken JSON is no controller');
    same(lib.parsePads('{"pads":[null,{"name":"x"}]}'), [{ name: 'x' }], 'broken entries are skipped');
    same(await lib.battery('/etc'), null, 'a battery is only read below /sys');
    for (const kind of ['steam', 'deck', 'steam-2015', 'xbox', 'playstation', 'nintendo', 'other']) {
        for (const c of lib.controlsOf(kind)) assert(lib.namesOf(kind)[c] && lib.DEFAULTS[c], `${kind} ${c}`);
        const { left, right, above, below } = pictureLabels(kind, lib.DEFAULTS);
        right.push(above, ...(below ? [below] : []));
        for (const [c, name, does] of [...left, ...right]) assert(name && does, `${kind} ${c} has no words`);
        same(new Set([...left, ...right].map(([c]) => c)).size, left.length + right.length, `${kind}: every control once`);
    }

    // --- The page ---
    let pads = [];
    let gets = 0;
    const json = () => JSON.stringify({ pads });
    const core = Gio.DBusExportedObject.wrapJSObject(`<node><interface name="org.workspacedesktop.Core1">
      <property name="Gamepads" type="s" access="read"/></interface></node>`, {
        get Gamepads() {
            gets += 1;
            return json();
        },
    });
    core.export(Gio.DBus.session, '/org/workspacedesktop/Core');
    await new Promise((resolve, reject) => Gio.DBus.session.own_name('org.workspacedesktop.Core',
        Gio.BusNameOwnerFlags.DO_NOT_QUEUE, resolve, () => reject(new Error('org.workspacedesktop.Core is taken (not a private bus?)'))));
    const say = (next) => {
        pads = next;
        core.emit_property_changed('Gamepads', new GLib.Variant('s', json()));
    };

    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();
    const teardowns = [];
    const opened = [];
    const win = new Gtk.Window({ default_width: 700, default_height: 900 });
    const widget = page.build({
        getWindow: () => win, oops: (m) => { throw new Error(m); },
        onTeardown: (fn) => teardowns.push(fn), openPage: (id) => opened.push(id),
    });
    const stack = new Gtk.Stack();
    stack.add_named(widget, 'page');
    stack.add_named(new Gtk.Box(), 'other');
    win.set_child(stack);
    same(gets, 0, 'the page asks nothing before it is shown');
    win.present();

    const all = (w, f, out = []) => {
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
            if (f(c)) out.push(c);
            all(c, f, out);
        }
        return out;
    };
    const label = (text) => all(widget, (c) => c instanceof Gtk.Label && c.get_label() === text && c.get_mapped())[0];
    const inRow = (title, Type) => {
        let r = label(title);
        assert(r, `no row "${title}"`);
        while (!r.has_css_class('settings-row')) r = r.get_parent();
        return all(r, (c) => c instanceof Type)[0];
    };

    await until(() => gets === 1 && label('No controller connected'), 'the page says that nothing is connected');
    assert(!('gamepad' in config()), 'looking at the page saves nothing');

    const steam = { id: 'gamepad:event9', name: 'Steam Controller', kind: 'steam', status: 'off', by: [], mouseMode: false, hid: null };
    say([steam]);
    await until(() => label('Connected. Turn the switch on to use it.'), 'a connected controller shows');
    assert(!label('No controller connected'), 'the empty state goes');
    const use = inRow('Use it with the desktop', Gtk.Switch);
    use.set_active(true);
    same(config().gamepad, { enabled: true }, 'the switch is saved');
    same(config().shell, { accent: '#e66100' }, 'other sections stay');
    for (const [next, text] of [
        [{ status: 'ready', mouseMode: true }, 'It acts as a plain mouse now. Hold its Menu button for half a second to use the buttons below.'],
        [{ status: 'ready' }, 'Ready to use.'],
        [{ status: 'taken', by: ['steam'] }, 'In use by steam. Workspace takes it back when that app lets go.'],
        [{ status: 'taken' }, 'In use by another app, such as Steam, or asleep.'],
        [{ status: 'taken', hid: '/sys/x' }, 'In use by another app. Workspace takes it back when that app lets go.'],
        [{ status: 'failed' }, 'Workspace could not open it. Unplug it and plug it in again.'],
    ]) {
        say([{ ...steam, ...next }]);
        await until(() => label(text), `status "${text}"`);
    }
    assert(use.get_mapped(), 'the switch was never replaced');

    const pick = (title, id) => inRow(title, Gtk.DropDown).set_selected(lib.ACTIONS.findIndex(([a]) => a === id));
    GLib.file_set_contents(path, JSON.stringify({ ...config(), gamepad: { enabled: false, pointerSpeed: 3, fullScreen: true } }));
    say([steam]);
    await until(() => !use.get_active(), 'the switch follows the file');
    same(inRow('Pointer speed', Gtk.Scale).get_value(), 3, 'so does a slider');
    assert(inRow('Keep working in full screen', Gtk.Switch).get_active(), 'and every other switch');
    GLib.file_set_contents(path, JSON.stringify({ ...config(), gamepad: { enabled: false } }));
    say([{ ...steam }]);
    await until(() => inRow('Pointer speed', Gtk.Scale).get_value() === 1, 'and back');
    await wait(200);
    same(config().gamepad, { enabled: false }, 'following the file writes nothing');
    use.set_active(true);

    pick('A', 'voice');
    pick('L4', 'app-grid');
    same(config().gamepad.buttons, { a: 'voice', l4: 'app-grid' }, 'two picks in a row both stay');
    assert(label('2 buttons changed'), 'the reset row counts');
    pick('A', 'enter');
    same(config().gamepad.buttons, { l4: 'app-grid' }, 'a default leaves the file');
    inRow('Reset the buttons', Gtk.Button).emit('clicked');
    same(config().gamepad, { enabled: true }, 'reset takes the buttons out');
    const l4 = inRow('L4', Gtk.DropDown).get_selected();
    same(lib.ACTIONS[l4][0], 'super', 'and the menus show it');
    assert(!inRow('Reset the buttons', Gtk.Button).get_sensitive() && label('Nothing to reset. No button was changed.'),
        'an unusable button says why');

    // A recorded shortcut is one more entry, for as long as it is chosen.
    same([lib.actionLabel('key:Super+Page_Up'), lib.actionLabel('key:Above_Tab', true)],
        ['Super + Page Up', 'Key above Tab'], 'shortcuts read like keys');
    const read = (a) => lib.normalizeGamepad({ buttons: { a } }).buttons.a;
    same([read('key:Super+E'), read('key:'), read('key:Super+'), read(`key:${'a'.repeat(65)}`)],
        ['key:Super+E', 'enter', 'enter', 'enter'], 'a broken shortcut costs that button');
    const menu = () => inRow('R4', Gtk.DropDown);
    const entries = () => Array.from({ length: menu().get_model().get_n_items() },
        (_, i) => menu().get_model().get_string(i)).slice(lib.ACTIONS.length);
    same(entries(), ['Keyboard shortcut…'], 'the way to record');
    const ask = () => {
        menu().set_selected(menu().get_model().get_n_items() - 1);
        const box = Gtk.Window.list_toplevels().find((w) => w.get_title() === 'Press the keys for R4');
        assert(box, 'it asks for the keys');
        return box;
    };
    ask().close();
    same([config().gamepad.buttons, menu().get_selected()],
        [undefined, lib.ACTIONS.findIndex(([a]) => a === 'voice')], 'leaving changes nothing');
    GLib.file_set_contents(path, JSON.stringify({ ...config(), gamepad: { enabled: true, buttons: { r4: 'key:Ctrl+T' } } }));
    say([steam]);
    await until(() => entries().length === 2, 'a shortcut from the file shows');
    same([entries(), menu().get_selected()], [['Ctrl + T', 'Keyboard shortcut…'], lib.ACTIONS.length], 'and is chosen');
    ask()._buttons[0].emit('clicked');
    same([config().gamepad.buttons, menu().get_selected()], [{ r4: 'key:Ctrl+T' }, lib.ACTIONS.length],
        'leaving keeps it');
    pick('R4', 'voice');
    same([entries(), config().gamepad], [['Keyboard shortcut…'], { enabled: true }], 'another action drops it');

    inRow('Pointer speed', Gtk.Scale).set_value(1.7);
    inRow('Pointer speed', Gtk.Scale).set_value(2);
    same(config().gamepad.pointerSpeed, undefined, 'a drag is not saved at every step');
    await until(() => config().gamepad.pointerSpeed === 2, 'the speed is saved when the slider rests');
    inRow('Keep working in full screen', Gtk.Switch).set_active(true);
    same(config().gamepad.fullScreen, true, 'full screen');

    inRow('Typing with the controller', Gtk.Button).emit('clicked');
    same(opened, ['voice'], 'the way to Voice');

    say([{ ...steam, name: 'Pad', kind: 'playstation' }]);
    await until(() => label('Cross'), 'the buttons take the maker\'s names');
    assert(!label('L4') && !label('Natural scrolling'), 'what the controller has not is not listed');

    // Off screen it hears nothing; back on screen it asks again.
    stack.set_visible_child_name('other');
    await wait(50);
    const before = gets;
    say([]);
    await wait(100);
    assert(gets === before, 'a hidden page is silent');
    stack.set_visible_child_name('page');
    await until(() => gets === before + 1 && label('No controller connected'), 'it catches up when it is shown again');

    for (const fn of teardowns) fn();
    print('gamepad.test.gjs: all assertions passed');
}
