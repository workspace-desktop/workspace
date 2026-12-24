// Run on a private session bus. All writes and the fake pack helper use scratch directories.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const dir = GLib.dir_make_tmp('workspace-voice-test-XXXXXX');
const path = `${dir}/config.json`;
const helper = `${dir}/workspace-voice`;
GLib.setenv('WORKSPACE_CONFIG', path, true);
GLib.setenv('WORKSPACE_ROOT', dir, true);
GLib.setenv('WORKSPACE_VOICE_BIN', helper, true);
GLib.setenv('XDG_DATA_HOME', dir, true);
GLib.setenv('XDG_CONFIG_HOME', dir, true);
GLib.setenv('XDG_STATE_HOME', dir, true);
const widgets = ARGV[0] === '--widgets';
if (!widgets) GLib.setenv('XDG_RUNTIME_DIR', dir, true);
GLib.setenv('XDG_CACHE_HOME', dir, true);
GLib.setenv('GTK_A11Y', 'none', true);
GLib.setenv('GDK_BACKEND', 'broadway', true);
GLib.setenv('BROADWAY_DISPLAY', ':71', true);
const here = Gio.File.new_for_uri(import.meta.url).get_parent().get_path();
const read = p => JSON.parse(new TextDecoder().decode(GLib.file_get_contents(p)[1]));
const write = doc => GLib.file_set_contents(path, JSON.stringify(doc));
let count = 0;
function check(value, name) {
    if (!value) throw new Error(name);
    count++;
}

const { microphoneChoices, readVoice, saveVoice, saveAnswers, roomTalk, helperPath, installed, installPack, packMegabytes, parseModels, listModels, recommended, defaults } = await import('../lib/voice.js');
const { default: page } = await import('../pages/voice.js');

function checkWidgets() {
    const broadway = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadway) return;
    const server = Gio.Subprocess.new([broadway, '--unixsocket', `${dir}/http.sock`, ':71'],
        Gio.SubprocessFlags.STDOUT_SILENCE);
    try {
        for (let i = 0; i < 50 && !GLib.file_test(`${dir}/http.sock`, GLib.FileTest.EXISTS); i++)
            GLib.usleep(10000);
        const child = Gio.Subprocess.new(['gjs', '-m', GLib.filename_from_uri(import.meta.url)[0], '--widgets'],
            Gio.SubprocessFlags.NONE);
        check(child.wait_check(null), 'widget tests');
    } finally {
        server.force_exit();
        server.wait(null);
    }
}

// The shipped list is Core's. This page may only ask Core to change it.
async function checkLimits(Gtk, widget, rows, visit, errors) {
    const { cleanEntry, shipped } = await import('../lib/voice-limits.js');
    for (const [typed, entry] of [['https://www.Shop.example/cart?a=1', 'shop.example'], ['me@shop.example:8443', 'shop.example'],
        [' org.gnome.Calendar ', 'org.gnome.calendar'], ['x', null], ['https://', null]])
        check(cleanEntry(typed) === entry, `typed ${typed}`);

    const asked = [];
    let open = ['paypal'];
    let answer = true;
    const core = Gio.DBusExportedObject.wrapJSObject(`<node><interface name="org.workspacedesktop.Core1">
        <method name="VoiceAllowed"><arg type="as" direction="out"/></method>
        <method name="AllowVoice"><arg type="s" direction="in"/><arg type="b" direction="in"/><arg type="b" direction="out"/></method>
        </interface></node>`, {
        VoiceAllowed: () => open,
        AllowVoice(entry, allow) {
            asked.push([entry, allow]);
            if (answer) open = allow ? [...open, entry] : open.filter(e => e !== entry);
            return answer;
        },
    });
    core.export(Gio.DBus.session, '/org/workspacedesktop/Core');
    const name = Gio.DBus.session.own_name('org.workspacedesktop.Core', Gio.BusNameOwnerFlags.NONE, null, null);
    const window = new Gtk.Window({ child: widget });
    window.present();
    const button = label => {
        let found = null;
        const look = w => {
            if (w instanceof Gtk.Button && w.label === label) found = w;
            for (let child = w.get_first_child(); child; child = child.get_next_sibling()) look(child);
        };
        look(widget);
        return found;
    };
    const expand = w => {
        if (w instanceof Gtk.Expander) w.expanded = true;
        for (let child = w.get_first_child(); child; child = child.get_next_sibling()) expand(child);
    };
    expand(widget);
    await until(() => button('paypal, open'), 'an opened entry shows');
    check(!button('bitwarden').sensitive && button('klarna').sensitive, 'password managers stay closed');
    check(button('ends in bank'), 'a name with a star is spelled out');
    answer = false;
    button('klarna').emit('clicked');
    check(!button('paypal, open').sensitive, 'one question at a time');
    await until(() => button('klarna')?.sensitive, 'a no keeps it closed');
    answer = true;
    button('klarna').emit('clicked');
    await until(() => button('klarna, open'), 'a yes opens it');
    button('paypal, open').emit('clicked');
    await until(() => button('paypal'), 'it closes again');
    check(JSON.stringify(asked) === '[["klarna",true],["klarna",true],["paypal",false]]', 'Core was asked each time');
    check(read(path).agent.live.never === undefined, 'the page does not write about shipped entries');

    visit(widget);
    const [field, add] = [...function* (w) {
        for (let child = w.get_first_child(); child; child = child.get_next_sibling()) yield child;
    }(rows.get('Add an app or a site').get_last_child())];
    for (const typed of ['https://www.shop.example/cart', 'shop.example']) {
        field.text = typed;
        add.emit('clicked');
    }
    check(read(path).agent.live.never.join() === 'shop.example' && read(path).agent.live.enabled !== undefined,
        'an own entry is saved once, next to the switches');
    visit(widget);
    rows.get('shop.example').get_last_child().emit('clicked');
    check(read(path).agent.live.never.length === 0 && !errors.length, 'and can go again');
    const all = shipped();
    check(all.never.some(g => g.fixed) && all.ask.length === 1, 'the list is readable');
    window.set_child(null);
    window.destroy();
    core.unexport();
    Gio.DBus.session.unown_name(name);
}

async function runWidgets() {
    const { default: Gtk } = await import('gi://Gtk?version=4.0');
    write({ bars: [] });
    check(Gtk.init_check(), 'private GTK display');
    let close;
    const errors = [];
    const widget = page.build({
        onTeardown: fn => { close = fn; },
        oops: error => errors.push(error),
    });
    const rows = new Map();
    function visit(w) {
        if (w._title) rows.set(w._title.get_label(), w);
        for (let child = w.get_first_child(); child; child = child.get_next_sibling()) visit(child);
    }
    const { localPicker } = await import('../lib/voice-picker.js');
    const picker = localPicker({}, () => {}, () => {});
    const planner = 'qwen3.5:9b';
    const automatic = { model: 'workspace-auto', format: 'tools' };
    picker.load([{ name: planner, size: 6000000000 }], { vram: 24 * 2 ** 30 }, automatic, planner);
    visit(picker.widget);
    check(picker.choice(automatic)?.model === automatic.model && rows.has('Best for this PC'), 'automatic choice');
    picker.load([], {}, automatic, null);
    visit(picker.widget);
    const helper = GLib.build_filenamev([GLib.get_user_data_dir(), 'best-model']);
    GLib.file_set_contents(helper, '#!/bin/sh\nprintf "granite4.1:8b\\nqwen3.5:9b\\n"\n');
    GLib.chmod(helper, 0o700);
    const before = GLib.getenv('WORKSPACE_VOICE_BIN');
    GLib.setenv('WORKSPACE_VOICE_BIN', helper, true);
    const { bestLiveModel, defaults } = await import('../lib/voice.js');
    for (const [enabled, name] of [[false, 'granite4.1:8b'], [true, 'qwen3.5:9b']]) {
        write({ agent: { live: { enabled } } });
        check(await bestLiveModel(defaults.baseUrl, null) === name, `names ${name}`);
    }
    write({ bars: [] });
    if (before === null) GLib.unsetenv('WORKSPACE_VOICE_BIN');
    else GLib.setenv('WORKSPACE_VOICE_BIN', before, true);
    check(!picker.choice(automatic) && rows.get('Best for this PC')._subtitle.label.includes('free graphics memory'),
        'missing set has a reason');
    visit(widget);
    const speech = rows.get('Speech recognition');
    check(!speech.get_sensitive() && speech._subtitle.get_label() === 'Unavailable', 'no helper');
    const main = rows.get('Voice and doodle');
    check(!main._switch.get_sensitive() && main._subtitle.get_label().includes('no voice support'), 'switch says why');
    const live = rows.get('Let Voice work on a screen of its own')._switch;
    const see = rows.get('Let Voice see my screen')._switch;
    const use = rows.get('Let Voice use my apps')._switch;
    const level = () => read(path).agent.live.realScreen;
    check(!live.active && !see.active && !use.active && !use.sensitive, 'live control starts off');
    const strict = rows.get('Ask before every step')._switch;
    check(!strict.active && !strict.sensitive, 'strict confirmations start off');
    live.active = true;
    strict.active = true;
    check(strict.sensitive && read(path).agent.live.askEachStep === true, 'strict confirmations can be enabled');
    strict.active = false;
    check(read(path).agent.live.enabled === true && !level(), 'hidden work can run alone');
    live.active = false;
    see.active = true;
    check(level() === 'see' && read(path).agent.live.enabled === true && live.active && !use.active,
        'one switch is enough to look, and gives no hands');
    use.active = true;
    check(level() === 'use' && see.active, 'the second switch gives the hands');
    use.active = false;
    check(level() === 'see' && see.active, 'and takes them back');
    see.active = false;
    check(level() === 'off' && live.active && !use.sensitive, 'its own screen stays on');
    see.active = true;
    use.active = true;
    live.active = false;
    check(level() === 'off' && !see.active && !use.active, 'no task screen, no use of the real one');
    // The one switch of an older version. The page says once what changed.
    const changed = rows.get('Voice can now only look at your screen');
    const old = read(path);
    old.agent.live = { enabled: true, realApps: true, never: ['shop.example'] };
    write(old);
    check(!changed.visible, 'nothing to say before that');
    const home = new Gtk.Window({ child: widget });
    const show = on => {
        home.visible = on;
        while (GLib.MainContext.default().iteration(false));
    };
    show(true);
    const { realApps, ...rest } = read(path).agent.live;
    check(realApps === undefined && JSON.stringify(rest) === '{"enabled":true,"never":["shop.example"],"realScreen":"see"}',
        'the old switch becomes the first level');
    check(changed.visible && see.active && !use.active, 'and the page says so');
    use.active = true;
    check(!changed.visible, 'until the second switch is on');
    show(false);
    const own = read(path);
    delete own.agent.live.never;
    write(own);
    show(true);
    check(!changed.visible && level() === 'use', 'and not again');
    live.active = false;
    home.set_child(null);
    home.destroy();
    await checkLimits(Gtk, widget, rows, visit, errors);
    const shown = rows.get('Show the assistant')._switch;
    const size = rows.get('Size')._dropdown;
    const accent = rows.get('Use my accent color')._switch;
    check(shown.active && size.selected === 1 && !accent.active, 'the assistant is on by default');
    size.selected = 2;
    accent.active = true;
    check(read(path).assistant.size === 96 && read(path).assistant.accent === true, 'assistant look is saved');
    shown.active = false;
    check(read(path).assistant.show === false && !size.is_sensitive() && !accent.is_sensitive()
        && rows.get('Size')._subtitle.label.startsWith('Turn on Show the assistant'), 'hidden assistant explains its settings');
    shown.active = true;
    check(size.is_sensitive() && read(path).assistant.size === 96, 'showing it again keeps the look');
    const counts = rows.get('While Voice stays on, answer')._dropdown;
    const line = text => {
        let found = false;
        const look = w => {
            if (w instanceof Gtk.Label && w.label.includes(text)) found = true;
            for (let child = w.get_first_child(); child; child = child.get_next_sibling()) look(child);
        };
        look(widget);
        return found;
    };
    check(counts.selected === 0 && line('Voice drops other talk'), 'only with the name at first');
    counts.selected = 1;
    check(read(path).voiceAnswers === 'everything' && line('goes to the model on this computer and stays here.'), 'every sentence');
    counts.selected = 0;
    check(!('voiceAnswers' in read(path)) && line('Voice drops other talk'), 'and back');
    const binding = rows.get('Hold to talk')._dropdown;
    check(binding.get_selected() === 2, 'F8 selected');
    GLib.file_set_contents(path, '{');
    binding.set_selected(0);
    check(errors.length > 0 && binding.get_selected() === 2, 'failed write restores the control');
    write({ bars: [] });
    close();
    binding.set_selected(3);
    check(!('voice' in read(path)), 'no write after page teardown');
    const { default: magic } = await import('../pages/magic-cursor.js');
    const window = new Gtk.Window({ title: 'Settings' });
    window.set_child(magic.build({ getWindow: () => window, onTeardown: fn => { close = fn; } }));
    window.present();
    visit(window);
    const edit = rows.get('Presets').get_last_child();
    edit.emit('clicked');
    edit.emit('clicked');
    const dialogs = () => [...Gtk.Window.get_toplevels()].filter(w => w.transient_for === window);
    await until(() => dialogs().length, 'preset editor opens');
    check(dialogs().length === 1, 'double click opens one editor');
    dialogs()[0].close();
    rows.get('Shape sensitivity')._scale.set_value(4);
    check(read(path).agent?.magicCursor?.shapeSensitivity === 'high', 'shape sensitivity saves on its own');
    const controllers = rows.get('Try it here').observe_controllers();
    const motion = Array.from({ length: controllers.get_n_items() }, (_, i) => controllers.get_item(i))
        .find(c => c instanceof Gtk.EventControllerMotion);
    motion.emit('enter', 0, 0);
    motion.emit('enter', 1, 0);
    check(window.title === 'Try Magic Cursor', 'practice title');
    motion.emit('leave');
    check(window.title === 'Settings', 'restore title after two enters');
    motion.emit('enter', 0, 0);
    close();
    check(window.title === 'Settings', 'restore title on teardown');
    window.destroy();
    await runSetup(Gtk);
    const { testAccount } = await import('./chatgpt-widget.js');
    await testAccount(Gtk, dir, check, until);
    const { testClaude } = await import('./claude-widget.js');
    await testClaude(Gtk, dir, check, until);
}

// Answers every request with `body` like Ollama does, on a free loopback port.
function fakeServer(body) {
    const service = new Gio.SocketService();
    const address = Gio.InetSocketAddress.new_from_string('127.0.0.1', 0);
    const [, bound] = service.add_address(address, Gio.SocketType.STREAM, Gio.SocketProtocol.TCP, null);
    const requests = [];
    service.connect('incoming', (_s, connection) => {
        connection.get_input_stream().read_bytes_async(4096, GLib.PRIORITY_DEFAULT, null, (input, result) => {
            requests.push(new TextDecoder().decode(input.read_bytes_finish(result).get_data()).split('\r\n')[0]);
            connection.get_output_stream().write_all(
                `HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: ${body.length}\r\n\r\n${body}`, null);
            connection.close(null);
        });
        return false;
    });
    service.start();
    return { service, requests, url: `http://127.0.0.1:${bound.get_port()}/v1` };
}

async function until(done, name) {
    for (let i = 0; i < 300 && !done(); i++)
        await new Promise(resolve => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 10, () => { resolve(); return GLib.SOURCE_REMOVE; }));
    check(done(), name);
}

// One click downloads the speech model, picks the language model and turns voice on.
async function runSetup(Gtk) {
    GLib.mkdir_with_parents(`${dir}/config`, 0o700);
    GLib.file_set_contents(`${dir}/config/voice-packs.json`, JSON.stringify({
        shared: [], preview: { parakeet: 'moonshine-small' }, packs: {
            'moonshine-small': [{ name: 'model', bytes: 4 }], 'moonshine-tiny': [{ name: 'model', bytes: 4 }],
            parakeet: [{ name: 'encoder', bytes: 843000000 }],
        },
    }));
    GLib.file_set_contents(`${dir}/config/local-models.json`,
        GLib.file_get_contents(`${here}/../../config/local-models.json`)[1]);
    GLib.file_set_contents(helper, `#!/bin/sh
if [ "$1" = --try-model ]; then
    cat > "${dir}/request"
    if [ -f "${dir}/wait" ]; then exec sleep 15; fi
    if grep -q '"claude":' "${dir}/request"; then echo '{"error":"noCredit"}'
    elif grep -q chatgptModel "${dir}/request"; then echo '{"error":"quota"}'
    else echo '{"ok":true}'; fi
    exit 0
fi
if [ "$1" = --claude ]; then
    [ "$2" = check ] && cat > /dev/null && touch "${dir}/key"
    [ "$2" = remove ] && rm "${dir}/key"
    if [ -f "${dir}/key" ]; then
        echo '{"saved":true,"models":[{"id":"claude-haiku-5-5","name":"Haiku 5.5","pictures":true},{"id":"claude-opus-5-5","name":"Opus 5.5","pictures":true}],"answers":"claude-haiku-5-5","screen":"claude-opus-5-5","usage":[]}'
    else echo '{"saved":false}'; fi
    exit 0
fi
if [ "$1" = --chatgpt ]; then
    echo '{"accounts":[{"profile":"${'a'.repeat(32)}","label":"Test","signedIn":true,"welcomed":true}],"models":[{"slug":"luna","name":"Luna"}]}'
    exit 0
fi
if [ "$1" = --watch-microphones ]; then
    if [ -f "$XDG_DATA_HOME/exits" ]; then
        printf x >> "$XDG_DATA_HOME/exits"
        exit 1
    fi
    echo '{"default":"hdmi","sources":[{"name":"hdmi","description":"HDMI Capture"},{"name":"usb.1","description":"USB Mixer"}]}'
    exec sleep 30
fi
[ "$1" = --pack-download ] && [ "$2" = moonshine-small ] || exit 1
mkdir -p "$XDG_DATA_HOME/workspace/voice/$2" && printf demo > "$XDG_DATA_HOME/workspace/voice/$2/model"
echo '{"ok":true,"id":"moonshine-small","status":"ready"}'
`);
    Gio.File.new_for_path(helper).set_attribute_uint32('unix::mode', 0o700, Gio.FileQueryInfoFlags.NONE, null);
    const server = fakeServer(JSON.stringify({ models: [
        { name: 'chatty:1b', capabilities: ['completion'] },
        { name: 'images:latest', capabilities: ['vision'] },
        { name: 'search', capabilities: ['embedding'] },
        { name: 'speech', capabilities: ['audio'] },
        { name: 'huge:70b', capabilities: ['completion'], size: 900e9 },
        { name: 'private:cloud', capabilities: ['completion'] },
        { name: 'granite4.1:3b', capabilities: ['completion', 'tools'] },
    ] }));
    write({ bars: [], voice: { baseUrl: server.url } });
    let close;
    const errors = [];
    let offered;
    const widget = page.build({
        onTeardown: fn => { close = fn; }, oops: error => errors.push(error), getWindow: () => window,
        openPage: (id, section) => ({ offerModel: name => { offered = [id, section, name]; } }),
    });
    const window = new Gtk.Window({ child: widget });
    window.present();
    const rows = new Map();
    (function visit(w) {
        if (w._title) rows.set(w._title.get_label(), w);
        for (let child = w.get_first_child(); child; child = child.get_next_sibling()) visit(child);
    })(widget);
    const main = rows.get('Voice and doodle');
    function find(name, w = widget) {
        if (w._title?.label === name || w instanceof Gtk.Button && w.label === name ||
            w instanceof Gtk.SearchEntry && name === 'search field') return w;
        for (let child = w.get_first_child(); child; child = child.get_next_sibling()) {
            const found = find(name, child);
            if (found) return found;
        }
        return null;
    }
    const recognition = rows.get('Speech recognition');
    recognition._dropdown.set_selected(2);
    check(readVoice().config.speech === 'parakeet' && recognition._dropdown.get_selected_item().get_string().includes('843 MB')
        && recognition._subtitle.label.includes('German'), 'choose accurate speech before download');
    recognition._dropdown.set_selected(0);
    const radio = name => find(name)?.get_parent();
    const click = label => find(label).emit('clicked');
    const subtitle = name => find(name)?._subtitle.label || '';
    const test = () => subtitle('Test without a microphone');
    await until(() => main._switch.get_sensitive(), 'the recommended model unlocks the switch');
    check(main._subtitle.get_label().includes('downloads a speech model'), 'download announced');
    check(radio('Granite 4.1 3B').active && subtitle('Granite 4.1 3B').includes('37 of 40'), 'recommended model shown');
    const { fit } = await import('../lib/models.js');
    const { thisComputer } = await import('../lib/ollama.js');
    if (fit(5347933017, await thisComputer()) === 'big') {
        check(!find('Granite 4.1 8B'), 'the larger model is not offered to a computer that is too small for it');
    } else {
        click('Get');
        check(offered.join() === 'local-models,recommended,granite4.1:8b', 'opens the matching download');
    }
    click('Try it');
    await until(() => test().includes('Works, answered in'), 'test works while Voice is off');
    const request = read(`${dir}/request`).voice;
    check(request.model === 'granite4.1:3b' && request.format === 'tools' && !('microphone' in request), 'probe uses the shown model');
    GLib.file_set_contents(`${dir}/wait`, '');
    click('Try it');
    check(test().includes('Loading'), 'loading feedback');
    click('Cancel');
    check(test().includes('Which workspace'), 'cancel returns to idle');
    GLib.unlink(`${dir}/wait`);
    const inputs = rows.get('Microphone')._dropdown;
    await until(() => inputs.get_model().get_n_items() === 3, 'microphone list arrived');
    check(inputs.get_selected_item().get_string() === 'Same as system (HDMI Capture)', 'system source named');
    check(!('microphone' in read(path).voice), 'reading the list does not save a device');
    inputs.set_selected(2);
    check(readVoice().config.microphone.name === 'usb.1', 'save the node name');
    check(readVoice().config.microphone.description === 'USB Mixer', 'save the description');
    inputs.set_selected(0);
    check(read(path).voice.microphone === null, 'restore the system source');
    check(!('model' in read(path).voice), 'opening the page writes nothing');
    main._switch.set_active(true);
    await until(() => readVoice().config.enabled, 'one click turns voice on');
    const { model: name, format } = readVoice().config;
    check(name === 'granite4.1:3b' && format === 'tools' && installed('moonshine-small'), 'model, format and speech set');
    check(main._switch.get_active() && main._subtitle.get_label().startsWith('On.'), 'switch shows on');
    check(main._subtitle.label.includes('What is a worktree?') && !main._subtitle.label.includes('Answers only'),
        'the action setting includes questions');
    check(!find('Chatty 1B'), 'other models built on demand');
    click('Show all');
    check(subtitle('Images').includes('pictures') && subtitle('Speech').includes('sound')
        && subtitle('Search').includes('search text'), 'unavailable models say why');
    check(!(radio('Images') instanceof Gtk.CheckButton) && !find('Private Cloud'), 'unusable and remote models cannot be selected');
    check(subtitle('Huge 70B').includes('Too big'), 'memory warning');
    find('search field').text = 'chatty';
    await until(() => !find('Images') && find('Chatty 1B'), 'search installed models');
    radio('Chatty 1B').active = true;
    check(readVoice().config.model === 'chatty:1b' && readVoice().config.format === 'text', 'model without tools only answers');
    check(subtitle('Chatty 1B').includes('Answers only') && readVoice().config.enabled, 'limit shown and Voice stays on');
    click('Show less');
    check(radio('Chatty 1B').active, 'current choice stays visible');
    radio('Granite 4.1 3B').active = true;
    radio('ChatGPT').active = true;
    await until(() => find('Send my words to ChatGPT'), 'account shown');
    check(readVoice().config.source === 'local' && !find('Try it').sensitive, 'no cloud request before consent');
    radio('A model on this computer').active = true;
    check(saveVoice({ source: 'chatgpt', profileId: 'a'.repeat(32), chatgptModel: 'luna' }), 'set up a consented profile');
    window.set_child(null);
    window.set_child(widget);
    click('Try it');
    await until(() => test().includes('limit'), 'plan limit from fake helper');
    check(read(`${dir}/request`).voice.chatgptModel === 'luna', 'selected ChatGPT model tested');
    radio('A model on this computer').active = true;
    check(readVoice().config.source === 'local' && readVoice().config.enabled, 'back to local without turning Voice off');
    radio('ChatGPT').active = true;
    check(readVoice().config.source === 'chatgpt' && readVoice().config.enabled, 'back to the consented account');
    const allow = async () => {
        let yes;
        await until(() => {
            for (const w of Gtk.Window.get_toplevels()) if (w !== window && w.visible) yes ??= find('Allow', w);
            return yes;
        }, 'the question');
        yes.emit('clicked');
    };
    const actions = readVoice().config.format;
    check(saveVoice({ format: 'text' }), 'answers only, chosen by hand');
    radio('Claude').active = true;
    await until(() => find('Check and save'), 'the key is missing');
    check(readVoice().config.source === 'chatgpt' && main._subtitle.label.startsWith('Add an API key') && !find('Try it').sensitive,
        'choosing Claude changes nothing before there is a key');
    const key = [...(function* all(w) {
        yield w;
        for (let child = w.get_first_child(); child; child = child.get_next_sibling()) yield* all(child);
    })(widget)].find(w => w instanceof Gtk.PasswordEntry);
    key.text = 'sk-ant-api03-test';
    click('Check and save');
    await allow();
    await until(() => readVoice().config.source === 'claude', 'Claude answers after a yes');
    check(read(path).agent.claude.answersModel === 'claude-haiku-5-5' && readVoice().config.enabled && readVoice().valid
        && readVoice().config.format === 'text' && !JSON.stringify(read(path)).includes('sk-ant'), 'the model is saved, the key is not, and actions stay off');
    check(saveVoice({ format: actions }), 'actions as before');
    const where = () => subtitle('Where requests go');
    check(where() === 'Claude uses Haiku 5.5. Anthropic receives your words.', 'the page names Anthropic');
    const eyes = rows.get('Let Voice see my screen');
    check(!eyes._switch.sensitive && eyes._subtitle.label.includes('Use Claude for screen tasks'), 'the screen says why it is off');
    find('Use Claude for screen tasks')._switch.active = true;
    await allow();
    await until(() => readVoice().claude.screenTasks, 'Claude may see the screen');
    check(!where().includes('Opus'), 'nothing goes there while Voice has no screen');
    rows.get('Let Voice work on a screen of its own')._switch.active = true;
    check(eyes._switch.sensitive && where().includes('Opus 5.5') && where().includes('pictures of the screen')
        && read(path).agent.claude.screenModel === 'claude-opus-5-5', 'the page says what Anthropic gets');
    click('Try it');
    await until(() => test().includes('no credit left'), 'the test says what is wrong');
    check(read(`${dir}/request`).agent.claude.answersModel === 'claude-haiku-5-5' && !('profileId' in read(`${dir}/request`).voice),
        'the test asks the chosen model');
    radio('ChatGPT').active = true;
    check(readVoice().config.source === 'chatgpt' && where().includes('OpenAI receives your words. If a request needs the screen or a web search, Claude takes it'),
        'one service answers and the other works on the screen');
    radio('Claude').active = true;
    check(readVoice().config.source === 'claude' && readVoice().config.enabled, 'no second question for the same model');
    click('Remove key');
    await until(() => find('Check and save'), 'the key is gone');
    check(readVoice().config.source === 'local' && !readVoice().config.enabled && !readVoice().claude.screenTasks
        && !readVoice().claude.answers, 'and nothing uses Claude');
    radio('A model on this computer').active = true;
    check(saveVoice({ source: 'chatgpt', enabled: true }), 'back to the account');
    window.set_child(null);
    write({ ...read(path), agent: { localOnly: true } });
    window.set_child(widget);
    check(!radio('ChatGPT').sensitive && !radio('Claude').sensitive && subtitle('ChatGPT').includes('Only use assistants') && !find('Try it').sensitive,
        'local-only explains why the account is unavailable');
    radio('A model on this computer').active = true;
    check(readVoice().config.enabled && readVoice().config.source === 'local', 'local-only can resume locally');
    check(saveVoice({ format: 'text' }), 'actions off by hand');
    window.set_child(null);
    window.set_child(widget);
    await until(() => radio('Granite 4.1 3B')?.active && test().includes('What is a worktree?'),
        'manual format survives reopening');
    rows.get('Speech recognition')._dropdown.set_selected(1);
    await until(() => errors.length === 1, 'failed speech download reported');
    check(readVoice().config.speech === 'moonshine-small' && readVoice().config.enabled, 'working speech model kept');
    main._switch.set_active(false);
    check(!readVoice().config.enabled && errors.length === 1, 'turns off');
    server.service.stop();
    server.service.close();
    check(server.requests.every(r => r.startsWith('GET /api/tags ')), 'only the model list is requested');
    write({ bars: [], voice: { baseUrl: 'http://127.0.0.1:1/v1' } });
    window.set_child(null);
    window.set_child(widget);
    await until(() => main._subtitle.get_label().startsWith('Start Ollama first'), 'missing server named');
    check(!main._switch.get_sensitive(), 'no switch without a model');
    window.set_child(null);
    const saved = { name: 'usb.1', description: 'USB Mixer' };
    check(saveVoice({ microphone: saved }), 'save before watcher failure');
    const exits = `${dir}/exits`;
    GLib.file_set_contents(exits, '');
    const attempts = () => GLib.file_get_contents(exits)[1].length;
    const waitForRetry = () => new Promise(resolve => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 1200, () => {
        resolve();
        return GLib.SOURCE_REMOVE;
    }));
    window.set_child(widget);
    await until(() => attempts() === 2, 'restart the failed watcher once');
    await waitForRetry();
    check(attempts() === 2, 'do not keep restarting a broken watcher');
    check(!inputs.get_sensitive() && inputs.get_selected_item().get_string() === saved.description,
        'keep the saved choice while the list is unavailable');
    window.set_child(null);
    window.set_child(widget);
    await until(() => attempts() === 3, 'a new visit starts a watcher');
    window.set_child(null);
    await waitForRetry();
    check(attempts() === 3 && readVoice().config.microphone.name === saved.name, 'no restart or write after leaving');
    close();
    window.destroy();
}

async function runConfig() {
    const mixer = { name: 'usb.new', description: 'USB Mixer' };
    const saved = { ...mixer, name: 'usb.old' };
    const snapshot = { default: 'capture', sources: [
        { name: 'capture', description: 'HDMI Capture' },
        { name: 'out.monitor', description: 'Monitor' }, mixer,
    ] };
    const loading = microphoneChoices(null, saved);
    check(loading.labels[loading.selected] === saved.description && loading.hint.includes('Looking'),
        'no claim about the saved microphone before the first answer');
    const failed = microphoneChoices({ failed: true }, saved);
    check(failed.labels[failed.selected] === saved.description && failed.hint.includes('Could not read'),
        'a failed query leaves the saved microphone alone');
    check(microphoneChoices({ sources: [] }, null).hint.includes('Connect'), 'an empty list needs a microphone');
    const twins = microphoneChoices({ sources: [{ name: 'usb.1', description: 'Input A' }, { name: 'usb.1', description: 'Input B' }], default: 'usb.1' }, null);
    check(!twins.devices.length && !twins.hint.includes('Input A'), 'do not offer a name that two inputs share');
    const system = microphoneChoices(snapshot, null);
    check(system.labels.length === 3 && system.hint.includes('HDMI Capture'), 'exclude monitors and name the system input');
    const cards = [snapshot.sources[0], { name: 'usb.card', description: 'Video capture' }];
    check(!microphoneChoices({ ...snapshot, sources: cards }, null).hint.includes('USB'),
        'a name cannot tell us whether a capture card is a microphone');
    check(microphoneChoices({ ...snapshot, default: 'out.monitor' }, null).hint.includes("Voice can't use"),
        'a monitor can be the system input even though Voice excludes it');
    const renamed = microphoneChoices(snapshot, saved);
    check(renamed.selected === 3 && renamed.hint.includes('new name') && renamed.hint.includes('Choose it again'),
        'a matching description needs a new choice');
    snapshot.sources.push({ ...mixer, name: 'usb.second' });
    check(microphoneChoices(snapshot, saved).selected === 4, 'ambiguous match stays unavailable');
    check(microphoneChoices(snapshot, mixer).selected === 2, 'exact name wins');
    const changed = microphoneChoices(snapshot, { ...mixer, description: 'Old label' });
    check(changed.selected === 2 && !changed.hint, 'a label change keeps the same device');
    check(microphoneChoices({ sources: [] }, mixer).labels[1].includes('unavailable'), 'unplug keeps the saved choice');
    for (const [file, valid] of [['valid', true], ['invalid', false]]) {
        for (const doc of read(`${here}/../../voice-protocol/fixtures/${file}.json`))
            check(readVoice(doc).valid === valid, JSON.stringify(doc));
    }
    for (const keepListening of [true, 1]) {
        const old = readVoice({ voice: { keepListening, enabled: true, model: 'a' } });
        check(old.valid && old.config.enabled && !('keepListening' in old.config), 'a setting from an older version is ignored');
    }
    check(JSON.stringify(read(`${here}/../../config/config.default.json`).voice) === JSON.stringify(defaults), 'defaults');
    check(page.id === 'voice' && page.group === 'Agentic Computing', 'search metadata');
    check(!helperPath() && !installed('moonshine-small'), 'missing helper');
    GLib.mkdir_with_parents(`${dir}/config`, 0o700);
    GLib.file_set_contents(`${dir}/config/voice-packs.json`,
        GLib.file_get_contents(`${here}/../../config/voice-packs.json`)[1]);
    check(packMegabytes('parakeet') === 843 && packMegabytes('moonshine-small') === 172,
        'download counts the preview and the compressed runtime');
    write({ bars: [], voice: { model: 'test', format: 'tools' } });
    check(!saveVoice({ enabled: true }), 'missing pack');
    check(!saveVoice({ key: 'Super+F8' }), 'conflicting key');
    check(!saveVoice({ baseUrl: 'https://example.com/v1' }), 'remote endpoint');
    check(saveVoice({ key: 'F10' }), 'binding');
    const before = readVoice();
    write({ ...read(path), theme: 'concurrent', voice: { ...read(path).voice, warmSeconds: 30 } });
    check(saveVoice({ model: 'granite4.1:3b' }), 'model');
    check(read(path).theme === 'concurrent' && readVoice().config.warmSeconds === 30, 'concurrent edit');
    check(readVoice().config.format === 'text', 'model resets format');
    check(saveVoice({ model: 'other', format: 'tools' }) && readVoice().config.format === 'tools', 'model with its format');
    check(saveVoice({ format: 'tools' }) && saveVoice({ baseUrl: 'http://127.0.0.2:1/v1' })
        && readVoice().config.format === 'text', 'endpoint resets format');
    GLib.file_set_contents(path, '{');
    check(!saveVoice({ key: 'F6' }) && readVoice(undefined, before.config).config.key === 'F10', 'failed write');
    write({ bars: [], voice: { key: 'F9', model: 'demo' } });
    check(!saveVoice({ source: 'claude' }) && !saveVoice({ claude: { screenTasks: true } }), 'Claude needs a model');
    check(saveVoice({ source: 'claude', claude: { answersModel: 'claude-haiku-5-5' } }) && readVoice().claude.answers === 'claude-haiku-5-5',
        'Claude and its model go in together');
    const room = name => roomTalk(readVoice({ voice: name === 'server' ? { baseUrl: 'http://127.0.0.1:8080/v1' }
        : name === 'ChatGPT' ? { source: 'chatgpt', profileId: 'a'.repeat(32), chatgptModel: 'luna' } : name ? { source: 'claude' } : {},
    agent: { claude: { answersModel: 'claude-haiku-5-5' } }, voiceAnswers: 'everything' }));
    check(room('ChatGPT').endsWith('goes to OpenAI.') && room('Claude').endsWith('goes to Anthropic.')
        && room().endsWith('stays here.') && room('server').endsWith('can forward it.'), 'the line names who gets the room');
    check(roomTalk(readVoice({})).startsWith('Voice drops other talk'), 'and is true for the other choice');
    for (const value of [undefined, null, true, 1, 'all', 'Everything', ['everything']])
        check(!readVoice({ voiceAnswers: value }).everything && readVoice({ voiceAnswers: value }).valid, `careful rule for ${value}`);
    check(saveAnswers(true) && read(path).voiceAnswers === 'everything' && !('voiceAnswers' in read(path).voice), 'saved beside voice');
    check(saveVoice(null) && !('voiceAnswers' in read(path)) && !read(path).agent.claude && !('voice' in read(path)) && 'bars' in read(path), 'reset');
    const models = parseModels(JSON.stringify({ models: [
        { name: 'b', capabilities: ['completion'] }, { name: 'a', capabilities: ['completion', 'tools', 'vision'] },
        { name: 'embed', capabilities: ['embedding', 'tools'] }, { name: 'big:cloud', capabilities: ['completion', 'tools'] },
        { name: 'far', remote_host: 'https://ollama.com', capabilities: ['completion'] }, { name: 'bad name' }, null,
        { name: 'granite4.1:3b', capabilities: ['completion', 'tools'] },
    ] }));
    check(models[1].pictures && models[2].pictures === false, "picture support");
    check(models.map(m => m.name).join() === 'granite4.1:3b,a,b', 'usable local models, recommended first');
    const GB = 2 ** 30;
    check(recommended({ ram: 32 * GB, vram: 8 * GB })[0] === 'granite4.1:8b', 'the large model on an 8 GB graphics card');
    check(recommended({ ram: 32 * GB, vram: 4 * GB }).join() === 'granite4.1:3b', 'the small model on a 4 GB graphics card');
    check(recommended({}).join() === 'granite4.1:3b', 'the small model before the computer is known');
    check(parseModels('{"data":[{"id":"x"}]}')[0].tools === null, 'unknown tools');
    check(parseModels('[]') === null && parseModels('no') === null && parseModels('{"models":[]}').length === 0, 'bad lists');
    check(await listModels('http://example.com:80/v1') === null, 'no list from other computers');
    checkWidgets();
    GLib.mkdir_with_parents(`${dir}/config`, 0o700);
    GLib.file_set_contents(`${dir}/config/voice-packs.json`, JSON.stringify({
        shared: [], packs: { 'moonshine-small': [{ name: 'model', bytes: 4 }] },
    }));
    GLib.file_set_contents(helper, `#!/bin/sh
[ "$2" = moonshine-small ] || exit 1
case "$1" in
--pack-import)
    src="$3/moonshine-small/model"
    [ -f "$src" ] && [ ! -L "$src" ] && [ "$(wc -c < "$src")" = 4 ] || exit 1
    head -c 5 "$src" > "$XDG_DATA_HOME/workspace/voice/moonshine-small/model" || exit 1 ;;
--pack-download) ;;
*) exit 1 ;;
esac
echo '{"ok":true,"id":"moonshine-small","status":"ready"}'
`);
    Gio.File.new_for_path(helper).set_attribute_uint32('unix::mode', 0o700, Gio.FileQueryInfoFlags.NONE, null);
    check(helperPath() === helper && !installed('moonshine-small'), 'helper present');
    GLib.mkdir_with_parents(`${dir}/source/moonshine-small`, 0o700);
    GLib.file_set_contents(`${dir}/source/moonshine-small/model`, 'demo');
    const cancel = new Gio.Cancellable();
    check(await installPack('moonshine-small', null, cancel), 'download');
    check(await installPack('moonshine-small', Gio.File.new_for_path(`${dir}/source`), cancel), 'import');
    check(installed('moonshine-small') && saveVoice({ model: 'demo', enabled: true }), 'enable');
    GLib.file_set_contents(`${dir}/source/moonshine-small/model`, 'truncated');
    check(!await installPack('moonshine-small', Gio.File.new_for_path(`${dir}/source`), cancel)
        && installed('moonshine-small'), 'invalid import preserves the installed pack');
    GLib.file_set_contents(`${dir}/linked`, 'demo');
    GLib.unlink(`${dir}/source/moonshine-small/model`);
    Gio.File.new_for_path(`${dir}/source/moonshine-small/model`).make_symbolic_link(`${dir}/linked`, null);
    check(!await installPack('moonshine-small', Gio.File.new_for_path(`${dir}/source`), cancel)
        && installed('moonshine-small'), 'symlink import preserves the installed pack');
    cancel.cancel();
    check(!await installPack('moonshine-small', null, cancel), 'teardown');
}

try {
    if (widgets) await runWidgets();
    else await runConfig();
    print(`Voice ${widgets ? 'widgets' : 'config'} passed ${count} checks.`);
} finally {
    function clear(file) {
        if (file.query_file_type(Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null) === Gio.FileType.DIRECTORY) {
            const files = file.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
            let child;
            while ((child = files.next_file(null))) clear(file.get_child(child.get_name()));
            files.close(null);
        }
        file.delete(null);
    }
    clear(Gio.File.new_for_path(dir));
}
