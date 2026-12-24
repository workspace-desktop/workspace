// Headless broadway test for the Custom gestures page that Mouse & touchpad
// opens: the row that opens it, the list, recording through a fake Core on a
// private bus, the editor's conflict notes, and what Save and Remove write.
// Uses a scratch XDG tree and a private gtk4-broadwayd socket, so nothing in
// the user's config is touched.
// Run: dbus-run-session -- gjs -m desktop/workspace-settings/tests/gestures-page.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_GESTURES_PAGE_TEST_CHILD';

// The test owns org.workspacedesktop.Core. On the user's own session bus that would
// take the name from the running compositor, so it refuses to run there.
const bus = GLib.getenv('DBUS_SESSION_BUS_ADDRESS') ?? '';
if (!bus || bus.includes('/run/user/')) {
    printerr('gestures-page.test.gjs must run under dbus-run-session');
    System.exit(2);
}

if (!GLib.getenv(CHILD)) {
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: gestures-page.test.gjs needs gtk4-broadwayd');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('workspace-gestures-page-test-XXXXXX');
    const runtime = `${scratch}/runtime`;
    const cfgDir = `${scratch}/config`;
    const dataDir = `${scratch}/data`;
    const appDir = `${dataDir}/applications`;
    GLib.mkdir_with_parents(runtime, 0o700);
    GLib.mkdir_with_parents(`${cfgDir}/workspace`, 0o700);
    GLib.mkdir_with_parents(appDir, 0o755);
    const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16"/></svg>';
    GLib.mkdir_with_parents(`${dataDir}/icons/hicolor/scalable/apps`, 0o755);
    GLib.file_set_contents(`${dataDir}/icons/hicolor/index.theme`, [
        '[Icon Theme]', 'Name=Hicolor', 'Directories=scalable/apps', '',
        '[scalable/apps]', 'Size=16', 'MinSize=8', 'MaxSize=512', 'Type=Scalable', '',
    ].join('\n'));
    for (const name of ['application-x-executable-symbolic', 'image-missing']) {
        GLib.file_set_contents(`${dataDir}/icons/hicolor/scalable/apps/${name}.svg`, svg);
    }
    GLib.file_set_contents(`${appDir}/demo-files.desktop`, [
        '[Desktop Entry]', 'Type=Application', 'Name=Demo Files', 'Exec=/usr/bin/true', '',
    ].join('\n'));
    GLib.file_set_contents(`${appDir}/demo-notes.desktop`, [
        '[Desktop Entry]', 'Type=Application', 'Name=Demo Notes', 'Exec=/usr/bin/true', '',
    ].join('\n'));
    GLib.file_set_contents(`${cfgDir}/workspace/config.json`, JSON.stringify({
        bars: [],
        gestures: {
            custom: [
                { type: 'pinch', fingers: 5, direction: 'in', action: 'app-grid' },
                { type: 'pinch', fingers: 5, direction: 'out', app: 'demo-files.desktop' },
            ],
        },
    }));

    let display = null;
    let server = null;
    const launcher = new Gio.SubprocessLauncher({
        flags: Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE,
    });
    launcher.setenv('XDG_RUNTIME_DIR', runtime, true);
    for (let i = 0; i < 5 && !server; i++) {
        display = `:${60 + Math.floor(Math.random() * 400)}`;
        const s = launcher.spawnv([broadwayd, '-u', `${scratch}/http-${i}.sock`, display]);
        GLib.usleep(300 * 1000);
        while (GLib.MainContext.default().iteration(false)) { /* drain */ }
        if (s.get_identifier() !== null) server = s;
        else s.wait(null);
    }
    if (!server) throw new Error('could not start gtk4-broadwayd');

    try {
        let env = GLib.get_environ();
        for (const [k, v] of [
            [CHILD, '1'],
            ['XDG_CONFIG_HOME', cfgDir],
            ['XDG_DATA_HOME', `${scratch}/empty-data`],
            ['XDG_DATA_DIRS', dataDir],
            ['XDG_STATE_HOME', `${scratch}/state`],
            ['XDG_CACHE_HOME', `${scratch}/cache`],
            ['XDG_RUNTIME_DIR', runtime],
            ['GIO_USE_VFS', 'local'],
            ['GTK_A11Y', 'none'],
            ['GDK_DEBUG', 'no-portals'],
            ['GSETTINGS_BACKEND', 'memory'],
            ['GDK_BACKEND', 'broadway'],
            ['BROADWAY_DISPLAY', display],
            ['WAYLAND_DISPLAY', 'wayland-nonexistent'],
        ]) env = GLib.environ_setenv(env, k, v, true);
        for (const k of ['DISPLAY', 'WORKSPACE_CONFIG']) env = GLib.environ_unsetenv(env, k);
        const self = GLib.filename_from_uri(import.meta.url)[0];
        const [, out, err, status] = GLib.spawn_sync(
            null, [GLib.find_program_in_path('gjs') ?? 'gjs', '-m', self], env, GLib.SpawnFlags.DEFAULT, null);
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
    const assert = (ok, msg) => { if (!ok) throw new Error(msg); };
    const wait = (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        resolve();
        return GLib.SOURCE_REMOVE;
    }));
    const all = (w, fn, out = []) => {
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
            if (fn(c)) out.push(c);
            all(c, fn, out);
        }
        return out;
    };
    const visibleIn = (w) => {
        for (let cur = w; cur; cur = cur.get_parent()) if (!cur.get_visible()) return false;
        return true;
    };
    const labels = (w) => all(w, (c) => c instanceof Gtk.Label)
        .filter(visibleIn).map((l) => l.get_label());
    const button = (w, label) => all(w, (c) => c instanceof Gtk.Button && c.get_label() === label).filter(visibleIn)[0];
    const until = async (what, fn) => {
        for (let i = 0; i < 100; i++) {
            if (fn()) return;
            await wait(20);
        }
        throw new Error(`timed out waiting for ${what}`);
    };

    assert(GLib.get_user_config_dir().includes('workspace-gestures-page-test-'),
        'refusing to run outside scratch XDG_CONFIG_HOME');
    const cfgPath = `${GLib.get_user_config_dir()}/workspace/config.json`;
    const readCfg = () => JSON.parse(new TextDecoder().decode(GLib.file_get_contents(cfgPath)[1]));

    // A fake Core: RecordGesture answers from `answers`, in order.
    const answers = [];
    let cancels = 0;
    let records = 0;
    const iface = `<node><interface name="org.workspacedesktop.Core1">
        <method name="RecordGesture"><arg type="u" direction="in"/><arg type="s" direction="out"/></method>
        <method name="CancelGestureRecording"/>
    </interface></node>`;
    let pendingCall = null;
    let lateCall = null;
    const fake = Gio.DBusExportedObject.wrapJSObject(iface, {
        RecordGestureAsync([timeoutMs], invocation) {
            records++;
            assert(timeoutMs === 20000, `RecordGesture asks for 20 s, got ${timeoutMs}`);
            const next = answers.shift();
            if (next === 'hold') {
                pendingCall = invocation;
                return;
            }
            if (next === 'late') {
                lateCall = invocation; // a cancel does not bring the answer at once
                return;
            }
            if (next instanceof Error) {
                invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied', next.message);
                return;
            }
            invocation.return_value(new GLib.Variant('(s)', [next ?? '']));
        },
        CancelGestureRecording() {
            cancels++;
            if (pendingCall) {
                pendingCall.return_value(new GLib.Variant('(s)', ['']));
                pendingCall = null;
            }
        },
    });
    fake.export(Gio.DBus.session, '/org/workspacedesktop/Core');
    let owned = false;
    Gio.bus_own_name_on_connection(Gio.DBus.session, 'org.workspacedesktop.Core', Gio.BusNameOwnerFlags.NONE,
        () => { owned = true; }, null);
    await until('the fake Core name', () => owned);

    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();
    const { default: mousePage } = await import('../pages/mouse.js');

    const win = new Gtk.Window();
    win.set_default_size(800, 900);
    const teardowns = [];
    const ctx = {
        getWindow: () => win,
        oops: (m) => { throw new Error(`unexpected oops: ${m}`); },
        onTeardown: (fn) => teardowns.push(fn),
    };
    const stack = mousePage.build(ctx);
    win.set_child(stack);
    win.present();
    await wait(50);

    // 1. The Touchpad group has the row, with the gesture count.
    assert(stack instanceof Gtk.Stack && stack.get_visible_child_name() === 'main', 'Mouse & touchpad opens on its main page');
    assert(labels(stack).includes('Custom gestures'), 'the Custom gestures row is on the page');
    assert(labels(stack).includes('2 gestures'), `the row counts 2 gestures: ${labels(stack)}`);
    const open = all(stack, (c) => c instanceof Gtk.Button && c.get_icon_name() === 'go-next-symbolic')[0];
    open.emit('clicked');
    await wait(20);
    assert(stack.get_visible_child_name() === 'gestures', 'the row opens the gestures page');
    const pageW = stack.get_child_by_name('gestures');

    // 2. The list names both gestures and their actions.
    let shown = labels(pageW);
    assert(shown.includes('Five-finger pinch in') && shown.includes('App grid'), `list: ${shown}`);
    assert(shown.includes('Five-finger pinch out') && shown.includes('Open Demo Files'), `list: ${shown}`);

    // 3. Add: a recorded 3-finger swipe up clashes with the overview swipe.
    answers.push('{"type":"swipe","fingers":3,"direction":"up"}');
    button(pageW, 'Add gesture').emit('clicked');
    await until('the editor', () => labels(pageW).includes('Three-finger swipe up'));
    assert(records === 1, 'Add asked the Core to record once');
    assert(labels(pageW).includes('Not active. This swipe opens the overview and app grid.'),
        `the editor says the built-in swipe wins: ${labels(pageW)}`);
    const replace = all(pageW, (c) => c instanceof Gtk.Switch).filter(visibleIn)[0];
    assert(replace && !replace.get_active(), 'the Replace switch is there and off');
    replace.set_active(true);
    await wait(10);
    assert(labels(pageW).includes('Replaces the overview and app grid in this direction'), 'the note follows the switch');
    // Workspace action is the default kind; pick Screenshot tool.
    const dropdowns = all(pageW, (c) => c instanceof Gtk.DropDown).filter(visibleIn);
    assert(dropdowns.length === 1, `one visible action menu, got ${dropdowns.length}`);
    dropdowns[0].set_selected(6);
    button(pageW, 'Save').emit('clicked');
    await wait(20);
    let saved = readCfg().gestures.custom;
    assert(saved.length === 3, `saved 3 gestures: ${JSON.stringify(saved)}`);
    assert(JSON.stringify(saved[2]) === JSON.stringify({ type: 'swipe', fingers: 3, direction: 'up', action: 'screenshot', replace: true }),
        `the new entry: ${JSON.stringify(saved[2])}`);
    assert(readCfg().bars !== undefined, 'other config keys are kept');
    shown = labels(pageW);
    assert(shown.includes('Three-finger swipe up'), 'back on the list with the new gesture');

    // 3b. Recording a gesture that is already bound says so.
    answers.push('{"type":"pinch","fingers":5,"direction":"in"}');
    button(pageW, 'Add gesture').emit('clicked');
    await until('the editor', () => labels(pageW).includes('This gesture is already bound'));
    assert(labels(pageW).includes('Saving replaces its current action, App grid.'), `the note names the action: ${labels(pageW)}`);
    button(pageW, 'Cancel').emit('clicked');
    await wait(10);

    // 4. Nothing recorded: the page says so, Cancel goes back.
    answers.push('');
    button(pageW, 'Add gesture').emit('clicked');
    await until('the no-gesture note', () => labels(pageW).includes('No gesture came in.'));
    button(pageW, 'Cancel').emit('clicked');
    await wait(10);
    assert(labels(pageW).includes('Add gesture'), 'Cancel returns to the list');

    // 4b. Cancelled and started again before the first answer: it ends nothing.
    answers.push('late', 'hold');
    button(pageW, 'Add gesture').emit('clicked');
    await until('the first call', () => lateCall !== null);
    button(pageW, 'Cancel').emit('clicked');
    button(pageW, 'Add gesture').emit('clicked');
    await until('the second call', () => pendingCall !== null);
    lateCall.return_value(new GLib.Variant('(s)', ['']));
    await wait(60);
    assert(labels(pageW).includes('Do the gesture on your touchpad now'), `the late answer changed the page: ${labels(pageW)}`);
    button(pageW, 'Cancel').emit('clicked');
    await until('the end of the second call', () => pendingCall === null);

    // 5. Leaving the page mid-recording cancels it in the Core.
    answers.push('hold');
    button(pageW, 'Add gesture').emit('clicked');
    await until('the recording panel', () => labels(pageW).includes('Do the gesture on your touchpad now'));
    const before = cancels;
    const back = all(pageW, (c) => c instanceof Gtk.Button && labels(c).includes('Mouse & touchpad'))[0];
    back.emit('clicked');
    await until('the cancel', () => cancels === before + 1);
    assert(stack.get_visible_child_name() === 'main', 'Back returns to Mouse & touchpad');
    assert(labels(stack.get_child_by_name('main')).includes('3 gestures'), 'the row count follows the save');
    open.emit('clicked');
    await wait(20);
    assert(labels(pageW).includes('Add gesture'), 'the page reopens on its list');

    // 5b. Hiding the page without Back (the sidebar picks another page) ends
    // the recording too.
    answers.push('hold');
    button(pageW, 'Add gesture').emit('clicked');
    await until('the recording panel', () => labels(pageW).includes('Do the gesture on your touchpad now'));
    const beforeHide = cancels;
    stack.set_transition_type(Gtk.StackTransitionType.NONE);
    stack.set_visible_child_name('main');
    await until('the cancel on unmap', () => cancels === beforeHide + 1);
    stack.set_visible_child_name('gestures');
    await wait(20);
    assert(labels(pageW).includes('Add gesture'), 'the hidden page went back to its list');

    // 6. Edit the pinch out into a command, with a quoted argument.
    const editBtn = all(pageW, (c) => c instanceof Gtk.Button && c.get_icon_name() === 'document-edit-symbolic')[1];
    editBtn.emit('clicked');
    await wait(10);
    assert(labels(pageW).includes('Five-finger pinch out'), 'the editor shows the gesture being edited');
    const cmdSeg = all(pageW, (c) => c instanceof Gtk.ToggleButton && c.get_label() === 'Command')[0];
    cmdSeg.set_active(true);
    await wait(10);
    const entry = all(pageW, (c) => c instanceof Gtk.Entry).filter(visibleIn)[0];
    assert(entry, 'the command entry shows for Command');
    entry.set_text('notify-send "hi there');
    button(pageW, 'Save').emit('clicked');
    await wait(10);
    assert(labels(pageW).includes('The command has an unclosed quote, or is empty.'), 'a bad command is refused');
    // Recording again keeps what is in the form, also when it is cancelled.
    entry.set_text('notify-send "hi there"');
    const typed = () => all(pageW, (c) => c instanceof Gtk.Entry).filter(visibleIn)[0]?.get_text();
    answers.push('hold');
    button(pageW, 'Record again').emit('clicked');
    await until('the third call', () => pendingCall !== null);
    button(pageW, 'Cancel').emit('clicked');
    await wait(10);
    assert(typed() === 'notify-send "hi there"', `after Cancel: ${typed()}`);
    answers.push('{"type":"pinch","fingers":5,"direction":"out"}');
    button(pageW, 'Record again').emit('clicked');
    await until('the editor again', () => labels(pageW).includes('Five-finger pinch out'));
    assert(typed() === 'notify-send "hi there"', `after recording: ${typed()}`);
    button(pageW, 'Save').emit('clicked');
    await wait(20);
    saved = readCfg().gestures.custom;
    assert(JSON.stringify(saved[1]) === JSON.stringify({ type: 'pinch', fingers: 5, direction: 'out', command: ['notify-send', 'hi there'] }),
        `edited in place: ${JSON.stringify(saved)}`);
    assert(labels(pageW).includes("Run notify-send 'hi there'"), 'the list shows the command');

    // 7. Remove the first gesture.
    all(pageW, (c) => c instanceof Gtk.Button && c.get_icon_name() === 'user-trash-symbolic')[0].emit('clicked');
    await wait(20);
    saved = readCfg().gestures.custom;
    assert(saved.length === 2 && saved[0].direction === 'out', `removed: ${JSON.stringify(saved)}`);

    // 7b. An app that is gone stays the choice until another one is picked.
    GLib.file_set_contents(cfgPath, JSON.stringify({ gestures: { custom: [{ type: 'pinch', fingers: 4, direction: 'in', app: 'gone.desktop' }] } }));
    stack.set_visible_child_name('main');
    open.emit('clicked');
    await wait(20);
    all(pageW, (c) => c instanceof Gtk.Button && c.get_icon_name() === 'document-edit-symbolic')[0].emit('clicked');
    await wait(10);
    button(pageW, 'Save').emit('clicked');
    await wait(20);
    assert(readCfg().gestures.custom[0].app === 'gone.desktop', `another app: ${JSON.stringify(readCfg().gestures.custom)}`);

    // 8. A Core that refuses: the page explains it.
    answers.push(new Error('privileged method: shell components only'));
    button(pageW, 'Add gesture').emit('clicked');
    await until('the refusal note', () => labels(pageW).some((l) => l.startsWith('Could not ask the compositor')));

    for (const fn of teardowns.splice(0)) fn();
    win.destroy();
    print(`gestures-page: ok (${records} recordings, ${cancels} cancels)`);
}
