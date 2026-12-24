// The question window of Settings on a private headless display (gtk4-broadwayd): which
// button answers what, what Escape means, and that an answer comes once.
// Run: dbus-run-session -- gjs -m desktop/workspace-settings/tests/dialog.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77 (the automake skip code).

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_DIALOG_TEST_CHILD';
if (!GLib.getenv(CHILD)) {
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: dialog.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    }
    const scratch = GLib.dir_make_tmp('workspace-dialog-test-XXXXXX');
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
        GLib.usleep(300 * 1000);
        while (GLib.MainContext.default().iteration(false)) { /* notice an exit */ }
        if (s.get_identifier() !== null) server = s;
        else s.wait(null);
    }
    if (!server) throw new Error('could not start gtk4-broadwayd');
    try {
        GLib.mkdir_with_parents(`${scratch}/workspace`, 0o700);
        GLib.file_set_contents(`${scratch}/workspace/config.json`, '{"bars":[]}');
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
    const same = (a, b, what) => {
        if (JSON.stringify(a) !== JSON.stringify(b)) throw new Error(`${what}: ${JSON.stringify(a)}, not ${JSON.stringify(b)}`);
    };
    const wait = (ms) => new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
        resolve();
        return GLib.SOURCE_REMOVE;
    }));
    const { default: Gtk } = await import('gi://Gtk?version=4.0');
    const { default: Gdk } = await import('gi://Gdk?version=4.0');
    Gtk.init();
    const { AskDialog } = await import('../lib/dialog.js');
    const { trialApply } = await import('../lib/trial.js');

    const windows = () => {
        const all = Gtk.Window.get_toplevels();
        return Array.from({ length: all.get_n_items() }, (_, i) => all.get_item(i));
    };
    const question = () => windows().find((w) => w.has_css_class('settings-question')) ?? null;
    const press = (label) => question()._buttons.find((b) => b.label === label).emit('clicked');
    const escape = () => {
        const list = question().observe_controllers();
        for (let i = 0; i < list.get_n_items(); i++) {
            const c = list.get_item(i);
            if (c instanceof Gtk.EventControllerKey && c.propagation_phase === Gtk.PropagationPhase.CAPTURE) {
                c.emit('key-pressed', Gdk.KEY_Escape, 9, 0);
                return;
            }
        }
    };
    const ask = (options, cancel = null) => {
        const answers = [];
        const d = new AskDialog({ message: 'Really?', detail: 'It is gone then.', ...options });
        d.choose(null, cancel, (from, result) => {
            try { answers.push(from.choose_finish(result)); } catch (e) { answers.push('dismissed'); }
        });
        return answers;
    };
    const two = { buttons: ['Cancel', 'Apply'], cancel_button: 0, default_button: 1 };

    let got = ask(two);
    same(question()._buttons.map((b) => b.has_css_class('suggested-action')), [false, true], 'the main button has the accent');
    press('Apply');
    await wait(50);
    same([got, question()], [[1], null], 'a button answers with its place and closes the window');

    got = ask(two);
    escape();
    same(got, [0], 'Escape cancels');
    got = ask(two);
    question().close();
    same(got, [0], 'so does closing the window');

    got = ask({ ...two, default_button: 0 });
    same(question()._buttons.some((b) => b.has_css_class('suggested-action')), false, 'a risky question invites no click');
    press('Cancel');
    same(got, [0], 'cancel');

    got = ask({});
    escape();
    same(got, ['dismissed'], 'a message without a choice is dismissed');

    const cancel = new Gio.Cancellable();
    got = ask(two, cancel);
    cancel.cancel();
    await wait(50);
    same([got, question()], [['dismissed'], null], 'a page that goes away takes its question with it');
    same(ask(two, cancel), ['dismissed'], 'and asks no new one');

    // The trial: every way but Keep brings the old setup back, once.
    const path = GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'config.json']);
    const write = (text) => GLib.file_set_contents(path, text);
    const read = () => new TextDecoder().decode(GLib.file_get_contents(path)[1]);
    let leave;
    const trial = (end) => {
        let reverted = 0;
        const problems = [];
        write('{"bars":[]}');
        const err = trialApply({ oops: (m) => problems.push(m), onTeardown: (fn) => { leave = fn; } }, {
            reason: 'pre-profile', what: 'the "Work" profile', onRevert: () => { reverted++; },
            apply: () => { write('{"bars":[1]}'); return null; },
        });
        same(err, null, 'the trial starts');
        same(question().title, 'Keep the "Work" profile?', 'the question');
        same(/^Your old setup comes back in (30|29) seconds\.$/.test(question()._text.label), true, 'the time left');
        end();
        same([question(), problems], [null, []], 'it ends without a problem');
        return [read(), reverted];
    };
    same(trial(() => press('Keep')), ['{"bars":[1]}', 0], 'Keep keeps');
    for (const [how, end] of [['Go back', () => press('Go back')], ['Escape', escape], ['closing it', () => question().close()], ['closing Settings', () => leave()]])
        same(trial(end), ['{"bars":[]}', 1], how);

    print('dialog.test.gjs: all assertions passed');
}
