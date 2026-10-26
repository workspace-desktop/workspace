// Two overlapping loads of one uuid in a real ExtensionHost, on a private headless
// display (gtk4-broadwayd). Each test extension holds its import open with a
// top-level await, so a second load can mount while the first is still importing.
//  - a lower-ranked copy whose import finishes last must not mount over a
//    higher-ranked copy that mounted meanwhile, and must not leave its manifest's
//    opt-in flag behind
//  - a same-dir reload keeps its dir monitor
//  - a same-rank load that finishes last takes over, cancels the other copy's
//    monitor and gets a live one of its own
// Then the root watcher, on a second uuid:
//  - a settings-style replace (live folder to `.old-*`, staging folder onto the
//    name) never empties the slot and never mounts the lower-ranked copy, and the
//    new copy still hot-reloads
//  - a folder renamed to another dot name, with nothing coming back, falls back
//    to the lower-ranked copy; renamed back, the user copy returns
//  - a folder parked as `.old-*` with nothing coming back is unloaded and then
//    re-imported from `.old-*` by the restore, ahead of the lower root
//  - a mounted lone `.old-*` renamed to another dot name is a plain removal
//  - a replacement with a broken metadata.json keeps the last-good instance
//    mounted and watched, so fixing the file reloads it; a replacement with a
//    valid but different uuid still swaps identities
//  - a replacement folder with no metadata.json at all is the same broken edit:
//    the instance stays until a valid manifest arrives; a regular file at the
//    name is not a folder, so the extension left it
//  - a replacement naming a different uuid in a manifest that fails validation
//    is still a new identity: the old extension leaves the folder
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
    const writeExt = (dir, tag, delayMs, { autoMount = true, uuid = UUID } = {}) => {
        GLib.mkdir_with_parents(dir, 0o755);
        GLib.file_set_contents(`${dir}/metadata.json`, JSON.stringify({
            uuid, name: 'Load race', position: 'end', 'api-version': 1, 'auto-mount': autoMount,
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

    // 4. The root watcher. SWAP lives in the start slot, with a lower-ranked copy
    //    in the extra root that must never show while the user copy is replaced.
    const SWAP = 'swap@test';
    const wait = (ms) => new Promise((r) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        r();
        return GLib.SOURCE_REMOVE;
    }));
    const shownStart = () => {
        const labels = [];
        for (let c = slots.start.get_first_child(); c; c = c.get_next_sibling()) labels.push(c.get_label());
        return labels.join(',');
    };
    const swapDir = `${userRoot}/${SWAP}`;
    const swapExtra = `${extraRoot}/${SWAP}`;
    writeExt(swapDir, 'SWAP1', 0, { uuid: SWAP });
    writeExt(swapExtra, 'SWAP-EXTRA', 0, { uuid: SWAP });
    host.applyPlacement([{ uuid: UUID, slot: 'end' }, { uuid: SWAP, slot: 'start' }]);
    await host._loadExtension(swapDir);
    host._watchRoot(userRoot);
    await wait(200);
    check(shownStart() === 'SWAP1', `the user copy of ${SWAP} is mounted (got ${shownStart()})`);

    // Every 5 ms, what the start slot shows.
    const samples = new Set();
    const sampler = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 5, () => {
        samples.add(shownStart());
        return GLib.SOURCE_CONTINUE;
    });
    const staging = `${userRoot}/.staging-e5f6`;
    writeExt(staging, 'SWAP2', 0, { uuid: SWAP });
    await wait(200); // the staging folder's own CREATED settles first
    samples.clear();
    GLib.rename(swapDir, `${userRoot}/.old-a7b8`);
    GLib.rename(staging, swapDir);
    Gio.Subprocess.new(['rm', '-rf', '--', `${userRoot}/.old-a7b8`], Gio.SubprocessFlags.NONE).wait(null);
    await wait(600);
    GLib.source_remove(sampler);
    check(shownStart() === 'SWAP2', `a replace mounts the new copy (got ${shownStart()})`);
    check(!samples.has(''), `the slot never went empty (saw ${JSON.stringify([...samples])})`);
    check(!samples.has('SWAP-EXTRA') && !globalThis.__wsRace.enabled.includes('SWAP-EXTRA'),
        'the lower-ranked copy never mounted');
    writeExt(swapDir, 'SWAP3', 0, { uuid: SWAP });
    await wait(600);
    check(shownStart() === 'SWAP3', `the replaced folder still hot-reloads (got ${shownStart()})`);

    // 5. Renamed to a dot name that is not a parked copy, and nothing comes back:
    //    the extension left, so the lower-ranked copy takes over. Renamed back, the
    //    user copy wins again.
    GLib.rename(swapDir, `${userRoot}/.off-${SWAP}`);
    await wait(600);
    check(host._exts.get(SWAP)?.dir === swapExtra && shownStart() === 'SWAP-EXTRA',
        `a disabled user copy falls back to the lower root (got ${host._exts.get(SWAP)?.dir}, ${shownStart()})`);
    GLib.rename(`${userRoot}/.off-${SWAP}`, swapDir);
    await wait(600);
    check(host._exts.get(SWAP)?.dir === swapDir && shownStart() === 'SWAP3',
        `renamed back, the user copy returns (got ${host._exts.get(SWAP)?.dir}, ${shownStart()})`);

    // 6. The installer died after parking the live folder: only `.old-*` is left.
    //    The settle finds nothing at the name and unloads; the restore then picks
    //    `.old-*`, the only copy of its uuid in the user root, over the lower root
    //    and imports it again from there.
    GLib.rename(swapDir, `${userRoot}/.old-c9d0`);
    await wait(600);
    check(host._exts.get(SWAP)?.dir === `${userRoot}/.old-c9d0` && shownStart() === 'SWAP3',
        `a lone parked copy is re-imported from .old-* by the restore (got ${host._exts.get(SWAP)?.dir}, ${shownStart()})`);

    // 6b. That mounted `.old-*` copy is renamed again. A dot name never settles,
    //     so it must not be parked: the rename is a removal and the restore runs.
    //     To another `.old-*` name it is still the only copy and comes back from
    //     there; to any other dot name it no longer counts and the lower root wins.
    GLib.rename(`${userRoot}/.old-c9d0`, `${userRoot}/.old-c9d1`);
    await wait(600);
    check(host._exts.get(SWAP)?.dir === `${userRoot}/.old-c9d1` && !host._byDir.has(`${userRoot}/.old-c9d0`),
        `a mounted .old-* renamed to .old-* reloads from the new name (got ${host._exts.get(SWAP)?.dir})`);
    check(host._exts.get(SWAP)?.monitor && !host._exts.get(SWAP).monitor.is_cancelled(),
        'and is watched there');
    GLib.rename(`${userRoot}/.old-c9d1`, `${userRoot}/.off-c9d1`);
    await wait(600);
    check(host._exts.get(SWAP)?.dir === swapExtra && shownStart() === 'SWAP-EXTRA',
        `renamed to another dot name it falls back to the lower root (got ${host._exts.get(SWAP)?.dir}, ${shownStart()})`);

    // 7. A replacement whose metadata.json is broken is a broken edit, not a new
    //    identity: the working copy stays, never empties its slot, never yields to
    //    the lower-ranked copy, and keeps a live monitor on its folder.
    const KEEP = 'keep@test';
    const keepDir = `${userRoot}/${KEEP}`;
    const shownCenter = () => {
        const labels = [];
        for (let c = slots.center.get_first_child(); c; c = c.get_next_sibling()) labels.push(c.get_label());
        return labels.join(',');
    };
    writeExt(keepDir, 'KEEP1', 0, { uuid: KEEP });
    writeExt(`${extraRoot}/${KEEP}`, 'KEEP-EXTRA', 0, { uuid: KEEP });
    const OTHER = 'other@test';
    host.applyPlacement([{ uuid: UUID, slot: 'end' }, { uuid: SWAP, slot: 'start' },
        { uuid: KEEP, slot: 'center' }, { uuid: OTHER, slot: 'center' }]);
    await host._loadExtension(keepDir);
    await wait(400); // writing the folder into the watched root also reloads it once
    check(shownCenter() === 'KEEP1', `${KEEP} is mounted (got ${shownCenter()})`);
    const keepBefore = host._exts.get(KEEP);
    const brokenStaging = `${userRoot}/.staging-0b0b`;
    writeExt(brokenStaging, 'KEEP-BROKEN', 0, { uuid: KEEP });
    GLib.file_set_contents(`${brokenStaging}/metadata.json`, '{ "uuid": "keep@test", "name": \n');
    await wait(200);
    const centerSamples = new Set();
    const centerSampler = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 5, () => {
        centerSamples.add(shownCenter());
        return GLib.SOURCE_CONTINUE;
    });
    GLib.rename(keepDir, `${userRoot}/.old-0c0c`);
    GLib.rename(brokenStaging, keepDir);
    Gio.Subprocess.new(['rm', '-rf', '--', `${userRoot}/.old-0c0c`], Gio.SubprocessFlags.NONE).wait(null);
    await wait(600);
    GLib.source_remove(centerSampler);
    let keep = host._exts.get(KEEP);
    check(keep?.dir === keepDir && shownCenter() === 'KEEP1',
        `a broken replacement keeps the last-good instance (got ${keep?.dir}, ${shownCenter()})`);
    check(!centerSamples.has('') && !centerSamples.has('KEEP-EXTRA'),
        `the slot never emptied and the lower copy never mounted (saw ${JSON.stringify([...centerSamples])})`);
    check(keep === keepBefore, 'it is the same instance, not disposed or reloaded');
    check(keep?.monitor && !keep.monitor.is_cancelled(), 'its folder is watched again');
    check(host._byDir.get(keepDir) === KEEP, 'the folder still maps to it');

    //    Fixing metadata.json reloads it like any hot edit.
    writeExt(keepDir, 'KEEP2', 0, { uuid: KEEP });
    await wait(600);
    check(host._exts.get(KEEP)?.dir === keepDir && shownCenter() === 'KEEP2',
        `fixing the manifest loads the new copy (got ${host._exts.get(KEEP)?.dir}, ${shownCenter()})`);

    // 8. A replacement with a valid, different uuid is a new identity: the old one
    //    leaves (its lower-ranked copy may take over), the new one owns the folder.
    const otherStaging = `${userRoot}/.staging-0d0d`;
    writeExt(otherStaging, 'OTHER', 0, { uuid: OTHER });
    await wait(200);
    GLib.rename(keepDir, `${userRoot}/.old-0e0e`);
    GLib.rename(otherStaging, keepDir);
    Gio.Subprocess.new(['rm', '-rf', '--', `${userRoot}/.old-0e0e`], Gio.SubprocessFlags.NONE).wait(null);
    await wait(600);
    check(host._exts.get(OTHER)?.dir === keepDir && host._byDir.get(keepDir) === OTHER,
        `a valid different uuid takes the folder (got ${host._exts.get(OTHER)?.dir}, ${host._byDir.get(keepDir)})`);
    check(host._exts.get(KEEP)?.dir !== keepDir && globalThis.__wsRace.cleaned.includes('KEEP2'),
        `the old identity left the folder (now ${host._exts.get(KEEP)?.dir ?? 'unloaded'})`);

    // 9. The folder comes back without a metadata.json (a copy in progress, a
    //    staging folder without one). It exists, so the extension did not leave:
    //    keep the instance and watch the folder until a manifest arrives.
    const BARE = 'bare@test';
    const bareDir = `${userRoot}/${BARE}`;
    writeExt(bareDir, 'BARE1', 0, { uuid: BARE });
    writeExt(`${extraRoot}/${BARE}`, 'BARE-EXTRA', 0, { uuid: BARE });
    host.applyPlacement([{ uuid: UUID, slot: 'end' }, { uuid: SWAP, slot: 'start' },
        { uuid: KEEP, slot: 'center' }, { uuid: OTHER, slot: 'center' }, { uuid: BARE, slot: 'end' }]);
    await host._loadExtension(bareDir);
    await wait(400); // writing the folder into the watched root also reloads it once
    const bareNow = () => {
        const e = host._exts.get(BARE);
        return e ? `${GLib.path_get_basename(e.dir)}|${e.widget.get_label()}|${e.widget.get_parent() ? 'in-slot' : 'detached'}` : 'unloaded';
    };
    check(bareNow() === `${BARE}|BARE1|in-slot`, `${BARE} is mounted (got ${bareNow()})`);
    const bareBefore = host._exts.get(BARE);
    const bareStaging = `${userRoot}/.staging-0f0f`;
    GLib.mkdir_with_parents(bareStaging, 0o755);
    GLib.file_set_contents(`${bareStaging}/extension.js`,
        "export function enable(ctx) { return new ctx.Gtk.Label({ label: 'BARE2' }); }\n");
    await wait(200);
    const bareSamples = new Set();
    const bareSampler = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 5, () => {
        bareSamples.add(bareNow());
        return GLib.SOURCE_CONTINUE;
    });
    GLib.rename(bareDir, `${userRoot}/.old-1f1f`);
    GLib.rename(bareStaging, bareDir);
    Gio.Subprocess.new(['rm', '-rf', '--', `${userRoot}/.old-1f1f`], Gio.SubprocessFlags.NONE).wait(null);
    await wait(600);
    GLib.source_remove(bareSampler);
    const bare = host._exts.get(BARE);
    check(bare === bareBefore && bareNow() === `${BARE}|BARE1|in-slot`,
        `a folder without metadata.json keeps the last-good instance (got ${bareNow()})`);
    check(JSON.stringify([...bareSamples]) === JSON.stringify([`${BARE}|BARE1|in-slot`]),
        `it never left its slot and the lower copy never mounted (saw ${JSON.stringify([...bareSamples])})`);
    check(bare?.monitor && !bare.monitor.is_cancelled() && host._byDir.get(bareDir) === BARE,
        'the folder is watched again and still maps to it');

    //    The manifest arrives: the new copy loads like any hot edit.
    GLib.file_set_contents(`${bareDir}/metadata.json`, JSON.stringify({
        uuid: BARE, name: 'Load race', position: 'end', 'api-version': 1,
    }));
    await wait(600);
    check(bareNow() === `${BARE}|BARE2|in-slot`, `adding metadata.json loads the new copy (got ${bareNow()})`);

    //    A regular file at the name is not a folder: the extension left it. The
    //    parked copy is then the only copy of its uuid in the user root, so it
    //    keeps the extension (install-dirs.js), ahead of the lower root.
    GLib.rename(bareDir, `${userRoot}/.old-2f2f`);
    GLib.file_set_contents(bareDir, 'not a folder\n');
    await wait(600);
    check(host._exts.get(BARE)?.dir === `${userRoot}/.old-2f2f` && host._byDir.get(bareDir) === undefined,
        `a regular file at the name counts as gone (got ${host._exts.get(BARE)?.dir})`);
    GLib.unlink(bareDir);

    // 10. The replacement names another uuid, in a manifest the bar rejects
    //     (api-version 99). Identity is the uuid as written, so the old extension
    //     leaves the folder (its lower-ranked copy may take over) instead of
    //     staying mapped to a folder that now holds something else. Nothing loads
    //     from the folder until its manifest is valid; like any new folder that
    //     failed to load, a fix there takes effect on the next start, simulated
    //     here with a direct load.
    const IDA = 'ida@test';
    const IDB = 'idb@test';
    const idaDir = `${userRoot}/${IDA}`;
    writeExt(idaDir, 'IDA1', 0, { uuid: IDA });
    writeExt(`${extraRoot}/${IDA}`, 'IDA-EXTRA', 0, { uuid: IDA });
    host.applyPlacement([{ uuid: UUID, slot: 'end' }, { uuid: SWAP, slot: 'start' },
        { uuid: KEEP, slot: 'center' }, { uuid: OTHER, slot: 'center' }, { uuid: BARE, slot: 'end' },
        { uuid: IDA, slot: 'start' }, { uuid: IDB, slot: 'start' }]);
    await host._loadExtension(idaDir);
    await wait(400);
    check(host._exts.get(IDA)?.dir === idaDir, `${IDA} is mounted from its folder`);
    const idStaging = `${userRoot}/.staging-1a1a`;
    writeExt(idStaging, 'IDB', 0, { uuid: IDB });
    GLib.file_set_contents(`${idStaging}/metadata.json`, JSON.stringify({
        uuid: IDB, name: 'Load race', position: 'end', 'api-version': 99,
    }));
    await wait(200);
    GLib.rename(idaDir, `${userRoot}/.old-1b1b`);
    GLib.rename(idStaging, idaDir);
    Gio.Subprocess.new(['rm', '-rf', '--', `${userRoot}/.old-1b1b`], Gio.SubprocessFlags.NONE).wait(null);
    await wait(600);
    check(host._exts.get(IDA)?.dir !== idaDir && host._byDir.get(idaDir) !== IDA,
        `a different uuid in an invalid manifest still ends ${IDA}'s claim on the folder (now ${host._exts.get(IDA)?.dir ?? 'unloaded'})`);
    check(!host._exts.has(IDB), 'the invalid replacement did not load');
    GLib.file_set_contents(`${idaDir}/metadata.json`, JSON.stringify({
        uuid: IDB, name: 'Load race', position: 'end', 'api-version': 1,
    }));
    await host._loadExtension(idaDir);
    const owners = [...host._exts.entries()].filter(([, e]) => e.dir === idaDir).map(([u]) => u);
    check(JSON.stringify(owners) === JSON.stringify([IDB]),
        `once valid, only ${IDB} is mounted from the folder (got ${JSON.stringify(owners)})`);

    for (const e of host._exts.values()) e.monitor?.cancel();
    if (failed) System.exit(1);
    print('load-race: all passed');
}
