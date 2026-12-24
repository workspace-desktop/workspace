// An update of an installed shell replaces the bar's files while the bar runs.
//  - the built-in extensions stay as they are, although their new files need a newer
//    module than the one the bar holds
//  - a bar built after that, for a new screen, ends the process with an error, so the
//    session starts it again with every module new. Nothing gets switched off.
//  - in a checkout, a changed extension still reloads
// Works on copies of the shell's folders and a private headless display.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/update.test.gjs
// Without gtk4-broadwayd this test exits 77.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const SELF = GLib.filename_from_uri(import.meta.url)[0];
const DESKTOP = GLib.path_get_dirname(GLib.path_get_dirname(GLib.path_get_dirname(SELF)));
const [mode, scratch] = System.programArgs;

const write = (path, text) => {
    GLib.mkdir_with_parents(GLib.path_get_dirname(path), 0o700);
    GLib.file_set_contents(path, text);
};
const run = (...argv) => {
    const p = Gio.Subprocess.new(argv, Gio.SubprocessFlags.NONE);
    if (!p.wait_check(null)) throw new Error(argv.join(' '));
};
/** A copy of what the bar imports, with one built-in extension of version `n`. */
function tree(prefix, n) {
    GLib.mkdir_with_parents(prefix, 0o700);
    for (const d of ['workspace-bar', 'workspace-theme', 'workspace-launcher', 'workspace-search', 'workspace-portal', 'workspace-settings', 'config'])
        run('cp', '-a', '--', `${DESKTOP}/${d}`, `${prefix}/${d}`);
    run('rm', '-rf', '--', `${prefix}/workspace-bar/extensions`);
    // The bar refuses extensions in folders that others may write to.
    run('chmod', '-R', 'go-w', '--', prefix);
    write(`${prefix}/workspace-bar/probe-lib.js`, `export const v${n} = 'version ${n}';\n`);
    const ext = `${prefix}/workspace-bar/extensions/probe@workspace`;
    write(`${ext}/metadata.json`, JSON.stringify({
        uuid: 'probe@workspace', name: 'Probe', position: 'end', 'api-version': 1, autoMount: true,
    }));
    write(`${ext}/extension.js`, `import { v${n} } from '../../probe-lib.js';
export const enable = (ctx) => new ctx.Gtk.Label({ label: v${n} });\n`);
}

if (!mode) {
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: update.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    }
    let failed = 0;
    const one = (name, wanted) => {
        const dir = GLib.dir_make_tmp('workspace-update-XXXXXX');
        for (const d of ['runtime', 'state', 'data', 'config']) GLib.mkdir_with_parents(`${dir}/${d}`, 0o700);
        const launcher = new Gio.SubprocessLauncher({
            flags: Gio.SubprocessFlags.STDOUT_SILENCE | Gio.SubprocessFlags.STDERR_SILENCE,
        });
        launcher.setenv('XDG_RUNTIME_DIR', `${dir}/runtime`, true);
        const display = `:${440 + Math.floor(Math.random() * 400)}`;
        // --unixsocket instead of a port that listens on every interface.
        const server = launcher.spawnv([broadwayd, '--unixsocket', `${dir}/runtime/http.sock`, display]);
        try {
            const socket = `${dir}/runtime/broadway${Number(display.slice(1)) + 1}.socket`;
            for (let n = 0; n < 100 && !GLib.file_test(socket, GLib.FileTest.EXISTS); n++) GLib.usleep(20 * 1000);
            let env = GLib.get_environ();
            for (const [k, v] of [
                ['GIO_USE_VFS', 'local'], ['GTK_A11Y', 'none'],
                ['XDG_RUNTIME_DIR', `${dir}/runtime`], ['XDG_STATE_HOME', `${dir}/state`],
                ['XDG_DATA_HOME', `${dir}/data`], ['XDG_CONFIG_HOME', `${dir}/config`],
                ['GDK_BACKEND', 'broadway'], ['BROADWAY_DISPLAY', display],
                ['WAYLAND_DISPLAY', 'workspace-test-no-display'],
            ]) env = GLib.environ_setenv(env, k, v, true);
            for (const k of ['DISPLAY', 'WORKSPACE_ROOT', 'WORKSPACE_EXTENSION_ROOTS']) env = GLib.environ_unsetenv(env, k);
            const [, out, err, status] = GLib.spawn_sync(null,
                ['gjs', '-m', SELF, name, dir], env, GLib.SpawnFlags.SEARCH_PATH, null);
            const text = (b) => new TextDecoder().decode(b).trim();
            let code = 0;
            try { GLib.spawn_check_wait_status(status); } catch (e) { code = e.code; }
            const faults = `${dir}/state/workspace/bar/faults.json`;
            const crumb = `${dir}/runtime/workspace/bar-current-ext`;
            const blamed = GLib.file_test(crumb, GLib.FileTest.EXISTS) ? text(GLib.file_get_contents(crumb)[1]) : '';
            const ok = code === wanted && text(out).endsWith('done') && blamed === ''
                && !(GLib.file_test(faults, GLib.FileTest.EXISTS)
                    && /"quarantined": ?true/.test(text(GLib.file_get_contents(faults)[1])));
            print(`${ok ? 'ok  ' : 'FAIL'} ${name}`);
            if (!ok) {
                failed++;
                printerr(`ended with ${code}, wanted ${wanted}, blames "${blamed}"\n${text(out)}\n${text(err)}`);
            }
        } finally {
            server.force_exit();
            server.wait(null);
            run('rm', '-rf', '--', dir);
        }
    };
    one('installed', 1);
    one('checkout', 0);
    if (failed) System.exit(1);
} else {
    await child();
}

async function child() {
    if (!GLib.path_get_basename(scratch).startsWith('workspace-update-')
        || GLib.get_user_state_dir() !== `${scratch}/state`)
        throw new Error('refusing to touch real bar state');
    const prefix = `${scratch}/shell`;
    tree(prefix, 1);
    if (mode === 'checkout') write(`${prefix}/workspace-core/Cargo.toml`, '');
    const Gtk = (await import('gi://Gtk?version=4.0')).default;
    Gtk.init();
    const { ExtensionHost } = await import(`file://${prefix}/workspace-bar/extensions.js`);
    const wait = (ms) => new Promise((done) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        done();
        return GLib.SOURCE_REMOVE;
    }));
    const bar = async () => {
        const slots = { start: new Gtk.Box(), center: new Gtk.Box(), end: new Gtk.Box() };
        await new ExtensionHost({ slots, core: null, ws: null })._discoverAll();
        return () => slots.end.get_first_child()?.get_label?.()
            ?? slots.end.get_first_child()?.get_first_child?.()?.get_label?.() ?? '';
    };
    const until = async (cond, ms) => {
        for (let t = 0; t < ms && !cond(); t += 50) await wait(50);
        return cond();
    };
    const check = (ok, what) => {
        if (ok) return;
        printerr(`FAIL ${what}`);
        System.exit(9);
    };
    const shown = await bar();
    check(shown() === 'version 1', `the first bar shows "${shown()}"`);
    if (mode === 'checkout') {
        write(`${prefix}/workspace-bar/extensions/probe@workspace/extension.js`,
            "export const enable = (ctx) => new ctx.Gtk.Label({ label: 'edited' });\n");
        check(await until(() => shown() === 'edited', 5000), 'an edit in a checkout reloads');
        print('done');
        System.exit(0);
    }
    // The installer's two renames.
    tree(`${scratch}/new`, 2);
    run('mv', '-T', '--', `${prefix}/workspace-bar`, `${prefix}/.workspace-bar.old`);
    run('mv', '-T', '--', `${scratch}/new/workspace-bar`, `${prefix}/workspace-bar`);
    // Longer than the 2 s poll for a folder that went away.
    await wait(3000);
    check(shown() === 'version 1', `after the update the bar shows "${shown()}"`);
    print('done');
    // Another bar is importing an extension at that moment.
    const { crumbMark } = await import(`file://${prefix}/workspace-bar/faults.js`);
    crumbMark('other@workspace', 'import');
    await bar();
    check(false, 'a bar built after the update starts the bar again');
}
