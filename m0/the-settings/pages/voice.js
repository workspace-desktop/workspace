import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';
import { activeConfig, mutateConfig, page, group, row, dim, setRowVisible, comboRow, switchRow, spinRow, buttonRow } from '../lib/widgets.js';
import {
    microphoneChoices, watchMicrophones, keys, packs, formats, quiet, readVoice, saveVoice, saveAnswers, roomTalk, helperPath, installed, installPack, listModels, bestLiveModel, packMegabytes, defaults,
} from '../lib/voice.js';
import { choiceRow, localPicker, testRow } from '../lib/voice-picker.js';
import { accountWidget } from '../lib/chatgpt-widget.js';
import { claudeWidget } from '../lib/claude-widget.js';
import { thisComputer } from '../lib/ollama.js';
import { limitsGroup } from '../lib/voice-limits.js';

// Keep long microphone names from widening the page.
function nameFactory(chars, ellipsize = Pango.EllipsizeMode.MIDDLE) {
    const factory = new Gtk.SignalListItemFactory();
    factory.connect('setup', (_f, item) => item.set_child(new Gtk.Label({
        xalign: 0, ellipsize, max_width_chars: chars,
    })));
    factory.connect('bind', (_f, item) => item.get_child().set_label(item.get_item().get_string()));
    return factory;
}

const names = { local: 'this computer', chatgpt: 'ChatGPT', claude: 'Claude' };

function build(ctx) {
    const { widget, box } = page('Voice and doodle');
    const cancel = new Gio.Cancellable();
    let saved = readVoice();
    let applying = false;
    let busy = '';
    /** The choice on the page. The config follows after the user allowed it. */
    let who = saved.config.source;
    let models;
    let asked = 0;
    let shownServer = null;
    let stopWatching;
    let inputs = null;
    function stopInputs() {
        stopWatching?.();
        stopWatching = null;
        inputs = null;
    }
    const test = testRow(() => { if (who === 'claude') claude.recount(); });
    widget.connect('unmap', () => {
        asked++;
        test.stop();
        stopInputs();
    });
    ctx.onTeardown(() => {
        test.stop();
        account.stop();
        claude.stop();
        cancel.cancel();
        stopInputs();
    });

    function save(patch) {
        if (applying || cancel.is_cancelled()) return false;
        const ok = saveVoice(patch);
        if (ok) saved = readVoice();
        refresh();
        if (!ok) ctx.oops('Could not save the voice settings. If the file changed elsewhere, reopen this page.');
        return ok;
    }

    const picker = localPicker(ctx, choice => save(choice), () => load());
    function pick() {
        if (who !== 'local') return saved.config.source === who && (who === 'chatgpt' || claude.ready() !== false) ? { source: who } : null;
        return picker.choice(saved.config);
    }

    function chooseSource(next) {
        if (applying || next === who) return;
        const before = who;
        who = next;
        const { enabled, model, source, profileId, chatgptModel } = saved.config;
        if (next !== 'local') {
            // An unconfigured account needs explicit consent. Keep a working
            // setup until the widget of the account saves that consent.
            const allowed = next === 'claude' ? saved.claude.answers : profileId && chatgptModel;
            if (allowed && !save({ source: next })) who = before;
            refresh();
            claude.refresh();
            claude.consent();
            return;
        }
        if (source !== 'local' && !save({ source: 'local', enabled: enabled && !!model })) {
            who = before;
            refresh();
            return;
        }
        claude.refresh();
        load(enabled && !model);
    }

    async function fetchPack(id, folder = null) {
        if (busy || cancel.is_cancelled()) return false;
        busy = folder ? 'Checking the speech files...' : `Downloading the speech model (${packMegabytes(id)} MB)...`;
        refresh();
        let success = false;
        try { success = await installPack(id, folder, cancel); } catch { /* Report a fixed error below. */ }
        busy = '';
        if (cancel.is_cancelled()) return false;
        refresh();
        if (!success) ctx.oops(folder ? 'Choose a voice folder with a complete, supported speech model.'
            : 'Could not download the speech model. Check the connection and available space.');
        return success;
    }

    async function toggle(on) {
        if (applying) return;
        if (!on) {
            save({ enabled: false });
            return;
        }
        const choice = pick();
        const { speech: id } = saved.config;
        const ready = choice && (installed(id) || await fetchPack(id));
        const latest = ready && pick();
        if (latest) save({ ...latest, enabled: true });
        else if (!cancel.is_cancelled()) refresh();
    }

    const enabled = switchRow('Voice and doodle', ' ', false, toggle);
    function saveLive(values) {
        if (applying || cancel.is_cancelled()) return;
        if (!mutateConfig(doc => {
            doc.agent = { ...doc.agent, live: { ...doc.agent?.live, ...values } };
        })) ctx.oops('Could not save what Voice may use.');
        refresh();
    }
    // `realApps` was one switch for eyes and hands. JSON leaves it out here.
    const screen = (realScreen, rest) => saveLive({ ...rest, realScreen, realApps: undefined });
    // Voice can only look at the screen if it may do tasks at all.
    const SEE = 'Voice asks once per screen. Then it can look, answer, circle things and write notes there.';
    const HIDDEN = 'Voice can do tasks on a hidden screen while you keep working.';
    const see = switchRow('Let Voice see my screen', SEE, false, on => on ? screen('see', { enabled: true }) : screen('off'));
    const hands = switchRow('Let Voice use my apps', ' ', false, on => screen(on ? 'use' : 'see'));
    // No literal title, so the search does not list a row that shows once.
    const news = 'Voice can now only look at your screen';
    const changed = row(news,
        'Before this update, it could also click and type there. Turn on "Let Voice use my apps" if you want that back.');
    const live = switchRow('Let Voice work on a screen of its own',
        HIDDEN, false, on => on ? saveLive({ enabled: true }) : screen('off', { enabled: false }));
    const strict = switchRow('Ask before every step', ' ', false, on => saveLive({ askEachStep: on }));
    box.append(group(null, [enabled, see, hands, changed, live, strict]));
    setRowVisible(changed, false);
    // Core already takes the old switch as "see". Say so once.
    function splitOldSwitch() {
        const old = activeConfig()?.agent?.live;
        if (old?.realApps !== true || old.realScreen !== undefined) return;
        setRowVisible(changed, old.enabled === true);
        screen(old.enabled === true ? 'see' : 'off');
    }
    function saveAssistant(key, value) {
        if (applying || cancel.is_cancelled()) return;
        if (!mutateConfig(doc => { doc.assistant = { ...doc.assistant, [key]: value }; }))
            ctx.oops('Could not save the assistant settings.');
        refresh();
    }
    const shown = switchRow('Show the assistant',
        'An animated W listens, thinks and answers with Voice. When Voice uses a screen, it floats on your desktop. Drag it where you like.',
        true, on => saveAssistant('show', on));
    const sizes = [64, 80, 96];
    const size = comboRow('Size', ' ', ['Small', 'Medium', 'Large'], 1, i => saveAssistant('size', sizes[i]));
    const accent = switchRow('Use my accent color', ' ', false, on => saveAssistant('accent', on));
    const closed = limitsGroup(ctx, cancel);
    const chat = choiceRow('ChatGPT', ' ', null, () => chooseSource('chatgpt'));
    const anthropic = choiceRow('Claude', ' ', chat, () => chooseSource('claude'));
    const local = choiceRow('A model on this computer', ' ', chat, () => chooseSource('local'));
    const destination = row('Where requests go', ' ');
    box.append(group('Who answers', [chat, anthropic, local, destination]));

    const binding = comboRow('Hold to talk', null, keys, 2, i => save({ key: keys[i] }));
    let choices;
    const mic = comboRow('Microphone', null, [], 0, i => {
        if (applying || choices.disabled) return;
        if (i === 0) save({ microphone: null });
        else if (choices.devices[i - 1]) save({ microphone: choices.devices[i - 1] });
    });
    mic._dropdown.set_factory(nameFactory(44, Pango.EllipsizeMode.END));
    mic._dropdown.set_list_factory(nameFactory(60));
    const micHint = dim('');
    const speech = comboRow('Speech recognition', ' ', ['Small', 'Less memory', `More accurate, ${packMegabytes('parakeet')} MB`], 0, async i => {
        if (applying) return;
        // Voice keeps its working model until the new one is here.
        if (saved.config.enabled && !installed(packs[i]) && !await fetchPack(packs[i])) {
            if (!cancel.is_cancelled()) refresh();
            return;
        }
        save({ speech: packs[i] });
    });
    const account = accountWidget({
        binary: helperPath,
        localOnly: () => saved.localOnly,
        window: () => ctx.getWindow(),
        privacy: () => `${saved.claude.screenTasks ? 'OpenAI receives your words.'
            : 'With live help on, OpenAI can receive your words while you speak, task history and screen pictures with your drawings.'} Audio stays here. Requests use your ChatGPT plan or credits.`,
        selection: () => saved.config.source === 'chatgpt'
            ? { profile: saved.config.profileId, model: saved.config.chatgptModel } : null,
        select: choice => {
            if (choice) return save({ source: 'chatgpt', profileId: choice.profile, chatgptModel: choice.model });
            // Keep the account controls visible for the sign-out result.
            return save({ source: 'local', enabled: false, profileId: null, chatgptModel: '' });
        },
    });
    const claude = claudeWidget({
        binary: helperPath,
        localOnly: () => saved.localOnly,
        window: () => ctx.getWindow(),
        chosen: () => who === 'claude',
        changed: () => refresh(),
        selection: () => ({ ...saved.claude, active: saved.config.source === 'claude' }),
        select: choice => {
            const ok = !choice ? save({ claude: { answersModel: undefined, screenTasks: false },
                ...(saved.config.source === 'claude' && { source: 'local', enabled: false }) })
                : save({ claude: choice, ...(choice.answersModel && { source: 'claude' }) });
            account.refresh();
            return ok;
        },
    });
    box.append(account.widget);
    box.append(picker.widget);
    box.append(claude.widget);
    box.append(group(null, [test.widget]));
    box.append(dim('A misleading button can fool Voice. Turn on "Ask before every step" to check each action yourself.'));
    if (!GLib.file_test('/usr/bin/tesseract', GLib.FileTest.IS_EXECUTABLE))
        box.append(dim('Install Tesseract with English and German language data to read small text.'));
    box.append(closed);
    box.append(group('How to talk', [binding, mic, speech]));
    box.append(micHint);
    box.append(dim('Tap to turn Voice on or off. Tap twice to stop everything. Hold to ask once. Drag while you hold the key to draw. Workspace asks for microphone access after each login.'));
    const silence = comboRow('End after silence', 'The microphone turns off after this long without a request.',
        quiet.map(m => m === 1 ? '1 minute' : `${m} minutes`), 2, i => save({ quietMinutes: quiet[i] }));
    const counts = comboRow('While Voice stays on, answer', 'After 30 quiet seconds, screen tasks and changes to the memory need "Workspace" first.',
        ['Only when I say Workspace', 'Everything I say'], 0, i => {
            if (applying || cancel.is_cancelled()) return;
            if (!saveAnswers(i === 1)) ctx.oops('Could not save the voice settings.');
            saved = readVoice(undefined, saved.config);
            refresh();
        });
    const heard = dim('');
    box.append(group('While Voice is on', [counts, silence]));
    box.append(heard);
    box.append(group(null, [buttonRow('Memory', 'See and delete what Voice remembers about you.', 'Voice memory',
        () => ctx.openPage('voice-memory'))]));
    box.append(group('Assistant', [shown, size, accent]));

    const server = new Gtk.Entry({ hexpand: true, width_chars: 12, max_length: 128 });
    const apply = new Gtk.Button({ label: 'Apply', sensitive: false });
    const serverControls = new Gtk.Box({ spacing: 6 });
    serverControls.append(server);
    serverControls.append(apply);
    const commit = () => {
        const baseUrl = server.get_text().trim();
        if (baseUrl !== saved.config.baseUrl && save({ baseUrl })) load();
    };
    server.connect('changed', () => apply.set_sensitive(server.get_text().trim() !== saved.config.baseUrl));
    server.connect('activate', commit);
    apply.connect('clicked', commit);
    const format = comboRow('How the model replies', 'All options support questions and exact commands. Actions lets the model suggest other commands.',
        ['Answers only', 'Actions', 'Actions, not streamed'], 0, i => save({ ...pick(), format: formats[i] }));
    const warm = spinRow('Keep speech model loaded', 'Seconds to keep it in memory after you speak. 0 unloads it at once.',
        0, warmSeconds => save({ warmSeconds }), { max: 60 });

    const files = new Gtk.Box({ spacing: 6 });
    const download = new Gtk.Button({ label: 'Download' });
    const choose = new Gtk.Button({ label: 'Import' });
    files.append(download);
    files.append(choose);
    const selected = () => saved.config.speech;
    download.connect('clicked', () => fetchPack(selected()));
    choose.connect('clicked', () => {
        const dialog = new Gtk.FileDialog({ title: 'Choose a voice folder with speech models' });
        dialog.select_folder(ctx.getWindow(), cancel, (d, result) => {
            try { fetchPack(selected(), d.select_folder_finish(result)); }
            catch { /* The user closed the chooser. */ }
        });
    });
    const advanced = new Gtk.Expander({ label: 'Advanced' });
    const inner = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
    const serverRow = row('Model server', 'Ollama or a compatible server on this computer', serverControls);
    serverRow.orientation = Gtk.Orientation.VERTICAL;
    inner.append(group(null, [
        format, serverRow, warm,
        row('Speech model files', 'Download again, or import a copied workspace/voice folder', files),
        buttonRow('Reset voice settings', 'Turns voice off and keeps the downloaded speech models.', 'Reset', () => {
            if (save(null)) { who = 'local'; account.refresh(); claude.refresh(); load(); }
        }),
    ]));
    const ollamaHint = dim('Ollama reserves less graphics memory if you start it with OLLAMA_CONTEXT_LENGTH=4096.');
    inner.append(ollamaHint);
    advanced.set_child(inner);
    box.append(advanced);

    async function load(resume = false) {
        const turn = ++asked;
        models = undefined;
        picker.load(undefined, {}, saved.config);
        refresh();
        if (who !== 'local') return;
        const [found, machine, best] = await Promise.all([listModels(saved.config.baseUrl, cancel, true),
            thisComputer(), bestLiveModel(saved.config.baseUrl, cancel)]);
        if (turn !== asked || cancel.is_cancelled() || who !== 'local') return;
        models = found;
        picker.load(models, machine, saved.config, best);
        // Actions can still be on from a model that knows them.
        if (saved.config.format !== 'text' && models?.find(m => m.name === saved.config.model)?.tools === false) save({ format: 'text' });
        if (resume && pick() && !saved.config.model) save({ ...pick(), enabled: true });
        else refresh();
    }

    function status(c, choice) {
        if (!helperPath()) return 'This installation has no voice support.';
        if (busy) return busy;
        if (saved.localOnly && c.source !== 'local') return `${names[c.source]} is paused. Only assistants on this computer may answer.`;
        if (!saved.valid) return 'The saved voice settings are damaged. Use Reset under Advanced.';
        if (who === 'claude' && claude.ready() === false) return 'Add an API key to use Claude.';
        if (who !== 'local' && c.source !== who) {
            if (c.enabled) return `Voice still uses ${names[c.source]} until you allow ${names[who]}.`;
            return who === 'claude' ? 'Allow Claude to answer.' : 'Sign in and allow ChatGPT to answer.';
        }
        if (c.enabled && choice) return `On. Hold ${c.key} to talk.`;
        if (!choice) {
            if (models === undefined) return 'Looking for language models...';
            if (models === null) return 'Start Ollama first.';
            return models.length ? 'Choose an installed model.' : 'Get a model to use Voice on this computer.';
        }
        return installed(c.speech) ? 'Ready to turn on.'
            : `Turning this on downloads a speech model (${packMegabytes(c.speech)} MB).`;
    }

    function refresh() {
        applying = true;
        const permission = activeConfig()?.agent?.live;
        const { claude: use } = saved;
        // Claude can answer without being allowed to see the screen.
        const blind = saved.config.source === 'claude' && !use.screenTasks;
        live._switch.active = permission?.enabled === true;
        see._switch.active = live._switch.active && ['see', 'use'].includes(permission?.realScreen);
        hands._switch.active = see._switch.active && permission.realScreen === 'use';
        const why = blind ? 'Not while Claude only answers. Turn on "Use Claude for screen tasks" below.' : null;
        see._subtitle.label = why ?? (hands._switch.active ? SEE : `${SEE} It can't click or type.`);
        live._subtitle.label = why ?? HIDDEN;
        hands._subtitle.label = see._switch.active
            ? 'It can also click, type and scroll. It asks before anything it doesn\'t know to be harmless. While you use the mouse or keyboard, it doesn\'t click or type.'
            : 'Let Voice see your screen first.';
        see._switch.sensitive = !blind || see._switch.active;
        hands._switch.sensitive = see._switch.active && (!blind || hands._switch.active);
        live._switch.sensitive = !blind || live._switch.active;
        if (hands._switch.active || !see._switch.active) setRowVisible(changed, false);
        strict._switch.active = permission?.askEachStep === true;
        strict._switch.sensitive = live._switch.active || strict._switch.active;
        strict._subtitle.set_label(live._switch.active
            ? 'You confirm each click, drag, key, text and app, also on its hidden screen.'
            : 'Let Voice use a screen first.');
        const look = activeConfig()?.assistant;
        const visible = look?.show !== false;
        shown._switch.active = visible;
        size.sensitive = accent.sensitive = visible;
        const pixels = Number.isInteger(look?.size) ? look.size : 80;
        size._dropdown.selected = pixels < 72 ? 0 : pixels < 88 ? 1 : 2;
        size._subtitle.label = visible ? 'How large it is on the Voice panel and the desktop.'
            : 'Turn on Show the assistant to choose a size.';
        accent._switch.active = look?.accent === true;
        accent._subtitle.label = visible ? 'Its cap is orange when this is off.'
            : 'Turn on Show the assistant to choose its color.';
        const c = saved.config;
        const helper = !!helperPath();
        const choice = pick();
        const paused = saved.localOnly && c.source !== 'local';
        enabled._switch.set_active(!paused && c.enabled || (!!busy && enabled._switch.get_active()));
        enabled._switch.set_sensitive(!busy && !paused && (c.enabled || (helper && saved.valid && !!choice)));
        const state = status(c, choice);
        const examples = 'Try "Open Firefox", "Close this window" or "What is a worktree?"';
        enabled._subtitle.set_label(state + '\n' + examples);
        for (const [radio, source, hint] of [
            [chat, 'chatgpt', `${c.profileId ? 'Uses' : 'Sign in to use'} your ChatGPT plan. OpenAI can receive your words${use.screenTasks ? '' : ' while you speak, pictures and drawings'}. Audio stays here.`],
            [anthropic, 'claude', `Uses your API key from Anthropic, which bills each use. Anthropic receives your words${use.screenTasks ? ' and pictures of the screen for tasks' : ''}. Audio stays here.`],
            [local, 'local', c.baseUrl === defaults.baseUrl ? 'Audio stays here. A local server can forward requests.'
                : 'A custom server can forward your words and pictures.'],
        ]) {
            const label = radio.get_child()._subtitle;
            const off = saved.localOnly && source !== 'local';
            radio.active = who === source;
            radio.sensitive = !off;
            if (off) label.remove_css_class('dim-label');
            else label.add_css_class('dim-label');
            label.label = off ? 'AI assistants is set to "Only use assistants on this computer".' : hint;
        }
        const name = c.model === 'workspace-auto' ? 'Best for this PC' : c.model;
        // Whoever answers also works on the screen, unless Claude does that.
        const screens = live._switch.active && use.screenTasks && !saved.localOnly;
        const both = blind || screens || !live._switch.active ? 'your words' : 'your words, task history and shared pictures with drawings';
        const answers = c.source === 'chatgpt' ? `ChatGPT uses ${c.chatgptModel}. OpenAI receives ${both}.`
            : c.source === 'claude' ? `Claude uses ${claude.name(use.answers)}. Anthropic receives ${both}.`
                : name ? `${name} uses the local server at ${c.baseUrl}. It receives ${both}.` : 'Choose a model to use live help.';
        destination._subtitle.label = answers + (screens
            ? ` If a request needs the screen or a web search, Claude takes it with ${claude.name(use.screen)}. Anthropic then receives your words, task history and pictures of the screen with drawings.` : '');
        account.widget.visible = who === 'chatgpt';
        picker.widget.visible = who === 'local';
        picker.sync(choice?.model);
        const ready = helper && saved.valid && choice;
        test.update(ready ? { ...c, ...choice, claude: use } : null, state);
        binding._dropdown.set_selected(keys.indexOf(c.key));
        const nextChoices = microphoneChoices(inputs, c.microphone);
        if (nextChoices.labels.join('\n') !== choices?.labels.join('\n'))
            mic._dropdown.set_model(Gtk.StringList.new(nextChoices.labels));
        choices = nextChoices;
        mic._dropdown.set_selected(choices.selected);
        mic._dropdown.set_sensitive(!choices.disabled);
        micHint.set_label(choices.hint);
        micHint.set_visible(!!choices.hint);

        speech.set_sensitive(helper && !busy);
        speech._dropdown.set_selected(packs.indexOf(c.speech));
        const accurate = c.speech === 'parakeet';
        const languages = accurate ? 'English while loading. English and German once ready.' : 'English.';
        const download = accurate ? 'Not installed.' : `Download size is ${packMegabytes(c.speech)} MB.`;
        speech._subtitle.set_label(!helper ? 'Unavailable' : `${languages} ${installed(c.speech) ? 'Installed.' : download}`);

        setRowVisible(serverRow, who === 'local');
        ollamaHint.visible = who === 'local';

        // Other refreshes must not erase an address the user is typing.
        if (shownServer !== c.baseUrl) {
            shownServer = c.baseUrl;
            server.set_text(c.baseUrl);
        }
        apply.set_sensitive(server.get_text().trim() !== c.baseUrl);
        format._dropdown.set_selected(formats.indexOf(choice?.format ?? c.format));
        format.set_visible(!!choice);
        warm.get_last_child().set_value(c.warmSeconds);
        // A value from the file that is not on the list shows the next longer one.
        const minutes = quiet.findIndex(m => m >= c.quietMinutes);
        silence._dropdown.selected = minutes < 0 ? quiet.length - 1 : minutes;
        counts._dropdown.selected = saved.everything ? 1 : 0;
        heard.label = roomTalk(saved);
        files.set_sensitive(helper && !busy);
        applying = false;
    }
    widget.connect('map', () => {
        if (cancel.is_cancelled()) return;
        stopWatching = watchMicrophones(snapshot => {
            inputs = snapshot;
            refresh();
        });
        splitOldSwitch();
        // A list that was still loading when the page was left has to load again.
        if (busy && (who !== 'local' || models !== undefined)) return refresh();
        saved = readVoice(undefined, saved.config);
        who = saved.config.source;
        load();
    });
    refresh();
    return widget;
}

export default {
    id: 'voice',
    lab: 'voice',
    title: 'Voice and doodle',
    icon: 'audio-input-microphone-symbolic',
    group: 'Agentic Computing',
    keywords: ['speech', 'voice', 'doodle', 'ink', 'microphone', 'dictation', 'ollama'],
    sections: [
        { title: 'How to talk', keywords: ['shortcut', 'F8', 'tap', 'hold', 'push to talk', 'drawing', 'stop everything'] },
        { title: 'While Voice is on', keywords: ['conversation', 'keep listening', 'always on', 'hands-free', 'double tap', 'wake word', 'say Workspace', 'answer everything', 'room', 'silence', 'mute'] },
        { title: 'Microphone', keywords: ['input', 'USB', 'audio'] },
        { title: 'Speech recognition', keywords: ['moonshine', 'parakeet', 'recognition', 'download', 'import', 'transcribe'] },
        { title: 'Who answers', keywords: ['ChatGPT', 'Claude', 'Anthropic', 'API key', 'sign in', 'OpenAI', 'language model', 'ollama', 'granite', 'tools'] },
        { title: 'Use Claude for screen tasks', keywords: ['Claude', 'Anthropic', 'Opus', 'Sonnet', 'Haiku', 'model', 'cost', 'tokens', 'usage'] },
        { title: 'Closed to Voice', keywords: ['password manager', 'bank', 'block', 'exclude', 'privacy', 'never', 'sites', 'apps'] },
        { title: 'Try it', label: 'Test without a microphone', keywords: ['test model', 'speed'] },
    ],
    build,
};
