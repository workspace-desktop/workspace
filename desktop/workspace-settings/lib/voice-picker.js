import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gtk from 'gi://Gtk?version=4.0';
import Pango from 'gi://Pango';
import { ROOT, readFile, group, row, addRow, clearCard } from './widgets.js';
import { bytes, fit, needs, parseTested, sameModel, title, voiceScores } from './models.js';
import { errors } from './chatgpt.js';
import { errors as claudeErrors } from './claude.js';
import { recommended, tryModel } from './voice.js';

export function choiceRow(name, detail, peer, choose) {
    const content = row(name, detail);
    content.remove_css_class('settings-row');
    content.margin_start = 10;
    content._title.add_css_class('settings-row-strong');
    content._title.wrap_mode = Pango.WrapMode.WORD_CHAR;
    const radio = new Gtk.CheckButton({ child: content });
    radio.add_css_class('settings-row');
    radio.update_property([Gtk.AccessibleProperty.LABEL], [name]);
    if (peer) radio.set_group(peer);
    radio.connect('toggled', () => { if (radio.active) choose(); });
    return radio;
}

function modelTitle(name) {
    const short = title(name).split('/').pop();
    return short.replace(/[-_:]+/g, ' ')
        .replace(/([a-z])(\d)/gi, '$1 $2')
        .replace(/\b([a-z])/g, c => c.toUpperCase())
        .replace(/(\d)([bm])\b/gi, (_, n, unit) => n + unit.toUpperCase()).trim() || 'Unnamed model';
}

function reason({ capabilities: can }) {
    if (!can || can.includes('completion')) return '';
    if (can.includes('embedding')) return 'It helps apps search text.';
    if (can.includes('vision') || can.includes('image')) return 'It works with pictures and cannot chat.';
    if (can.some(c => ['audio', 'speech', 'tts'].includes(c))) return 'It works with sound and cannot chat.';
    return 'It cannot answer in words.';
}

function describe(m, machine, score) {
    const why = reason(m);
    if (why) return 'Cannot be used for voice. ' + why;
    const speed = fit(m.size, machine);
    const notes = [score || 'Not tested with Voice.'];
    if (m.tools === false) notes.push('Answers only.');
    if (speed === 'big') notes.push('Too big for this computer.');
    else if (speed === 'slow') notes.push(machine.vram ? 'Too big for your graphics card. Expect slower answers.' : 'Slower on this computer.');
    else if (speed === 'fast') notes.push('Fast here.');
    if (m.size) notes.push(`${bytes(m.size)} on disk, about ${bytes(needs(m.size))} in memory.`);
    return notes.join(' ');
}

// Build the long list only on demand. A microphone update should never
// recreate a row or interrupt typing in the search field.
export function localPicker(ctx, select, reload) {
    const catalog = readFile(`${ROOT}/config/local-models.json`);
    const scores = voiceScores(catalog);
    const tested = parseTested(catalog).filter(m => scores.has(m.name));
    const widget = group('Models on this computer');
    const card = widget._card;
    const search = new Gtk.SearchEntry({ placeholder_text: 'Search installed models', hexpand: true });
    const extra = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    const more = new Gtk.Button({ label: 'Show all' });
    const otherRow = row('Other installed models', ' ', more);
    let liveModel, models, machine, recommendedModels, current, first, missing;
    let others = [];
    let expanded = false;
    let limit = 12;
    let updating = false;
    const radios = new Map();
    function settings(m) {
        const actions = m.tools ?? scores.has(m.name);
        return { model: m.name, format: actions ? 'tools' : 'text' };
    }

    function choice(config) {
        const { model, format } = config;
        if (model === 'workspace-auto') return liveModel ? { model, format } : null;
        if (model) {
            const found = models?.find(m => sameModel(m.name, model));
            if (found && !reason(found)) return { model, format };
            if (!models && !/[:-]cloud$/.test(model)) return { model, format };
            return null;
        }
        const best = recommendedModels?.find(m => m.installed && !reason(m) && fit(m.size, machine) !== 'big');
        return best ? settings(best) : null;
    }

    function add(target, m) {
        const name = m.title;
        const info = describe(m, machine, scores.get(m.name));
        if (!m.installed) {
            const get = new Gtk.Button({ label: 'Get', tooltip_text: 'Open this download in Local models' });
            get.connect('clicked', () => ctx.openPage('local-models', 'recommended')?.offerModel(m.name));
            addRow(target, row(name, info, get));
        } else if (reason(m)) {
            const item = row(name, info);
            item._title.wrap_mode = Pango.WrapMode.WORD_CHAR;
            item.tooltip_text = m.name;
            addRow(target, item);
        } else {
            const radio = choiceRow(name, info, first, () => {
                if (!updating) select(settings(m));
            });
            first ??= radio;
            radio.tooltip_text = m.name;
            radios.set(m.name, radio);
            addRow(target, radio);
        }
    }

    function sync(name) {
        current = name;
        if (missing && name) {
            const separator = missing.get_next_sibling();
            if (separator instanceof Gtk.Separator) card.remove(separator);
            card.remove(missing);
            missing = null;
        }
        updating = true;
        for (const [id, radio] of radios) radio.active = sameModel(id, name);
        updating = false;
    }

    function drawOthers() {
        for (const [id, radio] of radios) {
            if (radio.get_parent() === extra) radios.delete(id);
        }
        first = radios.values().next().value;
        clearCard(extra);
        const query = search.text.trim().toLowerCase();
        const matches = expanded ? others.filter(m => !query || m.name.toLowerCase().includes(query)
            || m.title.toLowerCase().includes(query)) : others.filter(m => sameModel(m.name, current));
        for (const m of matches.slice(0, limit)) add(extra, m);
        if (expanded && !matches.length) addRow(extra, row('No matches', 'Try a shorter name.'));
        if (matches.length > limit) {
            const next = new Gtk.Button({ label: 'Show more' });
            next.connect('clicked', () => { limit += 12; drawOthers(); });
            addRow(extra, row(`Showing ${limit} of ${matches.length}`, null, next));
        }
        extra.visible = expanded || !!matches.length;
        sync(current);
    }

    more.connect('clicked', () => {
        expanded = !expanded;
        more.label = expanded ? 'Show less' : 'Show all';
        search.visible = expanded;
        limit = 12;
        drawOthers();
        if (!expanded) search.text = '';
    });
    search.connect('search-changed', () => {
        if (!expanded) return;
        limit = 12;
        drawOthers();
    });

    function load(list, computer, config, preferredLive) {
        liveModel = list?.find(m => m.name === preferredLive);
        models = list;
        machine = computer;
        others = [];
        clearCard(extra);
        radios.clear();
        clearCard(card);
        first = missing = null;
        const preferred = recommended(machine);
        recommendedModels = tested.map(t => {
            const m = models?.find(item => item.name === t.name);
            return { ...t, ...m, size: m?.size || t.size, installed: !!m };
        }).sort((a, b) => Number(b.installed) - Number(a.installed)
            || Number(preferred.includes(b.name)) - Number(preferred.includes(a.name)));
        current = choice(config)?.model;
        if (!models) {
            if (models === null) {
                const retry = new Gtk.Button({ label: 'Look again' });
                retry.connect('clicked', reload);
                addRow(card, row('Ollama did not answer', 'Start Ollama or check the server under Advanced.', retry));
            } else addRow(card, row('Looking for models...'));
            return;
        }
        if (preferredLive !== undefined) {
            const name = 'Best for this PC';
            if (liveModel) {
                first = choiceRow(name, `Uses ${modelTitle(liveModel.name)} now and leaves room for your desktop.`, null, () => {
                    if (!updating) select({ model: 'workspace-auto', format: 'tools' });
                });
                radios.set('workspace-auto', first);
                addRow(card, first);
            } else {
                addRow(card, row(name, 'No installed model that Workspace tested fits the free graphics memory. Close a game or another large app, or choose a model below.'));
            }
        }
        if (config.model && !current && config.model !== 'workspace-auto') {
            missing = row(modelTitle(config.model), 'Voice cannot use this saved model. Choose another.');
            missing._title.wrap_mode = Pango.WrapMode.WORD_CHAR;
            addRow(card, missing);
        }
        for (const m of recommendedModels) {
            if (m.installed || fit(m.size, machine) !== 'big') add(card, m);
        }
        others = models.filter(m => !tested.some(t => t.name === m.name)).map(m => ({ ...m, installed: true, title: modelTitle(m.name) }));
        if (others.length) {
            otherRow._subtitle.label = `${others.length} on this computer`;
            addRow(card, otherRow);
            search.visible = expanded;
            search.margin_start = search.margin_end = 12;
            search.margin_bottom = 10;
            card.append(search);
            card.append(extra);
            drawOthers();
        } else if (!card.get_first_child()) addRow(card, row('No models installed', 'Open Local models to get one.'));
        sync(current);
    }

    return { widget, choice, load, sync };
}

const services = {
    chatgpt: { name: 'ChatGPT', errors },
    // A refused test means another file changed, and not a bad key.
    claude: { name: 'Claude', errors: { ...claudeErrors, invalidConfig: null } },
};

function failure(error, service) {
    if (service?.errors[error]) return service.errors[error];
    switch (error) {
    case 'invalidConfig': return 'The settings changed. Reopen this page and check your choice.';
    case 'timeout': return 'The model took too long to load or answer. Try a smaller model.';
    case 'toolsUnsupported':
    case 'actions': return 'This model could not choose the right action. Try another model or use Answers only for questions and exact commands.';
    case 'modelUnavailable': return 'The model server does not answer. Check that Ollama is running.';
    case 'modelFailed': return 'Ollama could not run this model. Check that it is installed, or try a smaller one.';
    case 'noRoom': return 'Not enough graphics memory is free. Close a game or another large app, or choose a smaller model.';
    case 'noLocalModel': return 'Workspace found no installed model that it can use here. Choose one above.';
    case 'quota': return 'The server reached its limit. Try again later.';
    case 'authentication': return 'This server needs a login. Choose a server that accepts local requests.';
    case 'malformedOutput':
    case 'truncatedOutput':
    case 'emptyOutput': return 'Voice could not use the answer. Try another model or choose Answers only under Advanced.';
    default: return service ? `Could not ask ${service.name}. Try again later.` : 'Could not start the test. Check your Voice installation.';
    }
}

export function testRow(finished = () => {}) {
    const button = new Gtk.Button({ label: 'Try it' });
    const widget = row('Test without a microphone', ' ', button);
    let request, job, message = '';
    function stop() {
        job?.cancel();
        job = null;
        message = '';
        button.label = 'Try it';
    }
    function show() {
        button.sensitive = !!request;
        widget._subtitle.label = message || (request?.format === 'text'
            ? 'Tests an answer to "What is a worktree?"'
            : 'Checks which action the model suggests for "Which workspace am I on?" without running it.')
            + (request?.source === 'claude' ? ' This uses your API key once.' : '');
    }
    button.connect('clicked', async () => {
        if (job) {
            stop();
            show();
            return;
        }
        if (!request) return;
        const cancel = job = new Gio.Cancellable();
        const service = services[request.source];
        button.label = 'Cancel';
        message = service ? `Waiting for ${service.name}...` : 'Loading the model and waiting for an answer...';
        show();
        const start = GLib.get_monotonic_time();
        let reply;
        try { reply = await tryModel(request, cancel); } catch { /* Report a helper failure below. */ }
        if (job !== cancel) return;
        stop();
        const seconds = (GLib.get_monotonic_time() - start) / 1e6;
        message = reply?.ok === true ? `Works, answered in ${seconds.toFixed(1)} s` : failure(reply?.error, service);
        show();
        finished();
    });
    function update(next, why) {
        if (JSON.stringify(next) !== JSON.stringify(request)) stop();
        request = next;
        if (!next) message = why;
        show();
    }
    return { widget, update, stop };
}
