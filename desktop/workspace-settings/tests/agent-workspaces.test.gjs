// Headless test for the AI workspaces page: config
// validation, defaults, live widget sensitivity, saves to config.json, and
// restore-on-error when config.json cannot be saved. Uses a scratch XDG tree
// and a private gtk4-broadwayd display so the user's session and config are
// never touched.
// Run: dbus-run-session -- gjs -m desktop/workspace-settings/tests/agent-workspaces.test.gjs

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_AGENT_WS_TEST_CHILD';

// Refuse to run on the user's own session bus.
const bus = GLib.getenv('DBUS_SESSION_BUS_ADDRESS') ?? '';
if (!bus || bus.includes('/run/user/')) {
    printerr('agent-workspaces.test.gjs must run under dbus-run-session');
    System.exit(2);
}

function removeTree(path) {
    const file = Gio.File.new_for_path(path);
    try {
        const info = file.query_info('standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        if (info.get_file_type() === Gio.FileType.DIRECTORY) {
            const en = file.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
            let child;
            while ((child = en.next_file(null)) !== null) {
                removeTree(`${path}/${child.get_name()}`);
            }
            en.close(null);
        }
        file.delete(null);
    } catch (e) { /* already gone */ }
}

if (!GLib.getenv(CHILD)) {
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: agent-workspaces.test.gjs needs gtk4-broadwayd');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('workspace-assistant-ws-test-XXXXXX');
    const runtime = `${scratch}/runtime`;
    const cfgDir = `${scratch}/config`;
    GLib.mkdir_with_parents(runtime, 0o700);
    GLib.mkdir_with_parents(`${cfgDir}/workspace`, 0o700);
    GLib.file_set_contents(`${cfgDir}/workspace/config.json`, JSON.stringify({
        bars: [],
        layout: { gap: 10 },
    }));

    let display = null;
    let server = null;
    const launcher = new Gio.SubprocessLauncher({
        flags: Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE,
    });
    launcher.setenv('XDG_RUNTIME_DIR', runtime, true);
    for (let i = 0; i < 5 && !server; i++) {
        display = `:${60 + Math.floor(Math.random() * 400)}`;
        const s = launcher.spawnv([broadwayd, '--unixsocket', `${scratch}/http-${i}.sock`, display]);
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
            ['XDG_DATA_HOME', `${scratch}/data`],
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
        removeTree(scratch);
    }
} else {
    await runChild();
}

async function runChild() {
    let failures = 0;
    const check = (name, ok, detail = '') => {
        print(`${ok ? 'ok' : 'FAIL'} - ${name}${!ok && detail ? `: ${detail}` : ''}`);
        if (!ok) failures++;
    };

    const userCfg = GLib.get_user_config_dir();
    if (!userCfg.includes('workspace-assistant-ws-test-')) {
        throw new Error(`refusing to run outside scratch XDG_CONFIG_HOME: ${userCfg}`);
    }
    const cfgPath = `${userCfg}/workspace/config.json`;
    const readCfgText = () => new TextDecoder().decode(GLib.file_get_contents(cfgPath)[1]);
    const readCfg = () => JSON.parse(readCfgText());

    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();

    const {
        default: agentPage,
        AGENT_WORKSPACES_DEFAULTS,
        AGENT_SIZES,
        AGENT_UNWATCHED_FPS,
        agentWorkspacesConfig,
        agentSizeIndex,
        agentFpsIndex,
        withAgentWorkspaces,
    } = await import('../pages/agent-workspaces.js');
    const { AGENT_INSTRUCTIONS } = await import('../lib/agent-instructions.js');

    // --- 1. Pure config validation ---
    const def = agentWorkspacesConfig(undefined);
    check('missing config uses defaults',
        def.enabled === false && def.count === 2 && def.width === 1920
        && def.height === 1080 && def.unwatchedFps === 'full'
        && def.gpu.join() === '1' && def.lockForGames === true && def.workWhileScreenOff === true);
    check('working while the screen is off is read as a boolean',
        agentWorkspacesConfig({ agentWorkspaces: { workWhileScreenOff: false } }).workWhileScreenOff === false
        && agentWorkspacesConfig({ agentWorkspaces: { workWhileScreenOff: 0 } }).workWhileScreenOff === true);
    check('graphics card and game lock are validated', (() => {
        const read = (gpu, lockForGames) => agentWorkspacesConfig({ agentWorkspaces: { gpu, lockForGames } });
        return read([3, 1, 3], false).gpu.join() === '1,3' && read([3], false).lockForGames === false
            && read([], true).gpu.length === 0
            && [[0], [9], [1.5], ['1'], '1', null, true, {}].every((g) => read(g, 'no').gpu.join() === '1')
            && read([], 0).lockForGames === true;
    })());
    check('non-object agentWorkspaces falls back to defaults',
        [null, [], 'yes', 4, true].every((v) => JSON.stringify(agentWorkspacesConfig({ agentWorkspaces: v })) === JSON.stringify(AGENT_WORKSPACES_DEFAULTS)));

    const valid = agentWorkspacesConfig({
        agentWorkspaces: { enabled: true, count: 6, width: 2560, height: 1440, unwatchedFps: 30 },
    });
    check('valid config reads back intact',
        valid.enabled === true && valid.count === 6 && valid.width === 2560
        && valid.height === 1440 && valid.unwatchedFps === 30);

    const lo = agentWorkspacesConfig({
        agentWorkspaces: { enabled: true, count: 1, width: 640, height: 360, unwatchedFps: 5 },
    });
    check('lower bounds are accepted',
        lo.count === 1 && lo.width === 640 && lo.height === 360 && lo.unwatchedFps === 5);

    const hi = agentWorkspacesConfig({
        agentWorkspaces: { enabled: false, count: 8, width: 3840, height: 2160, unwatchedFps: 'full' },
    });
    check('upper bounds are accepted',
        hi.count === 8 && hi.width === 3840 && hi.height === 2160 && hi.unwatchedFps === 'full');

    check('bad enabled values default to false',
        [1, 'true', null, {}, []].every((enabled) => agentWorkspacesConfig({ agentWorkspaces: { enabled } }).enabled === false));

    check('bad count values default to 2',
        [0, 9, -1, 2.5, '3', NaN, null, true].every((count) => agentWorkspacesConfig({ agentWorkspaces: { count } }).count === 2));

    check('width and height validate as a pair',
        [
            [639, 1080], [3841, 1080], [1920, 359], [1920, 2161],
            [1920.5, 1080], [2560, undefined], [null, 1440], ['1920', 1080],
        ].every(([width, height]) => {
            const c = agentWorkspacesConfig({ agentWorkspaces: { width, height } });
            return c.width === 1920 && c.height === 1080;
        }));

    check('all allowed unwatchedFps values are accepted',
        AGENT_UNWATCHED_FPS.every((fps) => agentWorkspacesConfig({ agentWorkspaces: { unwatchedFps: fps } }).unwatchedFps === fps));

    check('bad unwatchedFps values default to full',
        [0, 10, 120, '30', 'unlimited', true, null, 30.5].every(
            (unwatchedFps) => agentWorkspacesConfig({ agentWorkspaces: { unwatchedFps } }).unwatchedFps === 'full'));

    check('size index puts a custom size after the presets',
        AGENT_SIZES.every(([width, height], i) => agentSizeIndex({ width, height }) === i)
        && agentSizeIndex({ width: 1440, height: 900 }) === AGENT_SIZES.length);

    check('fps index matches every option and falls back to 0',
        AGENT_UNWATCHED_FPS.every((unwatchedFps, i) => agentFpsIndex({ unwatchedFps }) === i)
        && agentFpsIndex({ unwatchedFps: 99 }) === 0);

    {
        const cur = { enabled: false, count: 99, width: 1440, height: 900, future: 'keep' };
        const next = withAgentWorkspaces(cur, { enabled: true });
        check('withAgentWorkspaces preserves unedited fields and leaves missing keys absent',
            next.enabled === true && next.count === 99 && next.width === 1440
            && next.height === 900 && !('unwatchedFps' in next) && next.future === 'keep');
        check('withAgentWorkspaces does not mutate input', cur.enabled === false && cur.count === 99);
        check('withAgentWorkspaces replaces junk raw value',
            JSON.stringify(withAgentWorkspaces('junk', { count: 4 }))
            === JSON.stringify({ count: 4 }));
    }

    // --- 2. Live GTK4 page controls, saves, sensitivity, and restore-on-error ---
    const drain = () => {
        while (GLib.MainContext.default().iteration(false)) { /* drain */ }
    };
    const all = (w, fn, out = []) => {
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
            if (fn(c)) out.push(c);
            all(c, fn, out);
        }
        return out;
    };
    const rowByTitle = (root, title) => all(root, (c) => c._title?.get_label?.() === title)[0] ?? null;

    const oopsCalls = [];
    const teardowns = [];
    const ctx = {
        getWindow: () => null,
        oops: (msg) => oopsCalls.push(msg),
        onTeardown: (fn) => teardowns.push(fn),
    };
    const pageWidget = agentPage.build(ctx);
    drain();

    const allowRow = rowByTitle(pageWidget, 'Allow AI workspaces');
    const countRow = rowByTitle(pageWidget, 'Hidden screens');
    const sizeRow = rowByTitle(pageWidget, 'Screen size');
    const fpsRow = rowByTitle(pageWidget, "Frame rate while you're not watching");
    check('all four AI workspaces rows exist', !!(allowRow && countRow && sizeRow && fpsRow));

    const allowSw = allowRow._switch;
    const countSpin = countRow.get_last_child();
    const sizeDd = sizeRow._dropdown;
    const fpsDd = fpsRow._dropdown;

    check('initial defaults: switch off, count 2, 1920x1080, Full',
        allowSw.get_active() === false
        && countSpin.get_value_as_int() === 2
        && sizeDd.get_selected() === 2
        && fpsDd.get_selected() === 0);

    check('dependent rows are greyed out while switch is off',
        countRow.get_sensitive() === false
        && sizeRow.get_sensitive() === false
        && fpsRow.get_sensitive() === false);

    // Enable AI workspaces and save each control, checking that each valid save
    // reads config.json only once.
    const countConfigReads = (fn) => {
        const orig = GLib.file_get_contents;
        let reads = 0;
        GLib.file_get_contents = (path) => {
            if (path === cfgPath) reads++;
            return orig(path);
        };
        try {
            fn();
        } finally {
            GLib.file_get_contents = orig;
        }
        return reads;
    };
    const toggleReads = countConfigReads(() => allowSw.set_active(true));
    drain();
    check('enabling writes only the toggle and keeps sibling config keys', (() => {
        const c = readCfg();
        return c.layout?.gap === 10
            && c.agentWorkspaces?.enabled === true
            && Object.keys(c.agentWorkspaces).length === 1;
    })());
    check('dependent rows become sensitive when switch turns on',
        countRow.get_sensitive() === true
        && sizeRow.get_sensitive() === true
        && fpsRow.get_sensitive() === true);

    const countReads = countConfigReads(() => countSpin.set_value(5));
    drain();
    check('changing Hidden screens saves count 5', readCfg().agentWorkspaces.count === 5);

    const sizeReads = countConfigReads(() => sizeDd.set_selected(3)); // 2560 x 1440
    drain();
    check('changing Screen size saves width 2560 and height 1440',
        readCfg().agentWorkspaces.width === 2560 && readCfg().agentWorkspaces.height === 1440);

    const fpsReads = countConfigReads(() => fpsDd.set_selected(3)); // 15 fps
    drain();
    check('changing Frame rate saves unwatchedFps 15', readCfg().agentWorkspaces.unwatchedFps === 15);
    check('each valid AI workspaces edit reads config.json once',
        toggleReads === 1 && countReads === 1 && sizeReads === 1 && fpsReads === 1,
        `toggle=${toggleReads} count=${countReads} size=${sizeReads} fps=${fpsReads}`);
    check('no errors reported on valid saves', oopsCalls.length === 0);

    // --- 3. Graphics card, game lock and the lock without a Core ---
    const gpuRow = (n) => rowByTitle(pageWidget, `AI workspace ${n}`);
    const gamesSw = rowByTitle(pageWidget, 'Lock while a game is open')._switch;
    const darkSw = rowByTitle(pageWidget, 'Keep working while the screen is off')._switch;
    const lockRow = rowByTitle(pageWidget, 'Lock AI workspaces');
    check('one graphics card switch for each hidden screen, only the first on',
        [1, 2, 3, 4, 5, 6, 7, 8].every((n) => gpuRow(n).get_visible() === (n <= 5)
            && gpuRow(n)._switch.get_active() === (n === 1)));
    gpuRow(3)._switch.set_active(true);
    gpuRow(1)._switch.set_active(false);
    gpuRow(2)._switch.set_active(true);
    gamesSw.set_active(false);
    darkSw.set_active(false);
    drain();
    check('graphics card and game lock are saved', (() => {
        const c = readCfg().agentWorkspaces;
        return JSON.stringify(c.gpu) === '[2,3]' && c.lockForGames === false && c.workWhileScreenOff === false;
    })(), readCfgText());
    check('the lock waits for the Core', lockRow.get_sensitive() === false);

    // Corrupt config.json so mutateConfig refuses to overwrite: every control must
    // report once and restore its last good value.
    GLib.file_set_contents(cfgPath, '{corrupt');

    allowSw.set_active(false);
    drain();
    check('failed switch save restores active state, keeps rows sensitive, and reports once',
        allowSw.get_active() === true
        && countRow.get_sensitive() === true
        && oopsCalls.length === 1
        && readCfgText() === '{corrupt',
        `active=${allowSw.get_active()} sens=${countRow.get_sensitive()} oops=${oopsCalls.length} txt=${readCfgText()}`);

    countSpin.set_value(7);
    drain();
    check('failed count save restores 5 and reports once',
        countSpin.get_value_as_int() === 5 && oopsCalls.length === 2,
        `val=${countSpin.get_value_as_int()} oops=${oopsCalls.length}`);

    sizeDd.set_selected(0);
    drain();
    check('failed screen size save restores 2560x1440 (index 3) and reports once',
        sizeDd.get_selected() === 3 && oopsCalls.length === 3,
        `sel=${sizeDd.get_selected()} oops=${oopsCalls.length}`);

    fpsDd.set_selected(4);
    drain();
    check('failed frame rate save restores 15 fps (index 3) and reports once',
        fpsDd.get_selected() === 3 && oopsCalls.length === 4,
        `sel=${fpsDd.get_selected()} oops=${oopsCalls.length}`);

    // Once config.json is valid again, subsequent edits save normally (restore guards cleared).
    GLib.file_set_contents(cfgPath, JSON.stringify({
        agentWorkspaces: { enabled: true, count: 5, width: 2560, height: 1440, unwatchedFps: 15 },
    }));
    countSpin.set_value(3);
    sizeDd.set_selected(4); // 3840 x 2160
    fpsDd.set_selected(1); // 60 fps
    allowSw.set_active(false);
    drain();
    check('controls save normally again after failed-save restores', (() => {
        const aw = readCfg().agentWorkspaces;
        return aw.enabled === false && aw.count === 3 && aw.width === 3840
            && aw.height === 2160 && aw.unwatchedFps === 60 && oopsCalls.length === 4;
    })());
    check('disabling greys out dependent rows again',
        countRow.get_sensitive() === false
        && sizeRow.get_sensitive() === false
        && fpsRow.get_sensitive() === false);

    // The instructions row stays usable while the feature is off, and Copy
    // puts the full agent instructions on the clipboard.
    {
        const instRow = rowByTitle(pageWidget, 'Instructions for agents');
        const btn = instRow ? all(instRow, (c) => c instanceof Gtk.Button)[0] : null;
        check('instructions row exists with a Copy button', !!btn && btn.get_label() === 'Copy');
        check('instructions row stays sensitive while disabled',
            !!instRow && instRow.get_sensitive() && allowSw.get_active() === false);
        btn?.emit('clicked');
        check('Copy changes the button label to Copied', btn?.get_label() === 'Copied');
        let pasted = null;
        btn?.get_clipboard().read_text_async(null, (cb, res) => {
            try { pasted = cb.read_text_finish(res); } catch (e) { pasted = `error: ${e.message}`; }
        });
        for (let i = 0; i < 200 && pasted === null; i++) {
            GLib.MainContext.default().iteration(false);
            if (pasted === null) GLib.usleep(5000);
        }
        check('Copy puts the agent instructions on the clipboard', pasted === AGENT_INSTRUCTIONS,
            `got ${String(pasted).slice(0, 60)}`);
    }

    // Search index includes every row.
    const indexPath = GLib.build_filenamev([
        GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]), '..', 'search-index.json',
    ]);
    const idx = JSON.parse(new TextDecoder().decode(GLib.file_get_contents(indexPath)[1]));
    const mtRows = idx.pages.find((p) => p.id === 'agent-workspaces')?.rows ?? [];
    check('search-index.json registers every row',
        ['allow-ai-workspaces', 'lock-ai-workspaces', 'lock-while-a-game-is-open', 'graphics-card', 'hidden-screens', 'screen-size', 'frame-rate-while-you-re-not-watching', 'instructions-for-agents']
            .every((id) => mtRows.some((r) => r.id === id)));

    // Rebuild page against malformed field values: must not crash and must show defaults.
    GLib.file_set_contents(cfgPath, JSON.stringify({
        agentWorkspaces: {
            enabled: 'yes',
            count: 99,
            width: 100,
            height: 1080,
            unwatchedFps: 120,
        },
    }));
    const page2 = agentPage.build(ctx);
    drain();
    const allowRow2 = rowByTitle(page2, 'Allow AI workspaces');
    const countRow2 = rowByTitle(page2, 'Hidden screens');
    const sizeRow2 = rowByTitle(page2, 'Screen size');
    const fpsRow2 = rowByTitle(page2, "Frame rate while you're not watching");
    check('malformed config builds page cleanly with defaults and greyed rows',
        allowRow2._switch.get_active() === false
        && countRow2.get_last_child().get_value_as_int() === 2
        && sizeRow2._dropdown.get_selected() === 2
        && fpsRow2._dropdown.get_selected() === 0
        && countRow2.get_sensitive() === false
        && sizeRow2.get_sensitive() === false
        && fpsRow2.get_sensitive() === false);

    const customConfig = JSON.stringify({
        agentWorkspaces: { enabled: true, width: 1440, height: 900 },
    });
    GLib.file_set_contents(cfgPath, customConfig);
    const customPage = agentPage.build(ctx);
    const custom = rowByTitle(customPage, 'Screen size')._dropdown;
    drain();
    check('the screen size menu shows the configured custom size after the presets',
        custom.get_model().get_n_items() === AGENT_SIZES.length + 1
        && custom.get_selected() === AGENT_SIZES.length
        && custom.get_selected_item().get_string() === '1440 × 900'
        && sizeDd.get_model().get_n_items() === AGENT_SIZES.length);
    GLib.file_set_contents(cfgPath, '{corrupt');
    custom.set_selected(2);
    drain();
    check('a failed save restores the custom size',
        custom.get_selected_item().get_string() === '1440 × 900' && oopsCalls.length === 5);
    GLib.file_set_contents(cfgPath, customConfig);
    custom.set_selected(2);
    drain();
    check('selecting the default preset replaces the custom size',
        readCfg().agentWorkspaces.width === 1920 && readCfg().agentWorkspaces.height === 1080);
    custom.set_selected(AGENT_SIZES.length);
    drain();
    check('selecting the custom size saves both dimensions',
        readCfg().agentWorkspaces.width === 1440 && readCfg().agentWorkspaces.height === 900);

    GLib.file_set_contents(cfgPath, JSON.stringify({
        agentWorkspaces: { enabled: true, width: 'bad', height: 900 },
    }));
    rowByTitle(customPage, "Frame rate while you're not watching")._dropdown.set_selected(2);
    drain();
    const edited = readCfg().agentWorkspaces;
    check('changing the frame rate preserves a broken width and its paired height',
        edited.unwatchedFps === 30 && edited.width === 'bad' && edited.height === 900);

    const menu = rowByTitle(agentPage.build(ctx), 'Screen size')._dropdown;
    for (const [width, pick] of [[1500, 0], [1550, AGENT_SIZES.length]]) {
        const external = JSON.stringify({ agentWorkspaces: { enabled: true, width, height: 900 } });
        const before = oopsCalls.length;
        // Change the file between mutateConfig's read and its second identity check.
        const read = GLib.file_get_contents;
        try {
            GLib.file_get_contents = (path) => {
                const result = read(path);
                if (path === cfgPath) {
                    GLib.file_get_contents = read;
                    GLib.file_set_contents(path, external);
                }
                return result;
            };
            menu.set_selected(pick);
            drain();
        } finally {
            GLib.file_get_contents = read;
        }
        check(`a failed save restores the other editor's ${width} × 900 row`,
            menu.get_model().get_n_items() === AGENT_SIZES.length + 1
            && menu.get_selected_item()?.get_string() === `${width} × 900`
            && oopsCalls.length === before + 1 && readCfgText() === external);
        menu.set_selected(2);
        menu.set_selected(AGENT_SIZES.length);
        drain();
        const saved = readCfg().agentWorkspaces;
        check(`selecting the refreshed row saves ${width} × 900`,
            saved.width === width && saved.height === 900);
        menu.set_selected(2);
    }

    for (const fn of teardowns) fn();

    if (failures) {
        print(`${failures} failed`);
        System.exit(1);
    }
    print('all passed');
}
