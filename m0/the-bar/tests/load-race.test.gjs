// Two overlapping loads of one uuid in a real ExtensionHost, on a private headless
// display (gtk4-broadwayd). Each test extension holds its import open with a
// top-level await, so a second load can mount while the first is still importing.
//  - a lower-ranked copy whose import finishes last must not mount over a
//    higher-ranked copy that mounted meanwhile, and must not leave its manifest's
//    opt-in flag behind
//  - a same-dir reload keeps its dir monitor
//  - a same-rank load that finishes last takes over, cancels the other copy's
//    monitor and gets a live one of its own
// Run: dbus-run-session -- gjs -m m0/the-bar/tests/load-race.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77 (the automake skip code).

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'THESHELL_LOAD_RACE_TEST_CHILD';
if (!GLib.getenv(CHILD)) {
    // GLib reads the XDG dirs once per process and the bar computes its roots at
    // import, so the test runs again in a child with scratch dirs and its own
    // broadway display.
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: load-race.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('theshell-load-race-XXXXXX');
    for (const d of ['runtime', 'state', 'data/theshell/bar/extensions', 'config', 'extra'])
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
        GLib.usleep(300 * 1000);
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
            ['THESHELL_EXTENSION_ROOTS', `${scratch}/extra`],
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
} else {
    await runChild();
}

async function runChild() {
    const state = GLib.get_user_state_dir();
    if (!GLib.path_get_basename(GLib.path_get_dirname(state)).startsWith('theshell-load-race-'))
        throw new Error('not running in the scratch state dir; refusing to touch real bar state');
    // A hung load must fail the test, not stall it.
    GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 30, () => {
        printerr('FAIL timed out');
        System.exit(1);
    });
    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();
    const { ExtensionHost } = await import('../extensions.js');

    let failed = false;
    const check = (c, m) => {
        print(`${c ? 'ok' : 'FAIL'} ${m}`);
        if (!c) failed = true;
    };

    const UUID = 'race@test';
    const userRoot = GLib.build_filenamev([GLib.get_user_data_dir(), 'theshell', 'bar', 'extensions']);
    const extraRoot = GLib.getenv('THESHELL_EXTENSION_ROOTS');
    // An extension whose import takes `delayMs`, and which reports its enable()
    // and its cleanup under `tag`.
    const writeExt = (dir, tag, delayMs, { autoMount = true } = {}) => {
        GLib.mkdir_with_parents(dir, 0o755);
        GLib.file_set_contents(`${dir}/metadata.json`, JSON.stringify({
            uuid: UUID, name: 'Load race', position: 'end', 'api-version': 1, 'auto-mount': autoMount,
        }));
        GLib.file_set_contents(`${dir}/extension.js`, `import GLib from 'gi://GLib';
await new Promise((r) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ${delayMs}, () => { r(); return GLib.SOURCE_REMOVE; }));
export function enable(ctx) {
    globalThis.__wsRace.enabled.push('${tag}');
    ctx.onCleanup(() => globalThis.__wsRace.cleaned.push('${tag}'));
    return new ctx.Gtk.Label({ label: '${tag}' });
}
`);
    };
    globalThis.__wsRace = { enabled: [], cleaned: [] };

    const slots = { start: new Gtk.Box(), center: new Gtk.Box(), end: new Gtk.Box() };
    const host = new ExtensionHost({ slots, core: null, ws: null });
    host.applyPlacement([{ uuid: UUID, slot: 'end' }]);
    const shown = () => {
        const labels = [];
        for (let c = slots.end.get_first_child(); c; c = c.get_next_sibling()) labels.push(c.get_label());
        return labels;
    };

    // 1. The user copy (higher rank) imports in 300 ms; the extra-root copy (lower
    //    rank, opt-in manifest) starts after it and imports in 700 ms.
    const userDir = `${userRoot}/${UUID}`;
    const extraDir = `${extraRoot}/${UUID}`;
    writeExt(userDir, 'USER', 300);
    writeExt(extraDir, 'EXTRA', 700, { autoMount: false });
    await Promise.all([host._loadExtension(userDir), host._loadExtension(extraDir)]);
    let entry = host._exts.get(UUID);
    check(entry?.dir === userDir, `the higher-ranked copy stays mounted (got ${entry?.dir})`);
    check(JSON.stringify(shown()) === '["USER"]', `only its widget is in the slot (got ${JSON.stringify(shown())})`);
    check(globalThis.__wsRace.cleaned.includes('EXTRA'), 'the late lower-ranked instance was disposed');
    check(entry?.monitor && !entry.monitor.is_cancelled(), 'the mounted copy still has a live dir monitor');
    check(host._knownDirs.get(UUID) === userDir, 'the known dir is the higher-ranked copy');
    check(!host._optIn.has(UUID), 'the lower copy\'s opt-in manifest did not stick');
    // Unlisted now: it must stay, because the mounted copy's manifest auto-mounts.
    host.applyPlacement([]);
    check(host._exts.get(UUID)?.dir === userDir, 'it stays mounted once unlisted');
    host.applyPlacement([{ uuid: UUID, slot: 'end' }]);

    // 2. A same-dir reload keeps the dir monitor.
    const before = host._exts.get(UUID).monitor;
    await host._loadExtension(userDir);
    entry = host._exts.get(UUID);
    check(entry.monitor === before && !before.is_cancelled(), 'a same-dir reload reuses its live monitor');
    check(JSON.stringify(shown()) === '["USER"]', 'the reload left one widget');

    // 3. Same rank, two folders: a slow reload of the mounted folder starts, a copy
    //    in another folder of the same root mounts meanwhile, then the reload lands.
    //    Equal rank means the last one wins, with a live monitor of its own.
    const copyDir = `${userRoot}/race-copy`;
    writeExt(userDir, 'USER2', 500);
    writeExt(copyDir, 'COPY', 0);
    const slow = host._loadExtension(userDir);
    await host._loadExtension(copyDir);
    const copyMonitor = host._exts.get(UUID)?.monitor;
    check(host._exts.get(UUID)?.dir === copyDir, 'the copy mounted while the reload was importing');
    await slow;
    entry = host._exts.get(UUID);
    check(entry?.dir === userDir && JSON.stringify(shown()) === '["USER2"]',
        `the reload that finished last is mounted (got ${entry?.dir}, ${JSON.stringify(shown())})`);
    check(copyMonitor?.is_cancelled(), 'the replaced copy\'s monitor was cancelled');
    check(entry?.monitor && entry.monitor !== copyMonitor && !entry.monitor.is_cancelled(),
        'the mounted folder has a live monitor of its own');

    for (const e of host._exts.values()) e.monitor?.cancel();
    if (failed) System.exit(1);
    print('load-race: all passed');
}
