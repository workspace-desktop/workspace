// Run with dbus-run-session -- gjs -m desktop/workspace-settings/tests/widgets.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';

const check = (v, name) => { if (!v) throw new Error(name); };
const wait = ms => new Promise(resolve => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
    resolve();
    return GLib.SOURCE_REMOVE;
}));

if (ARGV[0] !== '--child') {
    const bus = GLib.getenv('DBUS_SESSION_BUS_ADDRESS') ?? '';
    check(bus && !bus.includes('/run/user/'), 'Run with dbus-run-session');
    const display = GLib.find_program_in_path('gtk4-broadwayd');
    if (!display) System.exit(77);
    const dir = GLib.dir_make_tmp('widgets-test-XXXXXX');
    const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.NONE });
    for (const [k, v] of Object.entries({
        HOME: dir, XDG_RUNTIME_DIR: dir, XDG_CONFIG_HOME: `${dir}/config`, XDG_STATE_HOME: `${dir}/state`,
        XDG_CACHE_HOME: `${dir}/cache`, XDG_DATA_HOME: `${dir}/data`, GDK_BACKEND: 'broadway', BROADWAY_DISPLAY: ':32',
        WAYLAND_DISPLAY: 'wayland-nonexistent', GTK_A11Y: 'none', GSETTINGS_BACKEND: 'memory',
        GIO_USE_VFS: 'local', GSK_RENDERER: 'cairo', GDK_DEBUG: 'no-portals',
    })) launcher.setenv(k, v, true);
    const server = launcher.spawnv([display, '--unixsocket', dir + '/http', ':32']);
    try {
        for (let i = 0; i < 100 && !GLib.file_test(dir + '/http', GLib.FileTest.EXISTS); i++) await wait(10);
        launcher.spawnv(['gjs', '-m', GLib.filename_from_uri(import.meta.url)[0], '--child']).wait_check(null);
    } finally {
        server.force_exit();
        server.wait(null);
    }
} else {
    const { default: Gtk } = await import('gi://Gtk?version=4.0');
    const { buildWidgets } = await import('../pages/widgets.js');
    const store = await import('../../workspace-widgets/lib/store.js');
    check(Gtk.init_check(), 'private display');
    const window = new Gtk.Window({ title: 'Settings', default_width: 700, default_height: 800, css_classes: ['workspace-settings'] });
    const teardown = [];
    const said = [];
    const calls = [];
    const kept = new Set();
    let locked = false;
    const keyring = async (action, widget, key, host, value) => {
        calls.push([action, widget, key, host, value]);
        const id = `${widget} ${key} ${host}`;
        if (action === 'store') kept.add(id);
        if (action === 'clear') kept.delete(id);
        if (locked) return { ok: false, message: 'locked' };
        return { ok: action !== 'has' || kept.has(id), message: '' };
    };
    const ctx = { getWindow: () => window, oops: (m) => said.push(m), onTeardown: (f) => teardown.push(f) };
    const widget = buildWidgets(ctx, keyring);
    window.child = widget;
    window.present();
    await wait(200);
    const view = () => widget._view();
    const texts = (w) => [...(w instanceof Gtk.Label && w.get_mapped() ? [w.label] : []), ...[...children(w)].flatMap(texts)];
    function* children(w) { for (let c = w.get_first_child(); c; c = c.get_next_sibling()) yield c; }
    const find = (w, test) => { if (test(w)) return w; for (const c of children(w)) { const f = find(c, test); if (f) return f; } return null; };
    const shows = (t) => texts(widget).some((x) => x.includes(t));
    const button = (label) => find(widget, (w) => w instanceof Gtk.Button && w.label === label && w.get_mapped());

    // The list.
    check(view().rows.size === 5, `five widgets ship, not ${view().rows.size}`);
    check(shows('To-do') && shows('Weather') && !shows('Your widgets'), 'only the shipped ones');
    view().rows.get('to-do')._switch.active = true;
    check(store.placedIds().join() === 'to-do', 'the switch puts it on the desktop');
    view().rows.get('weather')._switch.active = true;
    await wait(700);
    check(view().rows.get('weather')._subtitle.label === 'It waits for your answer on the desktop.', 'a widget that asks says so');
    view().rows.get('weather')._switch.active = false;
    check(store.readPlace('weather') === null, 'and takes it off');

    // The prompt holds the guide and the commands.
    const { agentPrompt } = await import('../../workspace-widgets/lib/prompt.js');
    const prompt = agentPrompt('the next train');
    for (const t of ['the next train', ' check <id>', ' preview <id>', ' add <id>', '"refreshMinutes"', 'ctx.fetch']) check(prompt.includes(t), `the prompt has ${t}`);

    // A widget with every setting, a key and permissions.
    const dir = `${store.WIDGETS_DIR}/test-one`;
    GLib.mkdir_with_parents(dir, 0o755);
    const manifest = {
        name: 'Test one', description: 'It tests.', settings: [
            { key: 'title', type: 'text', label: 'Title' }, { key: 'at', type: 'url', label: 'Address' }, { key: 'many', type: 'number', label: 'How many', min: 1, max: 9, default: 3 },
            { key: 'big', type: 'switch', label: 'Large' }, { key: 'unit', type: 'choice', label: 'Unit', choices: [{ value: 'a', label: 'A' }, { value: 'b', label: 'B' }] },
            { key: 'where', type: 'folder', label: 'Place' }, { key: 'links', type: 'links', label: 'Links' },
        ],
        permissions: { web: ['api.example.com'], keys: { token: { label: 'Example token', host: 'api.example.com', header: 'Authorization' } }, open: { web: ['api.example.com'] } },
    };
    GLib.file_set_contents(`${dir}/widget.js`, 'export default () => "hi";');
    GLib.file_set_contents(`${dir}/widget.json`, JSON.stringify(manifest));
    await wait(700);
    check(view().rows.has('test-one') && shows('Your widgets'), 'a new folder shows up by itself');

    widget._openItem('test-one');
    await wait(300);
    check(shows('Read from api.example.com.') && shows('You have not allowed this yet') && !button('Take back'), 'what it may reach');
    const entry = find(widget, (w) => w instanceof Gtk.Entry);
    entry.text = 'Hello';
    check(store.readSettings(store.findWidget('test-one')).title === '', 'not on every key');
    await wait(900);
    check(store.readSettings(store.findWidget('test-one')).title === 'Hello', 'the text is saved');
    const address = find(widget, (w) => w instanceof Gtk.Entry && w !== entry);
    address.text = 'nonsense';
    await wait(900);
    check(shows('Write the whole address') && store.readSettings(store.findWidget('test-one')).at === '', 'a wrong address is not saved');
    address.text = 'https://example.com/a.json';
    await wait(50);
    check(!shows('Write the whole address'), 'and the note goes away');
    find(widget, (w) => w instanceof Gtk.SpinButton).value = 5;
    find(widget, (w) => w instanceof Gtk.DropDown).selected = 1;
    await wait(900);
    const now = store.readSettings(store.findWidget('test-one'));
    check(now.at === 'https://example.com/a.json' && now.many === 5 && now.unit === 'b' && now.title === 'Hello', JSON.stringify(now));

    // The key goes to the keyring and nowhere else.
    const row = view().keys.get('token');
    check(calls.some((c) => c[0] === 'has') && row._entry.visible && !row._save.sensitive, 'no key yet');
    row._entry.text = 'very-secret-key';
    row._save.emit('clicked');
    await wait(400);
    check(kept.has('test-one token api.example.com') && !row._entry.visible && row._remove.visible && row._entry.text === '', 'the key is kept');
    const [, out, , status] = GLib.spawn_sync(null, ['grep', '-rl', 'very-secret-key', GLib.get_home_dir()], null, GLib.SpawnFlags.SEARCH_PATH, null);
    // grep ends with 1 when it read everything and found nothing.
    check(out.length === 0 && status >> 8 === 1, `the key is in no file: ${status} ${new TextDecoder().decode(out)}`);
    row._remove.emit('clicked');
    await wait(100);
    check(kept.size === 0 && row._entry.visible, 'and can be removed');

    // Allowed, then taken back.
    const w = store.findWidget('test-one');
    store.writePlace('test-one', {});
    store.allow(w);
    store.writeLast('test-one', { tree: null, at: 0, next: 0, error: { message: 'No answer from api.example.com' } });
    await wait(700);
    check(shows('No answer from api.example.com') && view().onSwitch.active, 'the last error shows');
    button('Take back').emit('clicked');
    await wait(700);
    check(!store.isAllowed(w) && store.readPlace('test-one') === null && !view().onSwitch.active, 'taken back, and off the desktop');

    // An agent changes the file: the page follows. A mistake shows with its line.
    GLib.file_set_contents(`${dir}/widget.json`, '{\n  "name": "Test one",\n  "descr": "x"\n}');
    await wait(700);
    check(shows('Line 3 of widget.json'), 'the mistake and its line');
    GLib.file_set_contents(`${dir}/widget.json`, '{\n  "name": "Test one",\n  "description": "x",\n  "size": "x"\n}');
    await wait(700);
    check(shows('Line 4 of widget.json') && !shows('Line 3 of widget.json'), 'the next mistake');

    // A copy of a shipped widget belongs to the user.
    widget._openItem('weather');
    await wait(200);
    check(!button('Delete…'), 'a shipped widget cannot be deleted');
    button('Make a copy').emit('clicked');
    await wait(300);
    const two = store.findWidget('weather-copy');
    check(two?.manifest?.name === 'Weather 2' && !two.builtin && GLib.file_test(`${two.dir}/rain.svg`, GLib.FileTest.EXISTS) && view().id === 'weather-copy' && button('Delete…'), 'a copy');

    // Delete takes every key and the pictures it saved, not only what widget.json names.
    const pics = `${GLib.get_user_cache_dir()}/workspace/widgets/weather-copy`;
    GLib.mkdir_with_parents(pics, 0o700);
    GLib.file_set_contents(`${pics}/a1b2`, 'picture');
    // With a locked keyring it stays, so the person can try again.
    locked = true;
    await widget._forget('weather-copy');
    check(store.findWidget('weather-copy') && said.splice(0).join().includes('was not deleted'), 'nothing goes without its keys');
    locked = false;
    await widget._forget('weather-copy');
    await wait(200);
    check(calls.some(([a, w]) => a === 'forget' && w === 'weather-copy'), `every key is cleared: ${JSON.stringify(calls)}`);
    check(!GLib.file_test(pics, GLib.FileTest.EXISTS), 'the saved pictures are gone');
    check(!store.findWidget('weather-copy'), 'the widget is gone');

    check(said.length === 0, said.join());
    for (const f of teardown) f();
    print('ok');
}
