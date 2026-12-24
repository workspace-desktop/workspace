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
// One owner per folder, whatever path loads it:
//  - a broken replacement repaired to name another uuid B (the hot-edit path)
//    retires A before B mounts; edited back to A, B leaves and A returns
//  - repaired to the same uuid, it is a plain hot reload
//  - an in-place edit to a uuid that is mounted from a higher root leaves only
//    that copy; from a lower root, the folder's copy takes over
//  - two overlapping loads of one folder whose manifest changed in between: the
//    later uuid takes the folder from the one that mounted first
//  - a plain in-place uuid edit retires the old owner and cancels its monitor;
//    a teardown never removes another uuid's folder mapping; deleting the
//    folder unloads whatever is mounted from it
//  - a load whose import lands after the folder started naming another uuid is
//    discarded, whether that uuid mounted from it or failed to load
//  - a mounted folder renamed onto a parked name inside the settle window: the
//    restore mounts it there, the parked uuid leaves, one owner remains
//  - a parked extension hidden during the window whose folder never returns
//    leaves no remembered folder behind
//  - a load dropped because its folder moved on to another uuid (stale, or
//    failed) forgets that folder for its own uuid: the palette stops offering
//    it, enabling it does not reload the other extension, and a copy in
//    another root becomes the remembered folder instead
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/load-race.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77 (the automake skip code).

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_LOAD_RACE_TEST_CHILD';
if (!GLib.getenv(CHILD)) {
    // GLib reads the XDG dirs once per process and the bar computes its roots at
    // import, so the test runs again in a child with scratch dirs and its own
    // broadway display.
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: load-race.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('workspace-load-race-XXXXXX');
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
            ['WORKSPACE_EXTENSION_ROOTS', `${scratch}/extra`],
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
    if (!GLib.path_get_basename(GLib.path_get_dirname(state)).startsWith('workspace-load-race-'))
        throw new Error('not running in the scratch state dir; refusing to touch real bar state');
    // A hung load must fail the test, not stall it. The whole run takes about
    // 28 s, so the bound leaves room for a loaded machine.
    GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 60, () => {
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
    const userRoot = GLib.build_filenamev([GLib.get_user_data_dir(), 'workspace', 'bar', 'extensions']);
    const extraRoot = GLib.getenv('WORKSPACE_EXTENSION_ROOTS');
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

    // 11-15. One owner per folder, and one mounted instance per uuid, after every
    //    step. `ownersOf(dir)` is every uuid mounted from `dir`; `visible(...)` is the
    //    widget labels with those tags, across all slots.
    const allLabels = () => {
        const labels = [];
        for (const slot of [slots.start, slots.center, slots.end])
            for (let c = slot.get_first_child(); c; c = c.get_next_sibling()) labels.push(c.get_label());
        return labels;
    };
    const visible = (...tags) => allLabels().filter((l) => tags.includes(l)).sort();
    const ownersOf = (dir) => [...host._exts.entries()].filter(([, e]) => e.dir === dir).map(([u]) => u).sort();
    const invariants = (step) => {
        const seen = new Map();
        let ok = true;
        for (const [u, e] of host._exts) {
            if (seen.has(e.dir) || host._byDir.get(e.dir) !== u) ok = false;
            seen.set(e.dir, u);
        }
        for (const [d, u] of host._byDir) if (host._exts.get(u)?.dir !== d) ok = false;
        check(ok, `${step}: one owner per folder, and _byDir matches the mounted entries`);
        check(allLabels().length === host._exts.size,
            `${step}: every mounted instance shows one widget (${allLabels().length} widgets, ${host._exts.size} mounted)`);
    };
    // A settings-style replace with `files` as the new folder's content.
    const replaceWith = async (dir, tag, files) => {
        const st = `${userRoot}/.staging-${tag}`;
        GLib.mkdir_with_parents(st, 0o755);
        for (const [name, text] of Object.entries(files)) GLib.file_set_contents(`${st}/${name}`, text);
        await wait(200);
        GLib.rename(dir, `${userRoot}/.old-${tag}`);
        GLib.rename(st, dir);
        Gio.Subprocess.new(['rm', '-rf', '--', `${userRoot}/.old-${tag}`], Gio.SubprocessFlags.NONE).wait(null);
        await wait(600);
    };
    const manifestOf = (uuid) => JSON.stringify({ uuid, name: 'Load race', position: 'end', 'api-version': 1 });
    const labelJs = (tag) => `export function enable(ctx) { return new ctx.Gtk.Label({ label: '${tag}' }); }\n`;
    const BROKEN = '{ "uuid": "repair-a@test", "name": \n';

    // 11. Sol's sequence. A is mounted; a replace brings the folder back with a
    //     malformed metadata.json (A stays, its folder watched); the manifest is
    //     then repaired but names B. The folder monitor's hot-edit path must retire
    //     A before B mounts.
    const RA = 'repair-a@test';
    const RB = 'repair-b@test';
    const repDir = `${userRoot}/${RA}`;
    writeExt(repDir, 'A1', 0, { uuid: RA });
    await host._loadExtension(repDir);
    await wait(400);
    check(JSON.stringify(ownersOf(repDir)) === JSON.stringify([RA]) && JSON.stringify(visible('A1', 'B1')) === '["A1"]',
        `${RA} is mounted (owners ${JSON.stringify(ownersOf(repDir))}, widgets ${JSON.stringify(visible('A1', 'B1'))})`);
    await replaceWith(repDir, 'r1', { 'metadata.json': BROKEN, 'extension.js': labelJs('B1') });
    check(JSON.stringify(ownersOf(repDir)) === JSON.stringify([RA]) && JSON.stringify(visible('A1', 'B1')) === '["A1"]',
        `the broken replacement keeps A (owners ${JSON.stringify(ownersOf(repDir))}, widgets ${JSON.stringify(visible('A1', 'B1'))})`);
    invariants('11 broken');
    GLib.file_set_contents(`${repDir}/metadata.json`, manifestOf(RB));
    await wait(600);
    check(JSON.stringify(ownersOf(repDir)) === JSON.stringify([RB]),
        `repaired to name B, only B owns the folder (owners ${JSON.stringify(ownersOf(repDir))})`);
    check(JSON.stringify(visible('A1', 'B1')) === '["B1"]' && !host._exts.has(RA),
        `only B's widget shows (widgets ${JSON.stringify(visible('A1', 'B1'))})`);
    invariants('11 repaired to B');

    // 12. Edited back to A: B leaves, A returns from the folder.
    GLib.file_set_contents(`${repDir}/extension.js`, labelJs('A2'));
    GLib.file_set_contents(`${repDir}/metadata.json`, manifestOf(RA));
    await wait(600);
    check(JSON.stringify(ownersOf(repDir)) === JSON.stringify([RA]) && !host._exts.has(RB),
        `edited back to A, only A owns the folder (owners ${JSON.stringify(ownersOf(repDir))})`);
    check(JSON.stringify(visible('A1', 'A2', 'B1')) === '["A2"]',
        `only A's new widget shows (widgets ${JSON.stringify(visible('A1', 'A2', 'B1'))})`);
    invariants('12 back to A');

    // 13. Repaired to the SAME uuid: a plain hot reload of A.
    const SA = 'same@test';
    const sameDir = `${userRoot}/${SA}`;
    writeExt(sameDir, 'SA1', 0, { uuid: SA });
    await host._loadExtension(sameDir);
    await wait(400);
    await replaceWith(sameDir, 's1', { 'metadata.json': '{ broken', 'extension.js': labelJs('SA2') });
    check(JSON.stringify(visible('SA1', 'SA2')) === '["SA1"]', 'the broken replacement keeps the same uuid mounted');
    GLib.file_set_contents(`${sameDir}/metadata.json`, manifestOf(SA));
    await wait(600);
    check(JSON.stringify(ownersOf(sameDir)) === JSON.stringify([SA]) && JSON.stringify(visible('SA1', 'SA2')) === '["SA2"]',
        `repaired to the same uuid, it hot-reloads (owners ${JSON.stringify(ownersOf(sameDir))}, widgets ${JSON.stringify(visible('SA1', 'SA2'))})`);
    invariants('13 same uuid');

    // 14. In-place uuid edit to B while B is mounted from a HIGHER root (the user
    //     root, over this folder in the extra root): A leaves, B stays where it
    //     is, and nothing is mounted from the edited folder.
    const LA = 'low-a@test';
    const HB = 'high-b@test';
    const laDir = `${extraRoot}/${LA}`;
    const hbDir = `${userRoot}/${HB}`;
    writeExt(laDir, 'LA1', 0, { uuid: LA });
    writeExt(hbDir, 'HB-USER', 0, { uuid: HB });
    await host._loadExtension(laDir);
    await host._loadExtension(hbDir);
    await wait(400);
    GLib.file_set_contents(`${laDir}/extension.js`, labelJs('HB-EXTRA'));
    GLib.file_set_contents(`${laDir}/metadata.json`, manifestOf(HB));
    await wait(600);
    check(!host._exts.has(LA) && host._exts.get(HB)?.dir === hbDir && ownersOf(laDir).length === 0,
        `B from the higher root stays, A left (B at ${host._exts.get(HB)?.dir}, folder owners ${JSON.stringify(ownersOf(laDir))})`);
    check(JSON.stringify(visible('LA1', 'HB-USER', 'HB-EXTRA')) === '["HB-USER"]',
        `only the higher copy's widget shows (widgets ${JSON.stringify(visible('LA1', 'HB-USER', 'HB-EXTRA'))})`);
    invariants('14 higher B');

    // 15. In-place uuid edit to B while B is mounted from a LOWER root: A leaves
    //     and the folder's copy of B, in the higher root, takes over.
    const A2 = 'a2@test';
    const LB = 'low-b@test';
    const a2Dir = `${userRoot}/${A2}`;
    const lbDir = `${extraRoot}/${LB}`;
    writeExt(a2Dir, 'A2-1', 0, { uuid: A2 });
    writeExt(lbDir, 'LB-EXTRA', 0, { uuid: LB });
    await host._loadExtension(a2Dir);
    await host._loadExtension(lbDir);
    await wait(400);
    GLib.file_set_contents(`${a2Dir}/extension.js`, labelJs('LB-USER'));
    GLib.file_set_contents(`${a2Dir}/metadata.json`, manifestOf(LB));
    await wait(600);
    check(!host._exts.has(A2) && host._exts.get(LB)?.dir === a2Dir && JSON.stringify(ownersOf(a2Dir)) === JSON.stringify([LB]),
        `the folder's B takes over from the lower root (B at ${host._exts.get(LB)?.dir}, owners ${JSON.stringify(ownersOf(a2Dir))})`);
    check(JSON.stringify(visible('A2-1', 'LB-EXTRA', 'LB-USER')) === '["LB-USER"]',
        `only one B widget shows (widgets ${JSON.stringify(visible('A2-1', 'LB-EXTRA', 'LB-USER'))})`);
    invariants('15 lower B');

    // 16. The owner changes while an import runs. X's load reads the manifest and
    //     starts a 400 ms import; the manifest then names Y and Y's load starts.
    //     X mounts first (nothing owned the folder when it started); when Y's
    //     import lands, the folder names Y, so Y retires X at mount time.
    const RX = 'race-x@test';
    const RY = 'race-y@test';
    const xyDir = `${extraRoot}/race-xy`;
    writeExt(xyDir, 'R16', 400, { uuid: RX });
    const loadX = host._loadExtension(xyDir);
    GLib.file_set_contents(`${xyDir}/metadata.json`, manifestOf(RY));
    const loadY = host._loadExtension(xyDir);
    await Promise.all([loadX, loadY]);
    check(JSON.stringify(ownersOf(xyDir)) === JSON.stringify([RY]) && !host._exts.has(RX),
        `the later uuid owns the folder (owners ${JSON.stringify(ownersOf(xyDir))})`);
    check(JSON.stringify(visible('R16')) === '["R16"]', `one widget for the folder (widgets ${JSON.stringify(visible('R16'))})`);
    invariants('16 overlapping loads');

    // 17. DeepSeek's in-place repro: A is mounted; its metadata.json is edited in
    //     place to name B. Only B owns the folder, and A's folder monitor is
    //     cancelled, so nothing reloads the folder for A any more.
    const PA = 'repro-a@test';
    const PB = 'repro-b@test';
    const reproDir = `${userRoot}/${PA}`;
    writeExt(reproDir, 'A', 0, { uuid: PA });
    await host._loadExtension(reproDir);
    await wait(400);
    const aMonitor = host._exts.get(PA)?.monitor;
    GLib.file_set_contents(`${reproDir}/extension.js`, labelJs('B'));
    GLib.file_set_contents(`${reproDir}/metadata.json`, manifestOf(PB));
    await wait(600);
    check(JSON.stringify(ownersOf(reproDir)) === JSON.stringify([PB]) && host._byDir.get(reproDir) === PB,
        `an in-place uuid edit leaves one owner (owners ${JSON.stringify(ownersOf(reproDir))}, _byDir ${host._byDir.get(reproDir)})`);
    check(JSON.stringify(visible('A', 'B')) === '["B"]', `only B's widget shows (widgets ${JSON.stringify(visible('A', 'B'))})`);
    check(aMonitor?.is_cancelled() && host._exts.get(PB)?.monitor !== aMonitor && !host._exts.get(PB).monitor.is_cancelled(),
        'A\'s folder monitor is cancelled; B watches the folder with its own');
    invariants('17 in-place edit');

    //     A teardown never removes another uuid's mapping. A stray entry that
    //     still claims the folder (the shape the bug left behind) is torn down;
    //     B keeps the folder.
    const ghost = new Gtk.Label({ label: 'GHOST' });
    slots.end.append(ghost);
    host._exts.set('ghost@test', {
        dir: reproDir, manifest: { position: 'end' }, mod: {}, ctx: { _dispose() {} },
        widget: ghost, mountedSlot: 'end', monitor: null, debounce: 0,
    });
    host._teardown('ghost@test', false);
    check(host._byDir.get(reproDir) === PB, 'tearing down another entry for the folder keeps B\'s mapping');
    invariants('17 stray teardown');

    //     Deleting the folder unloads what is mounted from it.
    Gio.Subprocess.new(['rm', '-rf', '--', reproDir], Gio.SubprocessFlags.NONE).wait(null);
    await wait(600);
    check(!host._exts.has(PB) && !host._exts.has(PA) && ownersOf(reproDir).length === 0 && !host._byDir.has(reproDir),
        `deleting the folder unloads its owner (owners ${JSON.stringify(ownersOf(reproDir))})`);
    invariants('17 deleted');

    // 18. A's import is slow; while it runs the folder is edited to name B and
    //     B's load mounts first. A's late import must not take the folder back.
    const LA18 = 'late-a@test';
    const LB18 = 'late-b@test';
    const lateDir = `${extraRoot}/late-ab`;
    writeExt(lateDir, 'LATE-A', 400, { uuid: LA18 });
    const lateA = host._loadExtension(lateDir);
    await wait(100); // A's import has read its extension.js by now
    writeExt(lateDir, 'LATE-B', 0, { uuid: LB18 });
    await host._loadExtension(lateDir);
    await lateA;
    check(JSON.stringify(ownersOf(lateDir)) === JSON.stringify([LB18]) && !host._exts.has(LA18),
        `a late import of A leaves B the owner (owners ${JSON.stringify(ownersOf(lateDir))})`);
    check(JSON.stringify(visible('LATE-A', 'LATE-B')) === '["LATE-B"]' && globalThis.__wsRace.cleaned.includes('LATE-A'),
        `A's fresh instance was dropped (widgets ${JSON.stringify(visible('LATE-A', 'LATE-B'))})`);
    invariants('18 late import, B mounted');

    // 18b. Sol's sequence: A's import is slow (700 ms); the folder is changed to
    //      B and B mounts; then metadata.json is corrupted before A's import
    //      finishes. With no uuid to read, B is the last-good owner: A's resumed
    //      load is dropped, B keeps the folder, its monitor and its remembered
    //      entries.
    const SLA = 'slow-a@test';
    const FSB = 'fast-b@test';
    const sfDir = `${extraRoot}/slow-fast`;
    writeExt(sfDir, 'SLOW-A', 700, { uuid: SLA });
    const slowA = host._loadExtension(sfDir);
    await wait(100); // A's import has read its extension.js by now
    writeExt(sfDir, 'FAST-B', 0, { uuid: FSB });
    await host._loadExtension(sfDir);
    check(JSON.stringify(ownersOf(sfDir)) === JSON.stringify([FSB]), `B mounted first (owners ${JSON.stringify(ownersOf(sfDir))})`);
    invariants('18b B mounted');
    const fsbEntry = host._exts.get(FSB);
    const fsbMonitor = fsbEntry?.monitor;
    GLib.file_set_contents(`${sfDir}/metadata.json`, '{ "uuid": \n');
    await slowA;
    check(JSON.stringify(ownersOf(sfDir)) === JSON.stringify([FSB]) && host._exts.get(FSB) === fsbEntry && !host._exts.has(SLA),
        `with the manifest unreadable, A's late import does not evict B (owners ${JSON.stringify(ownersOf(sfDir))})`);
    check(fsbMonitor && host._exts.get(FSB)?.monitor === fsbMonitor && !fsbMonitor.is_cancelled(), 'B keeps its folder monitor');
    check(host._knownDirs.get(FSB) === sfDir && host._names.has(FSB), `B stays remembered (${host._knownDirs.get(FSB)})`);
    check(host._knownDirs.get(SLA) !== sfDir && !host._names.has(SLA)
        && !host.listExtensions().some((e) => e.uuid === SLA),
        `A is no longer offered at B's folder (A remembered at ${host._knownDirs.get(SLA)})`);
    check(JSON.stringify(visible('SLOW-A', 'FAST-B')) === '["FAST-B"]', `only B's widget shows (widgets ${JSON.stringify(visible('SLOW-A', 'FAST-B'))})`);
    invariants('18b manifest unreadable');

    // 18c. Like 18b, but metadata.json goes unreadable while B's own import runs,
    //      so B mounts and finishes its load with no uuid to read. A's load had
    //      remembered the folder before its import. Once A's late load is
    //      dropped, B is the folder's last-good owner and counts as the uuid it
    //      holds: A must not stay remembered or offered at B's folder.
    const SLA2 = 'slow2-a@test';
    const FSB2 = 'fast2-b@test';
    const sf2Dir = `${extraRoot}/slow-fast2`;
    writeExt(sf2Dir, 'SLOW2-A', 700, { uuid: SLA2 });
    const slowA2 = host._loadExtension(sf2Dir);
    await wait(100); // A's import has read its extension.js by now
    writeExt(sf2Dir, 'FAST2-B', 200, { uuid: FSB2 });
    const fastB2 = host._loadExtension(sf2Dir);
    await wait(50); // B's import is running
    GLib.file_set_contents(`${sf2Dir}/metadata.json`, '{ "uuid": \n');
    await fastB2;
    check(JSON.stringify(ownersOf(sf2Dir)) === JSON.stringify([FSB2]), `B mounted (owners ${JSON.stringify(ownersOf(sf2Dir))})`);
    invariants('18c B mounted, manifest unreadable');
    await slowA2;
    check(JSON.stringify(ownersOf(sf2Dir)) === JSON.stringify([FSB2]) && !host._exts.has(SLA2),
        `A's late import is dropped (owners ${JSON.stringify(ownersOf(sf2Dir))})`);
    check(host._knownDirs.get(SLA2) !== sf2Dir && !host._names.has(SLA2)
        && !host.listExtensions().some((e) => e.uuid === SLA2),
        `A is no longer offered at B's folder (A remembered at ${host._knownDirs.get(SLA2)})`);
    check(host._knownDirs.get(FSB2) === sf2Dir && host._names.has(FSB2), `B keeps its entries (${host._knownDirs.get(FSB2)})`);
    invariants('18c A dropped');

    //     A folder event for a uuid that is mounted from another folder is not
    //     that uuid's to act on: a reconcile for B from a folder without its
    //     extension.js must not unload the B mounted from lateDir.
    host._reconcile(LB18, `${extraRoot}/not-late-b`);
    check(host._exts.get(LB18)?.dir === lateDir, `a stray folder event leaves B mounted (at ${host._exts.get(LB18)?.dir})`);

    // 19. The same, but B's manifest fails validation, so nothing owns the folder
    //     when A's import lands. The folder names B, so A is still discarded.
    const LA19 = 'late2-a@test';
    const LB19 = 'late2-b@test';
    const late2Dir = `${extraRoot}/late2-ab`;
    writeExt(late2Dir, 'LATE2-A', 400, { uuid: LA19 });
    const late2A = host._loadExtension(late2Dir);
    await wait(100);
    GLib.file_set_contents(`${late2Dir}/metadata.json`, JSON.stringify({
        uuid: LB19, name: 'Load race', position: 'end', 'api-version': 99,
    }));
    await host._loadExtension(late2Dir).catch(() => { /* rejected on purpose */ });
    await late2A;
    check(ownersOf(late2Dir).length === 0 && !host._exts.has(LA19) && !host._exts.has(LB19),
        `a late import of A is dropped when the folder names B, even unowned (owners ${JSON.stringify(ownersOf(late2Dir))})`);
    check(visible('LATE2-A').length === 0, 'A never shows');
    invariants('19 late import, B rejected');

    // 20. Opus's sequence. A is mounted from U/opus-a, B from U/opus-b. U/opus-a is
    //     parked (renamed to .old-*), and within the 150 ms settle U/opus-b is
    //     renamed onto U/opus-a. B's removal restores B from the folder that now
    //     holds it, U/opus-a, which is still mapped to the parked A: A must leave
    //     instead of staying mounted with no monitor and no mapping.
    const OA = 'opus-a@test';
    const OB = 'opus-b@test';
    const oaDir = `${userRoot}/${OA}`;
    const obDir = `${userRoot}/${OB}`;
    writeExt(oaDir, 'OPUS-A', 0, { uuid: OA });
    writeExt(obDir, 'OPUS-B', 0, { uuid: OB });
    await host._loadExtension(oaDir);
    await host._loadExtension(obDir);
    await wait(400);
    GLib.rename(oaDir, `${userRoot}/.old-2a2a`);
    GLib.rename(obDir, oaDir);
    Gio.Subprocess.new(['rm', '-rf', '--', `${userRoot}/.old-2a2a`], Gio.SubprocessFlags.NONE).wait(null);
    await wait(700);
    check(JSON.stringify(ownersOf(oaDir)) === JSON.stringify([OB]) && host._byDir.get(oaDir) === OB,
        `B, renamed onto A's parked name, owns it (owners ${JSON.stringify(ownersOf(oaDir))})`);
    check(!host._exts.has(OA) && ownersOf(obDir).length === 0,
        `A left, and nothing is mounted from B's old name (A ${host._exts.get(OA)?.dir ?? 'unloaded'})`);
    check(JSON.stringify(visible('OPUS-A', 'OPUS-B')) === '["OPUS-B"]',
        `one widget, B's (widgets ${JSON.stringify(visible('OPUS-A', 'OPUS-B'))})`);
    check(host._exts.get(OB)?.monitor && !host._exts.get(OB).monitor.is_cancelled(), 'B watches its new folder');
    invariants('20 rename onto a parked name');

    // 21. A parked extension is hidden by a placement edit during the window and
    //     its folder never returns. The settle finds nothing at the name, so the
    //     remembered folder and name go too: the palette must not offer a folder
    //     that is not there.
    const HP = 'hidden-park@test';
    const hpDir = `${userRoot}/${HP}`;
    writeExt(hpDir, 'HP1', 0, { uuid: HP });
    await host._loadExtension(hpDir);
    await wait(400);
    check(host._knownDirs.get(HP) === hpDir, `${HP} is mounted and remembered`);
    const current = [...host._placement].map(([uuid, p]) => ({ uuid, slot: p.slot ?? undefined, enabled: p.enabled }));
    GLib.rename(hpDir, `${userRoot}/.old-3b3b`);
    await wait(50); // the rename is seen and parked; the 150 ms settle is pending
    check(host._exts.get(HP)?.monitor === null, 'the folder is parked (its monitor stopped)');
    host.applyPlacement([...current, { uuid: HP, enabled: false }]);
    Gio.Subprocess.new(['rm', '-rf', '--', `${userRoot}/.old-3b3b`], Gio.SubprocessFlags.NONE).wait(null);
    await wait(600);
    check(!host._exts.has(HP) && host._knownDirs.get(HP) !== hpDir && !host._names.has(HP),
        `the hidden extension's missing folder is forgotten (knownDirs ${host._knownDirs.get(HP)})`);
    host.applyPlacement(current);
    invariants('21 hidden while parked');

    // 22. Sol's sequence. A's import is pending when the folder's manifest is
    //     switched to B, and B's load starts before either mounts. A's load is
    //     dropped as stale; its remembered folder must go with it.
    const placementNow = () => [...host._placement].map(([uuid, p]) => ({ uuid, slot: p.slot ?? undefined, enabled: p.enabled }));
    const listed = (uuid) => host.listExtensions().some((e) => e.uuid === uuid);
    const KA = 'known-a@test';
    const KB = 'known-b@test';
    const kDir = `${extraRoot}/known-ab`;
    writeExt(kDir, 'KNOWN', 400, { uuid: KA });
    const kLoadA = host._loadExtension(kDir);
    await wait(100);
    GLib.file_set_contents(`${kDir}/metadata.json`, manifestOf(KB));
    const kLoadB = host._loadExtension(kDir);
    await Promise.all([kLoadA, kLoadB]);
    check(JSON.stringify(ownersOf(kDir)) === JSON.stringify([KB]), `B owns the folder (owners ${JSON.stringify(ownersOf(kDir))})`);
    check(!host._knownDirs.has(KA) && !host._names.has(KA) && host._knownDirs.get(KB) === kDir,
        `A's remembered folder is gone, B's stays (A ${host._knownDirs.get(KA)}, B ${host._knownDirs.get(KB)})`);
    check(!listed(KA), 'the palette does not offer A');
    const kEntry = host._exts.get(KB);
    host.applyPlacement([...placementNow(), { uuid: KA, slot: 'end' }]);
    await wait(700);
    check(!host._exts.has(KA) && host._exts.get(KB) === kEntry,
        `enabling A neither mounts A nor reloads B (B ${host._exts.get(KB) === kEntry ? 'untouched' : 'reloaded'})`);
    invariants('22 stale load forgotten');

    // 23. The same, with a lower-ranked copy of A in the extra root. The folder is
    //     moved into the watched user root, so the root's own add starts A's load;
    //     then the manifest switches to B. A's remembered folder becomes the lower
    //     copy, and enabling A mounts that copy.
    const KA2 = 'known2-a@test';
    const KB2 = 'known2-b@test';
    const k2Dir = `${userRoot}/${KA2}`;
    const k2Lower = `${extraRoot}/${KA2}`;
    writeExt(k2Lower, 'KNOWN2-LOWER', 0, { uuid: KA2 });
    const outside = GLib.dir_make_tmp('ws-known2-XXXXXX');
    writeExt(`${outside}/${KA2}`, 'KNOWN2', 400, { uuid: KA2 });
    GLib.rename(`${outside}/${KA2}`, k2Dir); // MOVED_IN: the root's add loads A in 150 ms
    GLib.rmdir(outside);
    await wait(260); // A's load has read its manifest and is importing
    GLib.file_set_contents(`${k2Dir}/metadata.json`, manifestOf(KB2));
    await host._loadExtension(k2Dir);
    await wait(500);
    check(JSON.stringify(ownersOf(k2Dir)) === JSON.stringify([KB2]), `B owns the folder (owners ${JSON.stringify(ownersOf(k2Dir))})`);
    check(host._knownDirs.get(KA2) === k2Lower && listed(KA2),
        `A is remembered at its lower copy (${host._knownDirs.get(KA2)})`);
    host.applyPlacement([...placementNow(), { uuid: KA2, slot: 'end' }]);
    await wait(500);
    check(host._exts.get(KA2)?.dir === k2Lower && JSON.stringify(ownersOf(k2Dir)) === JSON.stringify([KB2]),
        `enabling A mounts the lower copy, B keeps the folder (A at ${host._exts.get(KA2)?.dir})`);
    invariants('23 stale load, lower copy');

    // 24. A failed load (enable() throws) whose folder moved on to B meanwhile
    //     forgets A's folder as well; B's stays remembered.
    const FA = 'fail-a@test';
    const FB = 'fail-b@test';
    const fDir = `${extraRoot}/fail-ab`;
    GLib.mkdir_with_parents(fDir, 0o755);
    GLib.file_set_contents(`${fDir}/metadata.json`, manifestOf(FA));
    GLib.file_set_contents(`${fDir}/extension.js`, `import GLib from 'gi://GLib';
await new Promise((r) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 400, () => { r(); return GLib.SOURCE_REMOVE; }));
export function enable() { throw new Error('enable fails on purpose'); }
`);
    const fLoadA = host._loadExtension(fDir).catch(() => { /* fails on purpose */ });
    await wait(100);
    GLib.file_set_contents(`${fDir}/metadata.json`, manifestOf(FB));
    const fLoadB = host._loadExtension(fDir).catch(() => { /* fails on purpose */ });
    await Promise.all([fLoadA, fLoadB]);
    check(!host._knownDirs.has(FA) && host._knownDirs.get(FB) === fDir && !host._exts.has(FA) && !host._exts.has(FB),
        `a failed stale load forgets A's folder (A ${host._knownDirs.get(FA)}, B ${host._knownDirs.get(FB)})`);
    invariants('24 failed stale load');

    // 25. Reloads of an unchanged file (a settings change, two overlapping loads)
    //     mount a module of their own: the staged path disables the old instance
    //     after enabling the new one, and with one shared module that disable()
    //     would clear what the new enable() set up.
    const MS = 'module-state@test';
    const msDir = `${extraRoot}/module-state`;
    GLib.mkdir_with_parents(msDir, 0o755);
    GLib.file_set_contents(`${msDir}/metadata.json`, manifestOf(MS));
    GLib.file_set_contents(`${msDir}/extension.js`, `let live = false;
export function enable(ctx) { live = true; return new ctx.Gtk.Label({ label: 'MS' }); }
export function disable() { live = false; }
export function isLive() { return live; }
`);
    host.applyPlacement([...placementNow(), { uuid: MS, slot: 'end' }]);
    await host._loadExtension(msDir);
    const msFirst = host._exts.get(MS)?.mod;
    check(msFirst?.isLive() === true, 'the module-state extension is live');
    await host._loadExtension(msDir);
    const msSecond = host._exts.get(MS)?.mod;
    check(msSecond && msSecond !== msFirst && msSecond.isLive(),
        'a reload of the unchanged file mounts its own module, still live');
    await Promise.all([host._loadExtension(msDir), host._loadExtension(msDir)]);
    check(host._exts.get(MS)?.mod?.isLive() === true, 'two overlapping loads leave the mounted module live');
    // An enable() that throws leaves module state behind: the next load must not
    // enable that module a second time.
    const ET = 'enable-twice@test';
    const etDir = `${extraRoot}/enable-twice`;
    GLib.mkdir_with_parents(etDir, 0o755);
    GLib.file_set_contents(`${etDir}/metadata.json`, manifestOf(ET));
    GLib.file_set_contents(`${etDir}/extension.js`, `let enables = 0;
export function enable(ctx) {
    enables++;
    if (globalThis.__wsFailEnable) throw new Error('enable fails on purpose');
    return new ctx.Gtk.Label({ label: 'ET' });
}
export function enableCount() { return enables; }
`);
    host.applyPlacement([...placementNow(), { uuid: ET, slot: 'end' }]);
    globalThis.__wsFailEnable = true;
    await host._loadExtension(etDir).catch(() => { /* fails on purpose */ });
    globalThis.__wsFailEnable = false;
    await host._loadExtension(etDir);
    check(host._exts.get(ET)?.mod?.enableCount() === 1,
        `after a failed enable() the next load enables a fresh module (count ${host._exts.get(ET)?.mod?.enableCount()})`);
    invariants('25 module per reload');

    for (const e of host._exts.values()) e.monitor?.cancel();
    if (failed) System.exit(1);
    print('load-race: all passed');
}
