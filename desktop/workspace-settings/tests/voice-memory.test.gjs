// The Voice memory page with a fake voice program and a private headless display.
// Run: dbus-run-session -- gjs -m desktop/workspace-settings/tests/voice-memory.test.gjs
// Without gtk4-broadwayd it prints "SKIP:" and exits 77 (the automake skip code).
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import System from 'system';

const CHILD = 'WORKSPACE_VOICE_MEMORY_TEST_CHILD';
const self = GLib.filename_from_uri(import.meta.url)[0];
const read = path => new TextDecoder().decode(GLib.file_get_contents(path)[1]);

if (!GLib.getenv(CHILD)) {
    const broadwayd = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadwayd) {
        printerr('SKIP: voice-memory.test.gjs needs gtk4-broadwayd (Debian/Ubuntu: libgtk-4-bin)');
        System.exit(77);
    }
    const dir = GLib.dir_make_tmp('workspace-voice-memory-XXXXXX');
    const display = `:${40 + Math.floor(Math.random() * 400)}`;
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDOUT_SILENCE });
    launcher.setenv('XDG_RUNTIME_DIR', dir, true);
    const server = launcher.spawnv([broadwayd, '--unixsocket', `${dir}/http.sock`, display]);
    try {
        GLib.usleep(300000);
        // It does what the real one does with the same file name, so the page sees the change.
        GLib.file_set_contents(`${dir}/workspace-voice`, `#!/usr/bin/env python3
import json, os, sys
folder = os.environ['XDG_STATE_HOME'] + '/workspace/voice-memory'
path = folder + '/memory.json'
cmd, *rest = sys.argv[2:]
assert sys.argv[1] == '--memory'
open(os.environ['XDG_STATE_HOME'] + '/calls', 'a').write(' '.join(sys.argv[2:]) + '\\n')
doc = json.load(open(path))
if 'error' in doc:
    print(json.dumps({'ok': False, 'error': doc['error']}))
    sys.exit(1)
if cmd == 'remove':
    for kind in ('facts', 'requests'):
        doc[kind] = [e for e in doc[kind] if e['id'] != int(rest[0])]
elif cmd == 'clear':
    doc = {'facts': [], 'requests': [], 'damaged': False}
if cmd != 'list':
    open(path + '.new', 'w').write(json.dumps(doc))
    os.rename(path + '.new', path)
    doc = {}
print(json.dumps({'ok': True, **doc}))
`);
        GLib.chmod(`${dir}/workspace-voice`, 0o700);
        let env = GLib.get_environ();
        for (const [k, v] of [[CHILD, '1'], ['WORKSPACE_CONFIG', `${dir}/config.json`], ['WORKSPACE_ROOT', dir],
            ['WORKSPACE_VOICE_BIN', `${dir}/workspace-voice`], ['XDG_STATE_HOME', dir], ['XDG_CONFIG_HOME', dir],
            ['XDG_DATA_HOME', dir], ['XDG_CACHE_HOME', dir], ['XDG_RUNTIME_DIR', dir], ['GTK_A11Y', 'none'],
            ['GDK_DEBUG', 'no-portals'], ['GIO_USE_VFS', 'local'], ['GDK_BACKEND', 'broadway'], ['BROADWAY_DISPLAY', display],
        ]) env = GLib.environ_setenv(env, k, v, true);
        for (const k of ['WAYLAND_DISPLAY', 'DISPLAY']) env = GLib.environ_unsetenv(env, k);
        const [, out, err, status] = GLib.spawn_sync(null, ['gjs', '-m', self], env, GLib.SpawnFlags.SEARCH_PATH, null);
        const text = bytes => new TextDecoder().decode(bytes).trim();
        if (text(out)) print(text(out));
        if (text(err)) printerr(text(err));
        GLib.spawn_check_wait_status(status);
    } finally {
        // Only the server this test started.
        server.force_exit();
        server.wait(null);
    }
    System.exit(0);
}

const { default: Gtk } = await import('gi://Gtk?version=4.0');
const { default: page, readMemory, when, about } = await import('../pages/voice-memory.js');
const dir = GLib.getenv('XDG_STATE_HOME');
const config = `${dir}/config.json`;
const memory = `${dir}/workspace/voice-memory/memory.json`;
const check = (ok, name) => {
    if (!ok) throw new Error(name);
    print(`ok - ${name}`);
};
async function until(done, name) {
    for (let i = 0; i < 400 && !done(); i++)
        await new Promise(resolve => GLib.timeout_add(0, 10, () => { resolve(); return GLib.SOURCE_REMOVE; }));
    check(done(), name);
}

async function run() {
    check(Gtk.init_check(), 'private display');
    const on = { enabled: true, days: 30 };
    for (const bad of [undefined, null, 'corrupt', {}, { voiceMemory: [] }, { voiceMemory: { enabled: 1 } }])
        check(JSON.stringify(readMemory(bad)) === JSON.stringify(on), `default for ${JSON.stringify(bad)}`);
    for (const days of [0, 366, 1.5, '7'])
        check(readMemory({ voiceMemory: { days } }).days === 365, `${JSON.stringify(days)} days delete nothing early`);
    const at = (...d) => GLib.DateTime.new_local(...d, 0);
    const now = at(2026, 12, 17, 9, 30);
    const names = [[2026, 12, 17, 0, 5], [2026, 12, 16, 23, 59], [2026, 12, 3, 8, 0], [2025, 12, 3, 8, 0], [2026, 12, 18, 9, 14]]
        .map(d => when(at(...d).to_unix(), now));
    const month = now.format('%B');
    check(names.join('|') === `Today, 00:05|Yesterday, 23:59|3 ${month}, 08:00|3 ${month} 2025, 08:00|18 ${month}, 09:14`, 'times');
    const time = now.to_unix();
    check(about({ when: time, answer: ' a b ', by: 'chatgpt' }, now) === 'Today, 09:30. ChatGPT answered: a b' &&
        about({ when: time, answer: 'a', by: 'local', claude: true }, now) === 'Today, 09:30. Claude answered: a' &&
        about({ when: time, answer: '', by: null }, now) === 'Today, 09:30. No answer.', 'request details');

    GLib.mkdir_with_parents(GLib.path_get_dirname(memory), 0o700);
    const put = doc => {
        GLib.file_set_contents(memory, JSON.stringify(doc));
    };
    const seconds = Math.floor(Date.now() / 1000);
    const requests = [...Array(25)].map((_, i) => ({ id: i + 10, when: seconds, request: `Request ${i}`, answer: 'Yes.', by: 'chatgpt' }));
    requests[20].answer = `https://example.org/${'a1b2'.repeat(60)}`;
    requests[21].request = 'x'.repeat(1000);
    put({ facts: [
        { id: 1, when: seconds, text: 'my <b>calendar</b> is the blue one', by: 'chatgpt' },
        { id: 2, when: seconds, text: 'my doctor is in Altona', by: 'local' },
        { id: 3, when: seconds, text: 'my bike is red', by: 'local', claude: true },
    ], requests, damaged: true });
    GLib.file_set_contents(config, JSON.stringify({ bars: [] }));
    const errors = [];
    const window = new Gtk.Window({ default_width: 700, default_height: 700 });
    let close;
    const widget = page.build({ getWindow: () => window, oops: e => errors.push(e), onTeardown: f => { close = f; } });
    const rows = () => {
        const found = new Map();
        const visit = w => {
            if (!w.visible) return;
            if (w._title) found.set(w._title.label, w);
            for (let c = w.get_first_child(); c; c = c.get_next_sibling()) visit(c);
        };
        visit(widget);
        return found;
    };
    const calls = () => read(`${dir}/calls`).trim().split('\n');
    const button = title => rows().get(title).get_last_child();
    window.set_child(widget);
    window.present();
    await until(() => rows().has('Request 24'), 'the newest request shows');
    check(rows().has('my <b>calendar</b> is the blue one'), 'words are text and not markup');
    check(rows().get('my doctor is in Altona')._subtitle.label.endsWith('ChatGPT and Claude do not get this.'), 'local fact has a note');
    check(rows().get('my bike is red')._subtitle.label.endsWith(' ChatGPT does not get this.'), 'what Claude heard has its own note');
    check(rows().has('Request 5') && !rows().has('Request 4'), 'only the newest 20 at first');
    check(widget.measure(Gtk.Orientation.HORIZONTAL, -1)[0] < 700, 'long words do not make the window wider');
    check(rows().get('Passwords and codes')._subtitle.label.includes('It can miss one'), 'the page promises nothing false');
    check(rows().has('The memory file was damaged'), 'damaged file is mentioned');
    check(JSON.stringify(JSON.parse(read(config))) === '{"bars":[]}', 'opening the page writes nothing');

    button('my doctor is in Altona').emit('clicked');
    await until(() => !rows().has('my doctor is in Altona'), 'delete one fact');
    check(calls().includes('remove 2') && !read(memory).includes('Altona'), 'the command has a number and no words');
    // Voice itself changes the file.
    const doc = JSON.parse(read(memory));
    put({ ...doc, requests: [...doc.requests, { id: 99, when: seconds, request: 'Said just now', answer: '', by: null }] });
    await until(() => rows().has('Said just now'), 'a new request appears by itself');

    rows().get('Keep requests for')._dropdown.selected = 0;
    check(JSON.stringify(JSON.parse(read(config)).voiceMemory) === '{"enabled":true,"days":7}', 'days are saved');
    rows().get('Remember conversations')._switch.active = false;
    check(JSON.parse(read(config)).voiceMemory.enabled === false && !rows().get('Keep requests for')._dropdown.is_sensitive(), 'off');
    GLib.file_set_contents(config, '{');
    rows().get('Remember conversations')._switch.active = true;
    check(errors.length === 1 && read(config) === '{', 'a broken config stays as it is');
    GLib.file_set_contents(config, '{"voiceMemory":{"days":7,"later":[1]}}');
    rows().get('Keep requests for')._dropdown.selected = 2;
    check(read(config).replace(/\s/g, '').includes('"later":[1]'), 'a key this page does not know stays');
    GLib.file_set_contents(config, '{"voiceMemory":{"days":45}}');

    put({ error: 'newer' });
    await until(() => rows().has('Voice memory is not available'), 'a newer file has a reason');
    check(!rows().has('Request 24') && button('Delete everything').is_sensitive(), 'it can still be deleted');
    put({ facts: [], requests: [] });
    await until(() => rows().has('No facts yet'), 'empty state');
    check(!button('Delete everything').is_sensitive() && !rows().has('The memory file was damaged'), 'nothing to delete');
    check(rows().get('Keep requests for')._dropdown.selected !== undefined, 'days row stays');

    window.set_child(null);
    const before = calls().length;
    put({ facts: [], requests });
    await new Promise(resolve => GLib.timeout_add(0, 500, () => { resolve(); return GLib.SOURCE_REMOVE; }));
    check(calls().length === before, 'nothing runs while the page is hidden');
    close();
    window.destroy();
}

try {
    await run();
} catch (e) {
    printerr(`${e.message}\n${e.stack}`);
    System.exit(1);
}
