// GTK check of the taskbar and the pinned dock against a fake org.workspacedesktop.Core on a
// PRIVATE bus and a private headless display (gtk4-broadwayd): a burst of
// Windows1.Changed costs one or two property reads, and a title change updates the
// existing buttons instead of rebuilding the row.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/taskbar.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77 (the automake skip code),
// so a missing dependency never reads as a pass.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

function assert(condition, message) {
    if (!condition) throw new Error(message);
}

const CHILD = 'WORKSPACE_TASKBAR_TEST_CHILD';
if (!GLib.getenv(CHILD)) {
    // The taskbar writes under XDG_STATE_HOME and GTK needs a display. GLib reads
    // both once per process, so the test runs itself again in a child with a
    // scratch state dir and its own broadway display, never the live session's.
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: taskbar.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    } else {
        const scratch = GLib.dir_make_tmp('workspace-taskbar-test-XXXXXX');
        const runtime = `${scratch}/runtime`;
        GLib.mkdir_with_parents(runtime, 0o700);
        const launcher = new Gio.SubprocessLauncher({
            flags: Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE,
        });
        launcher.setenv('XDG_RUNTIME_DIR', runtime, true);
        // A display number another broadwayd already holds makes ours exit at once:
        // try a few.
        let display = null;
        let server = null;
        for (let i = 0; i < 5 && !server; i++) {
            display = `:${40 + Math.floor(Math.random() * 400)}`;
            // --unixsocket replaces the HTTP listener, which otherwise binds port
            // 8080+N on every interface while the test runs.
            const s = launcher.spawnv([broadwayd, '--unixsocket', `${scratch}/http-${i}.sock`, display]);
            // The socket's name counts one up from the display's.
            const socket = `${runtime}/broadway${Number(display.slice(1)) + 1}.socket`;
            for (let n = 0; n < 50 && !GLib.file_test(socket, GLib.FileTest.EXISTS); n++) GLib.usleep(20 * 1000);
            // Let GSubprocess notice an exit (its child watch runs on the main context).
            while (GLib.MainContext.default().iteration(false)) { /* drain */ }
            if (s.get_identifier() !== null) server = s; // still running
            else s.wait(null);
        }
        if (!server) throw new Error('could not start gtk4-broadwayd');
        try {
            let env = GLib.get_environ();
            for (const [k, v] of [
                [CHILD, '1'], ['XDG_STATE_HOME', scratch], ['GIO_USE_VFS', 'local'],
                ['XDG_DATA_HOME', `${scratch}/data`], ['XDG_CACHE_HOME', `${scratch}/cache`],
                ['XDG_RUNTIME_DIR', runtime],
                ['GDK_BACKEND', 'broadway'], ['BROADWAY_DISPLAY', display],
            ]) env = GLib.environ_setenv(env, k, v, true);
            env = GLib.environ_unsetenv(env, 'WAYLAND_DISPLAY');
            env = GLib.environ_unsetenv(env, 'DISPLAY');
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
    }
} else if (GLib.getenv('WORKSPACE_TASKBAR_TEST_ROLE') === 'core') {
    await runFakeCore();
} else {
    await runChild();
}

// The fake org.workspacedesktop.Core, in its own process: the taskbar builds its proxies
// with blocking calls, which would wait on themselves if the server shared their
// main loop. org.workspacedesktop.Test1 lets the test set the window list, emit signals
// and count property reads.
async function runFakeCore() {
    const XML = `<node>
<interface name="org.workspacedesktop.Windows1">
  <method name="Activate"><arg type="u" direction="in"/><arg type="u" direction="in"/></method>
  <method name="Close"><arg type="u" direction="in"/></method>
  <method name="SetState"><arg type="u" direction="in"/><arg type="s" direction="in"/><arg type="b" direction="in"/></method>
  <property name="Windows" type="aa{sv}" access="read"/>
  <signal name="Changed"/>
  <signal name="FocusChanged"><arg type="u"/></signal>
</interface></node>`;
    const CORE_XML = '<node><interface name="org.workspacedesktop.Core1"><signal name="Ready"/></interface></node>';
    const TEST_XML = `<node><interface name="org.workspacedesktop.Test1">
  <method name="SetWindows"><arg type="s" direction="in"/></method>
  <method name="Emit"><arg type="u" direction="in"/><arg type="u" direction="in"/></method>
  <method name="TakeReads"><arg type="u" direction="out"/></method>
  <method name="TakeCalls"><arg type="s" direction="out"/></method>
</interface></node>`;
    let windows = [];
    let reads = 0;
    let calls = [];
    const exported = Gio.DBusExportedObject.wrapJSObject(XML, {
        get Windows() {
            reads += 1;
            return new GLib.Variant('aa{sv}', windows.map((w) => ({
                id: new GLib.Variant('u', w.id),
                title: new GLib.Variant('s', w.title),
                app_id: new GLib.Variant('s', w.app_id),
                workspace: new GLib.Variant('u', 0),
                focused: new GLib.Variant('b', !!w.focused),
                states: new GLib.Variant('as', w.states ?? []),
                geometry: new GLib.Variant('(iiii)', w.geometry ?? [0, 0, 100, 100]),
                pid: new GLib.Variant('u', w.pid ?? 0),
            })));
        },
        Activate(id) { calls.push(`activate ${id}`); },
        Close(id) { calls.push(`close ${id}`); },
        SetState(id, state, value) { calls.push(`${state} ${value} ${id}`); },
    });
    const control = Gio.DBusExportedObject.wrapJSObject(TEST_XML, {
        SetWindows(json) {
            windows = JSON.parse(json);
        },
        Emit(changed, focus) {
            for (let i = 0; i < changed; i++) exported.emit_signal('Changed', null);
            if (focus) exported.emit_signal('FocusChanged', new GLib.Variant('(u)', [focus]));
        },
        TakeReads() {
            const n = reads;
            reads = 0;
            return n;
        },
        TakeCalls() {
            const list = calls.join(', ');
            calls = [];
            return list;
        },
    });
    const core = Gio.DBusExportedObject.wrapJSObject(CORE_XML, {});
    const loop = new GLib.MainLoop(null, false);
    Gio.DBus.session.own_name('org.workspacedesktop.Core', Gio.BusNameOwnerFlags.DO_NOT_QUEUE,
        () => {
            exported.export(Gio.DBus.session, '/org/workspacedesktop/Windows');
            core.export(Gio.DBus.session, '/org/workspacedesktop/Core');
            control.export(Gio.DBus.session, '/org/workspacedesktop/Test');
        },
        () => {
            printerr('fake core: org.workspacedesktop.Core is taken (not a private bus?)');
            loop.quit();
        });
    loop.run();
}

// Which app a window belongs to when no .desktop file has the name of its app_id.
async function checkAppIndex() {
    const { makeAppIndex, namesProgram, runningByApp, taskbarEntries } = await import('../winlist.js');
    const entry = (id, program, more = {}) => ({ id, program, wmClass: null, icon: 'x', visible: true, ...more });
    const { findApp } = makeAppIndex([
        entry('org.x.editor', 'xed'),
        entry('org.x.editor-link', 'xed', { visible: false }),
        entry('org.workspacedesktop.Hidden', 'only-hidden', { visible: false }),
        entry('code-oss', 'code', { wmClass: 'Code - OSS' }),
        entry('gimp', 'gimp-3.0'),
        // Two entries for one program, with and without one of its name.
        entry('settings-display', 'cinnamon-settings'), entry('settings-sound', 'cinnamon-settings'),
        entry('org.x.pix', 'pix', { icon: 'pix' }), entry('org.x.pix-import', 'pix'),
        // A wrapper, however few start it.
        entry('some-game', 'env'), entry('some-script', 'python3.12'), entry('some-flatpak', 'flatpak'),
        entry('org.gnome.Maps', 'org.gnome.maps'),
    ]);
    const cases = {
        'xed': 'org.x.editor', 'XED': 'org.x.editor', 'org.x.editor': 'org.x.editor',
        'Code - OSS': 'code-oss', 'gimp-3.0': 'gimp', 'pix': 'org.x.pix',
        'cinnamon-settings': null, 'only-hidden': null, 'env': null, 'python3.12': null, 'flatpak': null,
        'org.unknown.xed': null, '': null, 'xe': null,
    };
    for (const [appId, id] of Object.entries(cases))
        assert(findApp(appId) === id, `the app of '${appId}': ${findApp(appId)}, not ${id}`);
    for (const [name, is] of [['xed', true], ['gimp-3.0', true], ['7zip', true], ['com.7zip', false],
        ['org.gnome.maps', false], ['bash', false], ['python3', false], ['electron-38', false], ['', false]])
        assert(namesProgram(name) === is, `'${name}' names a program: ${!is}`);

    // A class that two apps have names neither, whichever is read first. Hidden entries
    // only count when no app that shows has it.
    const a = entry('app-a', 'a', { wmClass: 'Twin' });
    const b = entry('app-b', 'b', { wmClass: 'twin' });
    const hidden = (e) => ({ ...e, visible: false });
    for (const [list, id] of [
        [[a, b], null], [[hidden(a), b], 'app-b'], [[a, hidden(b)], 'app-a'],
        [[hidden(a), hidden(b)], null], [[hidden(a)], 'app-a'],
    ]) {
        for (const order of [list, [...list].reverse()]) {
            const found = makeAppIndex(order).findApp('Twin');
            assert(found === id, `the class of ${order.map((e) => `${e.id} ${e.visible}`)}: ${found}, not ${id}`);
        }
    }

    const wins = [{ id: 1, app_id: 'xed', title: '' }, { id: 2, app_id: 'foot', title: '' }];
    const key = (appId) => (findApp(appId) ?? appId).toLowerCase();
    assert(runningByApp(wins, key).get('org.x.editor')?.count === 1, 'the pin counts the window');
    assert(taskbarEntries(wins, { pinned: new Set(['org.x.editor']), key }).map((e) => e.id).join() === '2',
        'the taskbar leaves the pinned app to the dock');
    // One group for the windows of one app, whatever they call themselves. Apps that
    // share a class or a program stay apart.
    const grouped = (find, ...ids) => taskbarEntries(ids.map((app_id, id) => ({ id, app_id, title: '' })),
        { group: true, key: (appId) => (find(appId) ?? appId).toLowerCase() }).map((e) => e.wins.length).join();
    assert(grouped(findApp, 'xed', 'foot', 'org.x.editor') === '2,1', 'one button for one app');
    assert(grouped(makeAppIndex([a, b]).findApp, 'Twin', 'app-a', 'app-b') === '1,1,1', 'two apps, two buttons');
    assert(grouped(findApp, 'cinnamon-settings', 'settings-display') === '1,1', 'a shared program names no app');
}

async function runChild() {
    const state = GLib.get_user_state_dir();
    if (!GLib.path_get_basename(state).startsWith('workspace-taskbar-test-'))
        throw new Error('not running in the scratch state dir; refusing to touch real bar state');
    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    const Gdk = (await import('gi://Gdk?version=4.0')).default;
    Gtk.init();
    await checkAppIndex();

    // --- the fake Core, in a process of its own --------------------------------------
    const self = GLib.filename_from_uri(import.meta.url)[0];
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.NONE });
    launcher.setenv('WORKSPACE_TASKBAR_TEST_ROLE', 'core', true);
    const fakeCore = launcher.spawnv([GLib.find_program_in_path('gjs') ?? 'gjs', '-m', self]);
    try {
        const call = (method, args, type = null) => new Promise((resolve, reject) => {
            Gio.DBus.session.call('org.workspacedesktop.Core', '/org/workspacedesktop/Test', 'org.workspacedesktop.Test1', method,
                args, type ? new GLib.VariantType(type) : null, Gio.DBusCallFlags.NONE, 5000, null, (c, r) => {
                    try { resolve(c.call_finish(r)); } catch (e) { reject(e); }
                });
        });
        const setWindows = (list) => call('SetWindows', new GLib.Variant('(s)', [JSON.stringify(list)]));
        const emit = (changed, focus = 0) => call('Emit', new GLib.Variant('(uu)', [changed, focus]));
        const takeReads = async () => (await call('TakeReads', null, '(u)')).deepUnpack()[0];
        const win = (id, app_id, title, extra = {}) => ({ id, app_id, title, focused: false, ...extra });

        const wait = (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            resolve();
            return GLib.SOURCE_REMOVE;
        }));

        // --- a minimal extension context ----------------------------------------------------
        const cleanups = [];
        const kept = [];
        GLib.mkdir_with_parents(GLib.build_filenamev([GLib.get_user_data_dir(), 'applications']), 0o700);
    const dataDir = GLib.build_filenamev([state, 'taskbar-data']);
        GLib.mkdir_with_parents(dataDir, 0o700);
        const ctx = {
            Gtk, Gdk, Gio, GLib,
            dataDir,
            barEdge: 'bottom',
            barSize: 48,
            settings: {},
            timeoutAdd: (ms, cb) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, cb),
            timeoutRemove: (id) => GLib.source_remove(id),
            connect: (obj, sig, cb) => obj.connect(sig, cb),
            // Held as the bar does: a proxy that is garbage collected sends no signals.
            subscribeSignal: (proxy, name, cb) => {
                kept.push(proxy);
                return proxy.connectSignal(name, cb);
            },
            onCleanup: (fn) => cleanups.push(fn),
            onBarChanged: () => {},
            extensionEnabled: () => false,
            launchApp: () => {},
            log: (...a) => print(...a),
            logError: (e, m) => printerr(`${m}: ${e}`),
        };

        let up = false;
        for (let i = 0; i < 50 && !up; i++) {
            try {
                await takeReads();
                up = true;
            } catch (e) {
                await wait(100);
            }
        }
        assert(up, 'the fake core did not come up');
        let windows = [win(1, 'firefox', 'one'), win(2, 'foot', 'two')];
        await setWindows(windows);

        // Both apps have a .desktop file of their name, so the bar reads no others.
        const applications = GLib.build_filenamev([GLib.get_user_data_dir(), 'applications']);
        assert(applications.startsWith(state), `scratch data dir: ${applications}`);
        const install = (id, exec, icon, more = '') => GLib.file_set_contents(
            GLib.build_filenamev([applications, `${id}.desktop`]),
            `[Desktop Entry]\nType=Application\nName=Name of ${id}\nExec=${exec}\nIcon=${icon}\n${more}`);
        for (const id of ['firefox', 'foot']) install(id, 'true', id);
        const listFolder = Gio._LocalFilePrototype.enumerate_children;
        let foldersRead = 0;
        let closeFails = false;
        Gio._LocalFilePrototype.enumerate_children = function (...args) {
            if (this.get_path()?.endsWith('/applications')) foldersRead += 1;
            const list = listFolder.apply(this, args);
            if (!closeFails) return list;
            return {
                next_file: (c) => list.next_file(c),
                close: () => {
                    list.close(null);
                    throw new Error('a test: close failed');
                },
            };
        };

        const { enable } = await import('../extensions/taskbar@workspace/extension.js');
        const { widget: box } = enable(ctx);
        await wait(200);
        assert(foldersRead === 0, 'known apps need no look at the others');
        const children = () => {
            const out = [];
            for (let c = box.get_first_child(); c; c = c.get_next_sibling()) out.push(c);
            return out;
        };
        let first = children();
        assert(first.length === 2, `two windows, two buttons (got ${first.length})`);
        assert(first[0].get_tooltip_text() === 'one', `tooltip: ${first[0].get_tooltip_text()}`);

        // A burst of signals: one read for the burst, at most one more for whatever
        // arrived while it was out, and the same buttons, retitled.
        windows[0].title = 'one, retitled';
        await setWindows(windows);
        await takeReads();
        await emit(20, 1);
        await wait(300);
        const reads = await takeReads();
        assert(reads >= 1 && reads <= 2, `20 Changed + FocusChanged should be one or two reads (got ${reads})`);
        let now = children();
        assert(now.length === 2 && now[0] === first[0] && now[1] === first[1], 'a title change keeps the buttons');
        assert(now[0].get_tooltip_text() === 'one, retitled', `retitled tooltip: ${now[0].get_tooltip_text()}`);

        // A geometry-only change: read, nothing replaced.
        windows[1].geometry = [10, 10, 300, 200];
        await setWindows(windows);
        await emit(1);
        await wait(200);
        now = children();
        assert(now[0] === first[0] && now[1] === first[1], 'a geometry change keeps the buttons');

        // A window closes and another opens: the survivor keeps its button, order follows the list.
        windows = [win(3, 'gimp', 'three'), windows[0]];
        await setWindows(windows);
        await emit(1);
        await wait(200);
        now = children();
        assert(now.length === 2, `two buttons after close+open (got ${now.length})`);
        assert(now[1] === first[0], 'the surviving window keeps its button');
        assert(now[0] !== first[1] && now[0].get_tooltip_text() === 'three', 'the new window is first');

        // The tooltip of an app with several windows is its list, built anew after a change.
        {
            const custom = Gtk.Tooltip.prototype.set_custom;
            let shown = null;
            Gtk.Tooltip.prototype.set_custom = function (w) {
                shown = w;
                custom.call(this, w);
            };
            const hover = (button) => {
                shown = null;
                button.emit('query-tooltip', 0, 0, false, new Gtk.Tooltip());
                if (!shown) return null;
                const texts = [];
                for (let c = shown.get_first_child(); c; c = c.get_next_sibling()) texts.push(c.get_label());
                return texts.join('|');
            };
            // A taskbar of its own, which groups the windows of an app.
            const dir = GLib.build_filenamev([state, 'group-data']);
            GLib.mkdir_with_parents(dir, 0o700);
            GLib.file_set_contents(GLib.build_filenamev([dir, 'settings.json']), '{"group":true}');
            let grouped = null;
            const show = async (list) => {
                await setWindows(list);
                grouped ??= enable({ ...ctx, dataDir: dir }).widget;
                await emit(1);
                await wait(200);
                const button = grouped.get_first_child();
                assert(button && !button.get_next_sibling(), 'one button for one app');
                return button;
            };
            const button = await show([win(5, 'foot', 'shell'), win(6, 'foot', 'editor')]);
            assert(hover(button) === 'shell|editor', `two windows: ${shown && hover(button)}`);
            const list = shown;
            hover(button);
            assert(shown === list, 'unchanged windows keep their list');
            await show([win(5, 'foot', 'shell, retitled'), win(6, 'foot', 'editor')]);
            assert(hover(button) === 'shell, retitled|editor', 'a changed title makes a new list');
            await show([win(5, 'foot', 'shell\neditor')]);
            assert(hover(button) === null, 'one title with a line break is not two windows');
            await show([win(5, 'foot', 'shell'), win(6, 'foot', 'editor')]);
            assert(hover(button) === 'shell|editor', 'and two windows are not one title');
            await show([win(6, 'foot', 'editor')]);
            assert(hover(button) === null, 'one window has the plain tooltip, not a list');
            assert(button.get_tooltip_text() === 'editor', `one window: ${button.get_tooltip_text()}`);
            Gtk.Tooltip.prototype.set_custom = custom;
            await setWindows(windows);
            await emit(1);
            await wait(200);
        }

        // Windows of one app in a list: one line each, whatever their titles hold.
        const { windowList } = await import('../window-list.js');
        const titles = [`${'a long page title '.repeat(20)}- Browser`, 'two\nlines\u2028here', '漢'.repeat(200)];
        const list = windowList(Gtk, titles);
        const lines = [];
        for (let c = list.get_first_child(); c; c = c.get_next_sibling()) lines.push(c);
        const width = (line) => line.measure(Gtk.Orientation.HORIZONTAL, -1)[1];
        assert(lines.length === 3 && lines.every((l) => l.get_layout().get_line_count() === 1), 'one line for each window');
        assert(lines.every((l) => width(l) <= width(windowList(Gtk, ['m'.repeat(80)]).get_first_child())),
            'a long title does not widen the list');
        assert(lines[0].get_layout().is_ellipsized() === false || lines[0].get_ellipsize() === 2, 'cut in the middle');

        // The pinned dock: window changes redraw indicators, never the pins.
        const dockDir = GLib.build_filenamev([state, 'dock-data']);
        GLib.mkdir_with_parents(dockDir, 0o700);
        GLib.file_set_contents(GLib.build_filenamev([dockDir, 'pins.json']),
            JSON.stringify([{ kind: 'app', app: 'gimp' }]));
        const dock = await import('../extensions/pinned-dock@workspace/extension.js');
        const { widget: dockBox } = dock.enable({ ...ctx, dataDir: dockDir });
        await wait(200);
        const pin = dockBox.get_first_child();
        assert(pin && !pin.get_next_sibling(), 'one pin, one button');
        windows[0].title = 'three, retitled';
        await setWindows(windows);
        await emit(3, 3);
        await wait(200);
        assert(dockBox.get_first_child() === pin, 'a title change keeps the pin button');
        windows = [windows[1]];
        await setWindows(windows);
        await emit(1);
        await wait(200);
        assert(dockBox.get_first_child() === pin, 'its app closing keeps the pin button');

        // A pinned file shows its cached thumbnail, but not one with too many pixels.
        {
            const { default: GdkPixbuf } = await import('gi://GdkPixbuf?version=2.0');
            const files = [
                ['small', 200, 'large'], ['only-512', 512, 'x-large'], ['huge', 2000, 'large'],
            ].map(([name, px, folder]) => {
                const cache = GLib.build_filenamev([GLib.get_user_cache_dir(), 'thumbnails', folder]);
                assert(cache.startsWith(state), `scratch cache: ${cache}`);
                GLib.mkdir_with_parents(cache, 0o700);
                const path = GLib.build_filenamev([state, `${name}.pdf`]);
                GLib.file_set_contents(path, name);
                const file = Gio.File.new_for_path(path);
                const mtime = file.query_info('time::modified', Gio.FileQueryInfoFlags.NONE, null)
                    .get_attribute_uint64('time::modified');
                const picture = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, px, px);
                picture.fill(0x3584e4ff);
                picture.savev(GLib.build_filenamev([cache,
                    `${GLib.compute_checksum_for_string(GLib.ChecksumType.MD5, file.get_uri(), -1)}.png`]),
                'png', ['tEXt::Thumb::URI', 'tEXt::Thumb::MTime'], [file.get_uri(), `${mtime}`]);
                const known = file.query_info('thumbnail::*', Gio.FileQueryInfoFlags.NONE, null);
                assert(known.get_attribute_boolean(`thumbnail::is-valid-${folder.replace('-', '')}`), `${name}: a valid thumbnail`);
                return { kind: 'file', path };
            });
            const dir = GLib.build_filenamev([state, 'dock-files']);
            GLib.mkdir_with_parents(dir, 0o700);
            GLib.file_set_contents(GLib.build_filenamev([dir, 'pins.json']), JSON.stringify(files));
            const { widget: row } = dock.enable({ ...ctx, dataDir: dir });
            const image = (w) => {
                if (w instanceof Gtk.Image) return w;
                for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
                    const found = image(c);
                    if (found) return found;
                }
                return null;
            };
            const icons = () => {
                const all = [];
                for (let b = row.get_first_child(); b; b = b.get_next_sibling()) all.push(image(b)?.get_gicon());
                return all;
            };
            for (let i = 0; i < 60 && !icons().slice(0, 2).every((g) => g instanceof Gdk.Texture); i++) await wait(50);
            await wait(200); // the third one must not come
            const [small, only512, huge] = icons();
            assert(small instanceof Gdk.Texture && small.get_width() === 200, `the thumbnail: ${small}`);
            assert(only512 instanceof Gdk.Texture && only512.get_width() === 512, `the 512 px one: ${only512}`);
            assert(huge instanceof Gio.ThemedIcon, `too large, so the icon of its type: ${huge}`);

            // Unpinned and pinned again while the question about the file runs: the
            // new pin asks again, and the old answer paints nothing.
            const ask = Gio._LocalFilePrototype.query_info_async;
            const answers = [];
            Gio._LocalFilePrototype.query_info_async = function (what, flags, priority, cancel, done) {
                const held = this.get_path() === files[0].path;
                ask.call(this, what, flags, priority, cancel,
                    held ? (f, res) => answers.push(() => done(f, res)) : done);
            };
            const until = async (ready, what) => {
                for (let i = 0; i < 60 && !ready(); i++) await wait(50);
                assert(ready(), what);
            };
            const pinsFile = GLib.build_filenamev([dir, 'pins.json']);
            GLib.file_set_contents(pinsFile, '[]');
            await until(() => !row.get_first_child(), 'no pins left');
            GLib.file_set_contents(pinsFile, JSON.stringify([files[0]]));
            await until(() => answers.length === 1, 'the first question');
            GLib.file_set_contents(pinsFile, '[]');
            await until(() => !row.get_first_child(), 'unpinned');
            GLib.file_set_contents(pinsFile, JSON.stringify([files[0]]));
            await until(() => answers.length === 2, 'the new pin asks again');
            answers[0]();
            await wait(200);
            assert(icons()[0] instanceof Gio.ThemedIcon, `the old answer painted ${icons()[0]}`);
            answers[1]();
            await until(() => icons()[0] instanceof Gdk.Texture, 'the new answer paints');
            Gio._LocalFilePrototype.query_info_async = ask;
        }

        // With `titles`: every window has a button with its name, all equally wide. The
        // focused one is marked, and a click on it minimises its window.
        {
            const dir = GLib.build_filenamev([state, 'titles-data']);
            GLib.mkdir_with_parents(dir, 0o700);
            const takeCalls = async () => (await call('TakeCalls', null, '(s)')).deepUnpack()[0];
            const open = async (extra) => {
                const { widget } = enable({ ...ctx, dataDir: dir, barFill: true, extensionEnabled: () => true, settings: { titles: true }, ...extra });
                await wait(300);
                return widget;
            };
            const list = (w) => {
                const out = [];
                for (let c = w.get_first_child(); c; c = c.get_next_sibling()) out.push(c);
                return out;
            };
            const show = async () => {
                await setWindows(windows);
                await emit(1);
                await wait(300);
            };
            // The dock on this bar has a pin for gimp. Its window gets a button too.
            GLib.mkdir_with_parents(GLib.build_filenamev([state, 'workspace', 'bar', 'pinned-dock@workspace']), 0o700);
            GLib.file_set_contents(GLib.build_filenamev([state, 'workspace', 'bar', 'pinned-dock@workspace', 'pins.json']),
                JSON.stringify([{ kind: 'app', app: 'gimp' }]));
            // The file picker over one of them gets none.
            windows = [win(1, 'foot', 'a'), win(2, 'foot', 'A name that is much too long for one button', { focused: true }),
                win(3, 'gimp', 'c', { states: ['minimized'] }),
                win(4, 'org.workspacedesktop.Picker', 'Open', { states: ['floating', 'dialog'] })];
            await setWindows(windows);
            const names = await open();
            const before = list(names);
            assert(before.length === 3, `a button per window (got ${before.length})`);
            const text = (btn) => btn.get_child().get_first_child().get_next_sibling().get_last_child();
            const wide = () => list(names).map((b) => b.measure(Gtk.Orientation.HORIZONTAL, -1).slice(0, 2).join('/')).join(' ');
            const widths = wide();
            assert(new Set(widths.split(' ')).size === 1, `equally wide: ${widths}`);
            const [min, natural] = widths.split(' ')[0].split('/').map(Number);
            assert(min <= 48 && natural >= 120 && natural <= 220, `width ${min} to ${natural}`);
            assert(before.map((b) => b.has_css_class('taskbar-focused')).join() === 'false,true,false', 'the focused one is marked');
            assert(before[2].has_css_class('taskbar-minimized') && before[2].get_opacity() === 1, 'a minimised name stays readable');

            await takeCalls();
            for (const btn of before) btn.emit('clicked');
            await wait(200);
            assert(await takeCalls() === 'activate 1, minimized true 2, activate 3', 'what the clicks ask for');

            // The press takes the focus from the window, and its click comes after that. A
            // press that ends beside the button has none, and the next click is no part of it.
            const press = (name, ...args) => {
                const all = before[1].observe_controllers();
                for (let i = 0; i < all.get_n_items(); i++)
                    if (all.get_item(i) instanceof Gtk.GestureClick) all.get_item(i).emit(name, ...args);
            };
            const focus = async (on) => {
                windows[1].focused = on;
                await show();
            };
            const clicks = [];
            for (const inside of [true, false]) {
                await focus(true);
                press('pressed', 1, 1, 1);
                await focus(false);
                press('end', null);
                if (!inside) await wait(100);
                before[1].emit('clicked');
                await wait(200);
                clicks.push(await takeCalls());
            }
            assert(clicks.join() === 'minimized true 2,activate 2', `clicks after a press: ${clicks}`);
            await focus(true);

            windows[0].title = 'A new name,\nlonger than the old one';
            await show();
            const after = list(names);
            assert(after.length === 3 && after.every((b, i) => b === before[i]), 'a new name keeps the buttons');
            assert(text(after[0]).get_text() === 'A new name, longer than the old one', `name: ${text(after[0]).get_text()}`);
            assert(wide() === widths, 'a new name moves nothing');

            // On a full bar a button shows its icon only, before the name is a letter or two.
            const shown = async (width) => {
                const bar = new Gtk.Window({ child: names, default_width: width, default_height: 48 });
                bar.present();
                await wait(300);
                const seen = list(names).map((b) => text(b).visible).join();
                bar.child = null;
                bar.destroy();
                return seen;
            };
            const [narrow, roomy] = [await shown(240), await shown(330)];
            assert(narrow === 'false,false,false' && roomy === 'true,true,true', `names with little room: ${narrow}, with more: ${roomy}`);

            for (const extra of [{ barEdge: 'left' }, { barFill: false }]) {
                const icons = list(await open(extra));
                assert(icons.length === 1 && !icons[0].has_css_class('taskbar-named'), `icons with ${JSON.stringify(extra)}`);
            }
        }

        // The two on one bar: the same marks, also when the dock's own file has old
        // ones, and a choice in the taskbar's menu counts for both.
        {
            const barState = GLib.build_filenamev([state, 'workspace', 'bar']);
            const both = {
                ...ctx,
                barEdge: 'left',
                settings: { indicators: { position: 'left', focused: 'dots', running: 'dots' } },
                extensionEnabled: () => true,
            };
            const dirs = {};
            for (const uuid of ['taskbar@workspace', 'pinned-dock@workspace']) {
                dirs[uuid] = GLib.build_filenamev([barState, uuid]);
                GLib.mkdir_with_parents(dirs[uuid], 0o700);
            }
            const dockFile = GLib.build_filenamev([dirs['pinned-dock@workspace'], 'settings.json']);
            const taskbarFile = GLib.build_filenamev([dirs['taskbar@workspace'], 'settings.json']);
            const readJson = (file) => JSON.parse(new TextDecoder().decode(GLib.file_get_contents(file)[1]));
            GLib.file_set_contents(dockFile, JSON.stringify(
                { reverse: false, indicators: { position: 'bottom', focused: 'solid', running: 'dots' } }));
            GLib.file_set_contents(GLib.build_filenamev([dirs['pinned-dock@workspace'], 'pins.json']),
                JSON.stringify([{ kind: 'app', app: 'gimp' }]));
            windows = [win(3, 'gimp', 'three'), win(2, 'foot', 'two')];
            await setWindows(windows);
            const pinned = dock.enable({ ...both, dataDir: dirs['pinned-dock@workspace'] });
            const bar = enable({ ...both, dataDir: dirs['taskbar@workspace'] });
            await wait(300);
            const marks = () => [pinned.widget, bar.widget].map((w) => {
                const st = w.get_first_child().get_child().get_last_child().indicatorState();
                assert(st.running, 'the app runs');
                return `${st.position} ${st.styleFocused} ${st.styleRunning}`;
            }).join(', ');
            const menu = (part, label) => part.contextMenu(1e6, 1e6).find((e) => e.label === label);
            assert(marks() === 'left dots dots, left dots dots', `marks: ${marks()}`);
            // One icon for each app beside the pinned ones, until the user says otherwise.
            const icons = async (list) => {
                windows = list;
                await setWindows(windows);
                await emit(1);
                await wait(200);
                let n = 0;
                for (let c = bar.widget.get_first_child(); c; c = c.get_next_sibling()) n += 1;
                return n;
            };
            const two = [...windows, win(4, 'foot', 'another')];
            assert(menu(bar, 'Group windows').checked && await icons(two) === 1, 'one icon for two windows');
            menu(bar, 'Group windows').activate();
            assert(await icons(two) === 2 && readJson(taskbarFile).group === false, 'a choice in the menu counts');
            menu(bar, 'Group windows').activate();
            await icons(two.slice(0, 2));
            menu(bar, 'Reverse order').activate();
            assert(Object.keys(readJson(taskbarFile).indicators).length === 0, 'only a choice is saved');
            menu(bar, 'Indicators').choices.find((c) => c.label === 'Right').activate();
            menu(bar, 'Focused style').choices.find((c) => c.label === 'Pill').activate();
            assert(JSON.stringify(readJson(taskbarFile).indicators) === '{"position":"right","focused":"pill"}',
                `saved: ${JSON.stringify(readJson(taskbarFile))}`);
            await wait(200);
            assert(marks() === 'right pill dots, right pill dots', `marks after a choice: ${marks()}`);
            // The list of an app's windows opens away from the edge and stays long
            // enough for the pointer to reach it.
            {
                const window = new Gtk.Window({ child: pinned.widget });
                window.present();
                const pin = pinned.widget.get_first_child();
                const all = pin.observe_controllers();
                const motion = [...Array(all.get_n_items()).keys()].map((i) => all.get_item(i))
                    .filter((c) => c instanceof Gtk.EventControllerMotion);
                assert(motion.some((c) => c.propagation_limit === Gtk.PropagationLimit.NONE),
                    'the icon knows of the pointer over its list');
                const point = (name) => motion.forEach((c) => c.emit(name, ...(name === 'enter' ? [1, 1] : [])));
                point('enter');
                await wait(450);
                const list = pin._hoverPop;
                assert(list?.get_position() === Gtk.PositionType.RIGHT, `the list opens at ${list?.get_position()}`);
                point('leave');
                await wait(120);
                point('enter');
                await wait(400);
                assert(pin._hoverPop === list && list.visible, 'the list waits for the pointer');
                assert(!pin.has_tooltip, 'no label over the list');
                point('leave');
                await wait(400);
                assert(!pin._hoverPop && !list.get_parent() && pin.has_tooltip, 'and closes without it');
                window.child = null;
                window.destroy();
            }
            menu(pinned, 'Reverse order').activate();
            assert(!('indicators' in readJson(dockFile)), 'the dock saves no marks');
        }

        // An app is installed while its window is open: the button picks up the
        // icon from the new .desktop entry without being rebuilt.
        const appsDir = GLib.build_filenamev([GLib.get_user_data_dir(), 'applications']);
        assert(appsDir.startsWith(state), `scratch data dir: ${appsDir}`);
        windows = [win(5, 'org.workspacedesktop.TestApp', 'five')];
        await setWindows(windows);
        await emit(1);
        await wait(300);
        const appBtn = box.get_first_child();
        const iconOf = (btn) => btn.get_child().get_child().get_gicon()?.to_string() ?? '';
        assert(!iconOf(appBtn).includes('workspace-test-icon'), `icon before install: ${iconOf(appBtn)}`);
        GLib.file_set_contents(GLib.build_filenamev([appsDir, 'org.workspacedesktop.TestApp.desktop']),
            '[Desktop Entry]\nType=Application\nName=Test\nExec=true\nIcon=workspace-test-icon\n');
        let installed = false;
        for (let i = 0; i < 40 && !installed; i++) {
            await wait(100);
            installed = iconOf(box.get_first_child()).includes('workspace-test-icon');
        }
        assert(installed, `icon after install: ${iconOf(box.get_first_child())}`);
        assert(box.get_first_child() === appBtn, 'the install keeps the button');

        // A GTK 3 app sends the name of its program: it has the icon of its .desktop
        // file, and its window belongs to the pin of that file.
        {
            const until = async (ready, what) => {
                for (let i = 0; i < 60 && !ready(); i++) await wait(50);
                assert(ready(), what());
            };
            // GIO leaves out an app whose program is not there.
            const editor = GLib.build_filenamev([state, 'workspace-test-editor']);
            GLib.file_set_contents(editor, '#!/bin/sh\n');
            GLib.chmod(editor, 0o755);
            install('org.workspacedesktop.TestEditor', `${editor} %U`, 'workspace-editor-icon');
            install('org.workspacedesktop.TestClass', '/bin/true', 'workspace-class-icon', 'StartupWMClass=Workspace Test\n');
            const dirs = ['pinned-dock@workspace', 'taskbar@workspace'].map((uuid) =>
                GLib.build_filenamev([state, 'workspace', 'bar', uuid]));
            GLib.file_set_contents(GLib.build_filenamev([dirs[0], 'pins.json']), JSON.stringify([
                { kind: 'app', app: 'org.workspacedesktop.TestEditor' }, { kind: 'app', app: 'Workspace Test' }]));
            windows = [win(6, 'workspace-test-editor', 'six'), win(7, 'Workspace Test', 'seven'), win(8, 'foot', 'eight')];
            await setWindows(windows);
            await emit(1);
            const launched = [];
            const both = {
                ...ctx, extensionEnabled: () => true, launchApp: (info) => launched.push(info.get_id()),
            };
            const { widget: pins, contextMenu: pinMenu } = dock.enable({ ...both, dataDir: dirs[0] });
            const { widget: others, contextMenu } = enable({ ...both, dataDir: dirs[1] });
            const row = (w) => {
                const out = [];
                for (let c = w.get_first_child(); c; c = c.get_next_sibling()) out.push(c);
                return out;
            };
            const icons = () => row(box).map(iconOf).join(', ');
            await until(() => /editor-icon.*class-icon/.test(icons()), () => `icons: ${icons()}`);
            const running = () => row(pins).map((b) => b.get_child().get_last_child().indicatorState().running).join();
            await until(() => running() === 'true,true', () => `the pins of the open apps: ${running()}`);
            await until(() => row(others).length === 1, () => `beside the dock: ${row(others).length} instead of foot alone`);

            // Only a look: a program can take any name, so a click starts nothing but
            // the .desktop file the pin names.
            for (const pin of row(pins)) pin.emit('clicked');
            await wait(200);
            windows = [];
            await setWindows(windows);
            await emit(1);
            await until(() => running() === 'false,false', () => `after closing: ${running()}`);
            for (const pin of row(pins)) pin.emit('clicked');
            await wait(200);
            assert(launched.join() === 'org.workspacedesktop.TestEditor.desktop', `started: ${launched}`);

            // Once read, the folders are read again only when an app changes.
            foldersRead = 0;
            windows = [win(9, 'workspace-unknown', 'nine')];
            await setWindows(windows);
            await emit(1);
            await wait(300);
            assert(foldersRead === 0, `an unknown window made it read ${foldersRead} folders`);

            // "Pin ..." for a window that has the name of an app's program. The pin starts
            // the window's own program, so it is called as the app only if that is the
            // app's. Here gjs under another name plays both.
            const programs = [];
            const run = (folder, name = 'workspace-pin-editor') => {
                const path = GLib.build_filenamev([state, folder, name]);
                GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o700);
                Gio.File.new_for_path(GLib.find_program_in_path('gjs')).copy(
                    Gio.File.new_for_path(path), Gio.FileCopyFlags.NONE, null, null);
                const p = Gio.Subprocess.new([path, '-c', 'new imports.gi.GLib.MainLoop(null, false).run()'],
                    Gio.SubprocessFlags.NONE);
                programs.push(p);
                return { path, pid: Number(p.get_identifier()) };
            };
            try {
                const [real, twin, other] = [run('real'), run('twin'), run('other', 'workspace-other')];
                // The Exec line has the name of a link in PATH.
                const bin = GLib.build_filenamev([state, 'bin']);
                GLib.mkdir_with_parents(bin, 0o700);
                Gio.File.new_for_path(`${bin}/workspace-pin-editor`).make_symbolic_link(
                    '../real/./workspace-pin-editor', null);
                GLib.setenv('PATH', `${bin}:${GLib.getenv('PATH')}`, true);

                // Two files that do not count must not hold up or hide the others.
                const names = GLib.build_filenamev([applications, 'workspace-names']);
                GLib.mkdir_with_parents(names, 0o700);
                const text = (n, more = '') => `[Desktop Entry]\nType=Application\nName=${n}\nExec=true\n`
                    + `StartupWMClass=Workspace ${n}\n${more}`;
                Gio.File.new_for_uri(`${Gio.File.new_for_path(names).get_uri()}/%FF.desktop`).replace_contents(
                    text('Bad'), null, false, Gio.FileCreateFlags.NONE, null);
                const ids = [...Array(20).keys()].map((n) => `Name${n}`);
                for (const n of ids) GLib.file_set_contents(`${names}/${n}.desktop`, text(n));
                GLib.file_set_contents(`${names}/huge.desktop`, text('Huge', `Comment=${'x'.repeat(128 * 1024)}\n`));
                install('org.workspacedesktop.PinEditor', 'workspace-pin-editor %U', 'workspace-pin-icon');
                install('org.workspacedesktop.PinWeb', 'workspace-pin-editor --app=web', 'workspace-web-icon',
                    'StartupWMClass=Workspace Web\nNoDisplay=true\n');

                const { pinAppInfo, pinAppKey, windowAppInfo, windowKeys } = await import('../appinfo.js');
                const known = (id) => windowAppInfo(id)?.get_id();
                // GIO would look for the program of each app, wherever that is.
                const { new_from_filename: load } = Gio.DesktopAppInfo;
                let loaded = 0;
                Gio.DesktopAppInfo.new_from_filename = (path) => {
                    loaded += 1;
                    return load(path);
                };
                await until(() => known('workspace-pin-editor') === 'org.workspacedesktop.PinEditor.desktop',
                    () => `the app of the program: ${known('workspace-pin-editor')}`);
                const missing = ids.filter((n) => known(`Workspace ${n}`) !== `workspace-names-${n}.desktop`);
                assert(missing.length === 0, `after a name that is not UTF-8: no ${missing}`);
                assert(!known('Workspace Huge'), 'a huge file is not read');
                Gio.DesktopAppInfo.new_from_filename = load;
                assert(!loaded, `GIO loaded ${loaded} files for the index`);

                // A pin of another program does not get the windows of an app whose id differs
                // from its own only in case. Without such an app, case does not matter.
                const pinOf = (app, exec) => ({ kind: 'app', app, ...exec && { exec } });
                const foreign = pinOf('Firefox', other.path);
                const editorPin = pinOf('workspace-pin-editor', real.path);
                const editorKey = 'org.workspacedesktop.pineditor';
                for (const [list, name, pid, key] of [
                    [[foreign], 'firefox', undefined, 'firefox'],
                    [[foreign], 'Firefox', other.pid, 'pin:Firefox'],
                    [[pinOf('firefox'), foreign], 'firefox', undefined, 'firefox'],
                    [[pinOf('firefox'), foreign], 'Firefox', other.pid, 'pin:Firefox'],
                    [[pinOf('MyOwnApp')], 'myownapp', undefined, 'pin:MyOwnApp'],
                    [[pinOf('MyOwnApp')], '', undefined, ''],
                    [[editorPin], 'workspace-pin-editor', real.pid, editorKey],
                    [[editorPin], 'workspace-pin-editor', other.pid, 'workspace-pin-editor'],
                    [[pinOf('Workspace-Pin-Editor', other.path)], 'workspace-pin-editor', real.pid, editorKey],
                    [[pinOf('Workspace-Pin-Editor', other.path)], 'workspace-pin-editor', other.pid,
                        'pin:Workspace-Pin-Editor'],
                ]) {
                    const got = windowKeys(list)(name, { id: 30, app_id: name, pid });
                    assert(got === key, `'${name}' of ${pid} beside ${JSON.stringify(list)}: ${got}, not ${key}`);
                }
                assert(pinAppKey(pinOf('firefox')) !== pinAppKey(foreign), 'two pins, two keys');

                const window = new Gtk.Window({ child: others, default_width: 300, default_height: 300 });
                window.present();
                const saved = () => JSON.parse(new TextDecoder().decode(
                    GLib.file_get_contents(GLib.build_filenamev([dirs[0], 'pins.json']))[1]));
                const first = () => row(pins)[0];
                const menuOf = (w, menu) => {
                    const [, r] = row(w)[0].compute_bounds(w);
                    return menu(r.get_x() + r.get_width() / 2, r.get_y() + r.get_height() / 2);
                };
                for (const [appId, { path, pid }, name, icon] of [
                    ['workspace-pin-editor', real, 'Name of org.workspacedesktop.PinEditor', 'workspace-pin-icon'],
                    ['workspace-pin-editor', twin, 'workspace-pin-editor', 'application-x-executable'],
                    ['workspace-pin-editor', other, 'workspace-pin-editor', 'application-x-executable'],
                    // The same program, but the app is what an option makes of it.
                    ['Workspace Web', real, 'Workspace Web', 'application-x-executable'],
                ]) {
                    const what = `${appId} from ${path}`;
                    GLib.file_set_contents(GLib.build_filenamev([dirs[0], 'pins.json']), '[]');
                    windows = [win(10, appId, 'ten', { pid })];
                    await setWindows(windows);
                    await emit(1);
                    await until(() => !first() && row(others).length === 1, () => `${what}: no pin, one window`);
                    const pin = () => menuOf(others, contextMenu).find((e) => e.id?.startsWith('pin:'));
                    // The menu looks for no program, not even the first time. A drive may not answer.
                    const asked = [];
                    const spied = ['file_test', 'find_program_in_path', 'file_read_link'].map((f) => [f, GLib[f]]);
                    for (const [f, real] of spied) {
                        GLib[f] = (file, ...rest) => {
                            asked.push(file);
                            return real(file, ...rest);
                        };
                    }
                    await until(pin, () => `${what}: its menu`);
                    for (const [f, real] of spied) GLib[f] = real;
                    const looked = asked.filter((f) => !f.startsWith('/proc/') && !['gnome-software', 'bazaar'].includes(f));
                    assert(!looked.length, `${what}: the menu looked for ${looked}`);
                    assert(pin().label === `Pin ${name}`, `${what}: ${pin().label}`);
                    pin().activate();
                    assert(JSON.stringify(saved()) === JSON.stringify([{ kind: 'app', app: appId, exec: path }]),
                        `${what}: saved ${JSON.stringify(saved())}`);
                    await until(() => first(), () => `${what}: a pin`);
                    assert(first().get_tooltip_text() === name, `${what}: called ${first().get_tooltip_text()}`);
                    const shown = first().get_child().get_child().get_gicon().to_string();
                    assert(shown.includes(icon) && !shown.includes(appId), `${what}: icon ${shown}`);
                    // Whatever it is called, it is the pin of this window.
                    await until(() => running() === 'true' && row(others).length === 0,
                        () => `${what}: runs ${running()}, ${row(others).length} beside the dock`);
                }
                // An app with a .desktop file of its own has its name without the program.
                {
                    windows = [win(12, 'foot', 'twelve', { pid: other.pid })];
                    await setWindows(windows);
                    await emit(1);
                    const label = () => menuOf(others, contextMenu).find((e) => e.id === 'pin:foot')?.label;
                    await until(() => row(others).length === 1 && label(), () => 'the menu of foot');
                    const { file_read_link: readLink } = GLib;
                    const read = [];
                    GLib.file_read_link = (path) => {
                        read.push(path);
                        return readLink(path);
                    };
                    assert(label() === 'Pin Name of foot' && !read.length, `${label()} after reading ${read}`);
                    GLib.file_read_link = readLink;
                }
                // A window that only calls itself like the app's program is not the app's. It is
                // when its file has the same name, as behind a start script in another folder (with
                // NixOS's change to it), when nobody knows its program, as for X11, or when that
                // only runs a script.
                const script = Gio.Subprocess.new([GLib.find_program_in_path('gjs'), '-c',
                    'new imports.gi.GLib.MainLoop(null, false).run()'], Gio.SubprocessFlags.NONE);
                programs.push(script);
                const appId = 'workspace-pin-editor';
                const theirs = win(24, appId, 'theirs', { pid: other.pid });
                windows = [win(21, appId, 'real', { pid: real.pid }), theirs,
                    win(22, appId, 'script', { pid: Number(script.get_identifier()) }), win(23, appId, 'unknown'),
                    win(25, appId, 'x11', { pid: run('x11', 'xwayland-satellite').pid }),
                    win(26, appId, 'same file name', { pid: twin.pid }),
                    win(27, appId, 'nixos', { pid: run('nixos', `.${appId}-wrapped`).pid }),
                    win(28, appId, 'x11 on nixos', { pid: run('nixos', '.xwayland-satellite-wrapped').pid })];
                GLib.file_set_contents(GLib.build_filenamev([dirs[0], 'pins.json']), '[]');
                await setWindows(windows);
                await emit(1);
                const buttons = () => row(others).map((b) => b.get_tooltip_text()).join();
                await until(() => !first() && row(others).length === 2, () => `one group and one window: ${buttons()}`);
                // The links are read once, not for a window that moves.
                const links = [];
                const { file_read_link: readLink, find_program_in_path: findProgram } = GLib;
                GLib.file_read_link = (path) => {
                    links.push(path);
                    return readLink(path);
                };
                GLib.find_program_in_path = (name) => {
                    links.push(name);
                    return findProgram(name);
                };
                GLib.file_set_contents(GLib.build_filenamev([dirs[0], 'pins.json']), JSON.stringify([
                    { kind: 'app', app: 'org.workspacedesktop.PinEditor' }, { kind: 'app', app: 'other', exec: other.path },
                    { kind: 'app', app: 'workspace-pin-editor', exec: real.path }]));
                await until(() => running() === 'true,false,true' && buttons() === 'theirs',
                    () => `the other's window: ${running()}, ${buttons()}`);
                for (const x of [1, 2, 3]) {
                    theirs.geometry = [x, 0, 100, 100];
                    await setWindows(windows);
                    await emit(1);
                    await wait(60);
                }
                assert(!links.some((l) => l.startsWith('/proc/') || l === appId), `looked up again: ${links}`);
                GLib.file_read_link = readLink;
                GLib.find_program_in_path = findProgram;
                window.child = null;
                window.child = pins;
                await call('TakeCalls', null, '(s)');
                const quit = () => menuOf(pins, pinMenu).find((e) => e.label?.startsWith('Quit '));
                await until(quit, () => 'the menu of the pin');
                quit().activate();
                await wait(200);
                const closed = (await call('TakeCalls', null, '(s)')).deepUnpack()[0];
                assert(closed === 'close 21, close 22, close 23, close 25, close 26, close 27, close 28', `Quit closes: ${closed}`);
                window.child = null;
                window.destroy();

                // A relative folder in PATH gives no path to compare with.
                install('org.workspacedesktop.Relative', 'gjs', 'x', 'StartupWMClass=Workspace Relative\n');
                GLib.find_program_in_path = (name) => findProgram(name)?.slice(1) ?? null;
                await until(() => known('Workspace Relative'), () => 'the app from a relative folder');
                assert(!pinAppInfo(pinOf('Workspace Relative', readLink('/proc/self/exe'))), 'a relative path is not looked up from /');
                GLib.find_program_in_path = findProgram;

                // What was looked up counts until the apps change.
                GLib.file_set_contents(GLib.build_filenamev([dirs[0], 'pins.json']),
                    JSON.stringify([{ kind: 'app', app: appId, exec: twin.path }]));
                await until(() => row(pins).length === 1 && first().get_tooltip_text() === appId, () => 'the pin of the twin');
                GLib.unlink(`${bin}/workspace-pin-editor`);
                Gio.File.new_for_path(`${bin}/workspace-pin-editor`).make_symbolic_link(twin.path, null);
                install('org.workspacedesktop.Another', 'true', 'x');
                await until(() => first().get_tooltip_text() === 'Name of org.workspacedesktop.PinEditor',
                    () => `the twin is the app's program now: ${first().get_tooltip_text()}`);
                GLib.file_set_contents(GLib.build_filenamev([dirs[0], 'pins.json']), '[]');
                await until(() => !first(), () => 'no pin before the next part');

                // After an error while the .desktop files are read, what was known stays, and
                // the next change reads them again.
                const systemDirs = GLib.get_system_data_dirs;
                let failed = false;
                GLib.get_system_data_dirs = () => {
                    failed = true;
                    throw new Error('a test: no folders');
                };
                install('org.workspacedesktop.Late', 'workspace-pin-editor', 'x', 'StartupWMClass=Workspace Late\n');
                await until(() => known('Workspace Late') || failed, () => 'the folders are read again');
                await wait(100);
                assert(known('Workspace Name1') && !known('Workspace Late'), 'the index from before the error');
                GLib.get_system_data_dirs = systemDirs;
                closeFails = true;
                install('org.workspacedesktop.Other', 'true', 'x');

                // A pin's app opens its window before the bar knows that it is its app's:
                // here because two entries start its program. The spinner goes once it does.
                const spins = () => {
                    const look = (w) => w instanceof Gtk.Spinner
                        || row(w).some(look);
                    return look(pins);
                };
                GLib.file_set_contents(GLib.build_filenamev([dirs[0], 'pins.json']),
                    JSON.stringify([{ kind: 'app', app: 'org.workspacedesktop.PinEditor' }]));
                windows = [];
                await setWindows(windows);
                await emit(1);
                await until(() => running() === 'false' && first().get_tooltip_text() === 'Name of org.workspacedesktop.PinEditor',
                    () => `the pin of the closed app: ${running()}`);
                await until(() => known('Workspace Late') && !known('workspace-pin-editor'), () => 'two apps for one program');
                first().emit('clicked');
                await until(spins, () => 'a spinner after the click');
                windows = [win(11, 'workspace-pin-editor', 'eleven')];
                await setWindows(windows);
                await emit(1);
                await wait(300);
                assert(spins() && running() === 'false', 'a window of nobody ends no spinner');
                GLib.unlink(GLib.build_filenamev([applications, 'org.workspacedesktop.Late.desktop']));
                await until(() => running() === 'true', () => 'the window belongs to the pin');
                await wait(100);
                assert(!spins(), 'the spinner stays beside the dot');
                closeFails = false;
            } finally {
                for (const p of programs) p.force_exit();
            }
        }

        for (const fn of cleanups) fn();
        print('taskbar.test.gjs: all assertions passed');
    } finally {
        // Only the fake core this test started, by its own handle.
        fakeCore.force_exit();
    }
}
