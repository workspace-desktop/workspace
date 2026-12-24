// Runtime quarantine on a private bus and headless Broadway display. A guarded
// timeout outlasts its interval, so it is always due. Quarantine must still remove
// every mounted copy and free its tracked sources after the callback returns.
// Run with GTK_A11Y=none, GIO_USE_VFS=local and a bogus WAYLAND_DISPLAY:
// dbus-run-session -- gjs -m desktop/workspace-bar/tests/quarantine.test.gjs
// Without gtk4-broadwayd this test exits 77.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_QUARANTINE_TEST_CHILD';
if (!GLib.getenv(CHILD)) {
    // GLib reads the XDG dirs once per process and the bar computes its roots at
    // import, so the test runs again in a child with scratch dirs and its own
    // broadway display.
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: quarantine.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('workspace-quarantine-XXXXXX');
    for (const d of ['runtime', 'state', 'data/workspace/bar/extensions', 'config', 'extra'])
        GLib.mkdir_with_parents(`${scratch}/${d}`, 0o700);
    // --unixsocket replaces broadwayd's HTTP listener, which otherwise binds port
    // 8080+N on every interface. The GDK client socket goes to XDG_RUNTIME_DIR.
    const launcher = new Gio.SubprocessLauncher({
        flags: Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE,
    });
    launcher.setenv('XDG_RUNTIME_DIR', `${scratch}/runtime`, true);
    let display = null;
    let server = null;
    for (let i = 0; i < 5 && !server; i++) {
        display = `:${40 + Math.floor(Math.random() * 400)}`;
        const s = launcher.spawnv([broadwayd, '--unixsocket', `${scratch}/runtime/http-${i}.sock`, display]);
        // The socket's name counts one up from the display's.
        const socket = `${scratch}/runtime/broadway${Number(display.slice(1)) + 1}.socket`;
        for (let n = 0; n < 50 && !GLib.file_test(socket, GLib.FileTest.EXISTS); n++) GLib.usleep(20 * 1000);
        while (GLib.MainContext.default().iteration(false)) { /* drain */ }
        if (s.get_identifier() !== null) server = s;
        else s.wait(null);
    }
    if (!server) throw new Error('could not start gtk4-broadwayd');
    try {
        let env = GLib.get_environ();
        for (const [k, v] of [
            [CHILD, '1'], ['GIO_USE_VFS', 'local'], ['GTK_A11Y', 'none'],
            ['XDG_RUNTIME_DIR', `${scratch}/runtime`], ['XDG_STATE_HOME', `${scratch}/state`],
            ['XDG_DATA_HOME', `${scratch}/data`], ['XDG_CONFIG_HOME', `${scratch}/config`],
            ['WORKSPACE_EXTENSION_ROOTS', `${scratch}/extra`],
            ['GDK_BACKEND', 'broadway'], ['BROADWAY_DISPLAY', display],
        ]) env = GLib.environ_setenv(env, k, v, true);
        env = GLib.environ_setenv(env, 'WAYLAND_DISPLAY', 'workspace-test-no-display', true);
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
} else {
    await runChild();
}

async function runChild() {
    const state = GLib.get_user_state_dir();
    const scratch = GLib.path_get_dirname(state);
    if (!GLib.path_get_basename(scratch).startsWith('workspace-quarantine-')
        || GLib.get_user_runtime_dir() !== `${scratch}/runtime`)
        throw new Error('refusing to touch real bar state');
    const assert = (condition, message) => {
        if (!condition) throw new Error(message);
    };
    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();
    const { ExtensionHost, onQuarantineChanged } = await import('../extensions.js');
    const { FaultLedger, SLOW_CALLBACK_MS } = await import('../faults.js');
    const uuid = 'slow@test';
    const dir = `${GLib.get_user_data_dir()}/workspace/bar/extensions/${uuid}`;
    GLib.mkdir_with_parents(dir, 0o700);
    GLib.file_set_contents(`${dir}/metadata.json`, JSON.stringify({
        uuid, name: 'Slow test', position: 'end', 'api-version': 1,
    }));
    GLib.file_set_contents(`${dir}/extension.js`, `export function enable(ctx) {
    const state = globalThis.__quarantineTest;
    const widget = new ctx.Gtk.Label({ label: 'slow' });
    ctx.connect(widget, 'notify::label', () => { state.signalCalls++; });
    ctx.onBarChanged(() => { state.barCalls++; });
    ctx.onCleanup(() => {
        if (state.inCallback) state.freedInsideCallback = true;
        state.cleaned++;
    });
    state.timers.push(ctx.timeoutAdd(50, () => {
        state.inCallback = true;
        state.calls++;
        state.hold();
        state.inCallback = false;
        return ctx.GLib.SOURCE_CONTINUE;
    }));
    return widget;
}
`);
    // The bar does not count the time that a callback waits for a CPU, so this does
    // not either. On a full computer the callbacks would not be slow enough.
    const queued = () => {
        try {
            const bytes = GLib.file_get_contents('/proc/thread-self/schedstat')[1];
            return Number(new TextDecoder().decode(bytes).split(' ')[1]) / 1000 || 0;
        } catch { return 0; }
    };
    // A pause between the two reads may only make this longer. So the wait comes
    // first at the start and last at the end.
    const hold = () => {
        const waited = queued();
        const start = GLib.get_monotonic_time();
        const held = () => GLib.get_monotonic_time() - start - (queued() - waited);
        while (held() < (SLOW_CALLBACK_MS + 100) * 1000) { /* hold the main loop */ }
    };
    const stats = globalThis.__quarantineTest = {
        calls: 0, signalCalls: 0, barCalls: 0, cleaned: 0,
        inCallback: false, freedInsideCallback: false, timers: [],
        hold,
    };
    const hosts = [];
    let blocker = 0;
    let quarantineCalls = 0;
    let deferred = false;
    let blockedCallbacks = false;
    let callsAtQuarantine = 0;
    const unsubscribe = onQuarantineChanged((changed) => {
        if (changed !== uuid) return;
        quarantineCalls++;
        callsAtQuarantine = stats.calls;
        deferred = stats.cleaned === 0 && hosts.every((h) => h._exts.has(uuid));
        // Signals emitted before teardown must not enter quarantined code.
        for (const host of hosts) {
            host._exts.get(uuid).widget.set_label('quarantined');
            host.notifyBarChanged();
        }
        blockedCallbacks = stats.signalCalls === 0 && stats.barCalls === 0;
        // Keep default-priority work ready even if the guard removes all timers.
        // Teardown must take precedence instead of waiting for an idle gap.
        blocker = GLib.idle_add(GLib.PRIORITY_DEFAULT, () => GLib.SOURCE_CONTINUE);
    });
    const watchdog = GLib.timeout_add(GLib.PRIORITY_HIGH, 90000, () => {
        printerr('FAIL quarantine teardown timed out');
        System.exit(1);
    });
    try {
        for (let i = 0; i < 2; i++) {
            const slots = { start: new Gtk.Box(), center: new Gtk.Box(), end: new Gtk.Box() };
            const host = new ExtensionHost({ slots, core: null, ws: null });
            hosts.push(host);
            await host._loadExtension(dir);
        }
        // Iterate one dispatch at a time. Draining all ready sources would itself
        // hang when the extension keeps its timeout due.
        while (hosts.some((h) => h._exts.has(uuid))) GLib.MainContext.default().iteration(true);
        assert(quarantineCalls === 1, 'quarantine must trip exactly once');
        assert(deferred && !stats.freedInsideCallback, 'teardown must wait for the callback to return');
        assert(blockedCallbacks, 'quarantined signal and bar callbacks must not run');
        assert(stats.calls === callsAtQuarantine, 'no extension callback may run after quarantine');
        assert(stats.cleaned === 2, 'both hosts must dispose their extension context');
        assert(hosts.every((h) => !h._slots.end.get_first_child()), 'both widgets must leave their slots');
        assert(stats.timers.every((id) => !GLib.MainContext.default().find_source_by_id(id)),
            'all tracked extension timers must be removed');
        const path = `${state}/workspace/bar/faults.json`;
        const read = () => new TextDecoder().decode(GLib.file_get_contents(path)[1]);
        const before = read();
        const record = JSON.parse(before).ext[uuid];
        assert(record.quarantined && record.soft === 12, 'quarantine must stop at 12 soft strikes');
        const faults = new FaultLedger();
        assert(!faults.softStrike(uuid, 'late soft strike'), 'a quarantined uuid cannot trip again');
        assert(!faults.hardStrike(uuid, 'late hard strike'), 'a quarantined uuid ignores hard strikes too');
        assert(read() === before, 'late strikes must not change the ledger');
        faults.clearQuarantine(uuid);
        faults.softStrike(uuid, 'after recovery');
        assert(JSON.parse(read()).ext[uuid].soft === 1, 'recovery must allow new strikes');

        // A broken edit of a running extension that was slow once: the copy that
        // works stays. With nothing in the bar, the failed load is a quarantine,
        // which is what offers "Turn back on".
        GLib.source_remove(blocker);
        blocker = 0;
        const edited = 'edited@test';
        const editedDir = `${GLib.path_get_dirname(dir)}/${edited}`;
        GLib.mkdir_with_parents(editedDir, 0o700);
        GLib.file_set_contents(`${editedDir}/metadata.json`, JSON.stringify({
            uuid: edited, name: 'Edited test', position: 'end', 'api-version': 1,
        }));
        GLib.file_set_contents(`${editedDir}/extension.js`,
            `export function enable(ctx) {
    const state = globalThis.__quarantineTest;
    ctx.timeoutAdd(10, () => {
        state.hold();
        state.slowOnce = true;
        return ctx.GLib.SOURCE_REMOVE;
    });
    return new ctx.Gtk.Label({ label: 'works' });
}
`);
        const [host] = hosts;
        const failedLoad = () => host._loadExtension(editedDir).then(() => false, () => true);
        await host._loadExtension(editedDir);
        const works = host._exts.get(edited);
        while (!stats.slowOnce) GLib.MainContext.default().iteration(true);
        const saved = () => JSON.parse(read()).ext[edited];
        assert(saved().soft === 1 && !saved().quarantined, 'one slow callback is one strike');
        GLib.file_set_contents(`${editedDir}/extension.js`, 'export function enable(ctx) { return ;;) }\n');
        assert(await failedLoad(), 'the broken edit must not load');
        while (GLib.MainContext.default().iteration(false)) { /* a teardown would run here */ }
        assert(works && host._exts.get(edited) === works && !saved().quarantined,
            'a broken edit must leave the working copy in the bar');
        host._teardown(edited, false);
        assert(await failedLoad() && saved().quarantined,
            'a failed load with nothing in the bar must bring the quarantine back');
    } finally {
        unsubscribe();
        if (blocker) GLib.source_remove(blocker);
        GLib.source_remove(watchdog);
        for (const host of hosts) host.dispose();
    }
    print('quarantine.test.gjs: all assertions passed');
}
