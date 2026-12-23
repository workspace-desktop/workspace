import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import { confirmDialog } from './dialog.js';
import { group, row, switchRow, comboRow, dim, clearCard } from './widgets.js';
import { byFamily, claudeCommand, errors, family, used } from './claude.js';

const keys = 'https://platform.claude.com/keys/api-keys';
const usage = 'https://platform.claude.com/usage';
const ANSWERS = ['Send your words to Claude?',
    'Anthropic gets what you say to Voice, after you finish speaking, with a few earlier requests and facts you told Claude. Audio stays here. Every answer uses your API key and costs money.'];
const SCREEN = ['Send pictures of your screen to Claude?',
    'Claude takes over when a request needs the screen or a web search, or when whoever answers says so. For each step, Anthropic gets your words, what was done so far and a picture of the screen that Voice works on, with your drawings. Every step uses your API key and costs money.'];

function button(label, click) {
    const b = new Gtk.Button({ label, valign: Gtk.Align.CENTER });
    b.connect('clicked', click);
    return b;
}

const confirm = (window, [message, detail], cancel) =>
    confirmDialog(window, { message, detail, action: 'Allow', cancellable: cancel });

/** Put a title with the family above its models in the open list. */
function groupFamilies(dropdown, names) {
    dropdown.model = new Gtk.SortListModel({
        model: dropdown.model,
        section_sorter: Gtk.CustomSorter.new((a, b) =>
            names.get(a.get_string())[0] - names.get(b.get_string())[0]),
    });
    const header = new Gtk.SignalListItemFactory();
    header.connect('setup', (_f, h) => {
        h.child = new Gtk.Label({ xalign: 0 });
        h.child.add_css_class('dim-label');
    });
    header.connect('bind', (_f, h) => { h.child.label = names.get(h.item.get_string())[1]; });
    dropdown.header_factory = header;
}

/**
 * The key, the models and the switch for screen tasks. The calling page saves.
 * `selection()` is { active, answers, screen, screenTasks }. `select(patch)`
 * takes { answersModel, screenModel, screenTasks } or null to stop all use.
 */
export function claudeWidget({ binary, selection, select, window, chosen, localOnly = () => false, changed = () => {}, command = claudeCommand, ask = confirm }) {
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6 });
    let job = null, action = '', error = '', failed = '', asking = false;
    /** The last answer of the voice program. Null before the first one. */
    let account = null;
    let open = false;

    function stop() {
        const old = job;
        job = null;
        if (action !== 'remove') old?.cancel();
        action = '';
        asking = false;
    }

    async function run(next, key = null) {
        stop();
        const cancel = new Gio.Cancellable();
        job = cancel;
        action = next;
        error = '';
        render();
        const reply = await command(binary(), next, key, cancel);
        if (job !== cancel) {
            // Removing goes on when the page closes. What a new visit read may be older.
            if (next === 'remove' && !asking && ['', 'status'].includes(action) && box.get_mapped()) run('status');
            return;
        }
        job = null;
        action = '';
        failed = reply.error ? next : '';
        if (reply.error) error = reply.error;
        else account = reply;
        render();
        changed();
        if (!error && next !== 'remove') consent();
    }

    async function question(text, patch) {
        if (asking) return;
        stop();
        asking = true;
        const cancel = job = new Gio.Cancellable();
        const yes = await ask(window(), text, cancel);
        if (job !== cancel) return;
        job = null;
        asking = false;
        if (yes) select(patch);
        render();
    }

    /** The user chose Claude and the key works, but nobody asked them yet. */
    function consent() {
        const { answers } = selection();
        if (chosen() && account?.saved && !answers && account.answers && !localOnly())
            question(ANSWERS, { answersModel: account.answers });
    }

    function keyRow() {
        const entry = new Gtk.PasswordEntry({ hexpand: true, width_chars: 16, placeholder_text: 'sk-ant-api...' });
        entry.update_property([Gtk.AccessibleProperty.LABEL], ['Claude API key']);
        const check = () => {
            const key = entry.text.trim();
            entry.text = '';
            if (key) run('check', key);
        };
        const save = button('Check and save', check);
        save.sensitive = false;
        entry.connect('changed', () => { save.sensitive = !!entry.text.trim(); });
        entry.connect('activate', check);
        const controls = new Gtk.Box({ spacing: 6 });
        controls.append(entry);
        controls.append(save);
        const line = row('API key', 'Create a key in the Claude Console and paste it here. Workspace keeps it in your keyring.', controls);
        line.orientation = Gtk.Orientation.VERTICAL;
        return line;
    }

    function picker(title, saved, models, choose) {
        const list = byFamily(models);
        const known = list.findIndex(m => m.id === saved);
        const gone = !!saved && known < 0;
        const names = new Map(list.map(m => [m.name, [1 + list.findIndex(o => family(o) === family(m)), family(m)]]));
        const labels = list.map(m => m.name);
        if (gone) {
            labels.unshift('Choose a model');
            names.set(labels[0], [0, 'Not available']);
        }
        const selected = Math.max(0, known);
        // A new list selects its first entry. That is not a choice.
        let ready = false;
        const line = comboRow(title, gone ? `Anthropic no longer offers ${saved} for your key. Choose another model.` : null,
            labels, selected, i => {
                if (!ready) return;
                const model = list[i - Number(gone)];
                if (model) choose(model.id);
                render();
            });
        groupFamilies(line._dropdown, names);
        line._dropdown.selected = selected;
        ready = true;
        return line;
    }

    function render() {
        clearCard(box);
        const use = selection();
        const paused = localOnly();
        const using = use.active || use.screenTasks;
        // A locked keyring only matters to someone who wants Claude.
        const locked = error === 'keyring' && (chosen() || open || using);
        const rows = [];
        const notes = [];
        const links = [];
        if (!binary()) {
            rows.push(row('Claude is unavailable', 'This installation has no voice support.'));
        } else if (action && !(action === 'status' && (account || !(chosen() || using)))) {
            rows.push(row({ check: 'Checking the key', models: 'Looking for models', remove: 'Removing the key' }[action] ?? 'Looking for your key',
                action === 'check' ? 'This asks Anthropic for the list of models. It costs nothing.' : null,
                action === 'check' ? button('Cancel', () => { stop(); render(); }) : new Gtk.Spinner({ spinning: true })));
        } else {
            if (paused) rows.push(row('Claude is paused', 'Only assistants on this computer may answer. You can change this in AI assistants.',
                using ? button('Turn off Claude', () => { select(null); render(); }) : null));
            if (error && (error !== 'keyring' || locked)) rows.push(row('Could not use Claude', errors[error] || errors.unavailable,
                account?.saved ? button('Try again', () => run(failed === 'remove' ? 'remove' : 'models')) : error === 'keyring' ? button('Try again', () => run('status')) : null));
            if (account?.saved) {
                rows.push(row('API key saved', 'Your keyring keeps it. Settings cannot show it again.', button('Remove key', () => {
                    if (!using || select(null)) run('remove');
                })));
                if (!paused) {
                    if (use.active) {
                        rows.push(picker('For answers', use.answers, account.models, id => select({ answersModel: id })));
                    } else if (chosen()) {
                        rows.push(row('Send my words to Claude', 'Voice asks Claude only after you allow it.',
                            button('Allow', () => question(ANSWERS, { answersModel: account.answers }))));
                    }
                    const able = account.models.filter(m => m.pictures);
                    const screen = switchRow('Use Claude for screen tasks', able.length
                        ? 'Claude takes over when a request needs the screen or a web search. Anthropic gets your words and a picture of the screen for each step, and each step costs money.'
                        : 'Your key has no model that can read pictures.', use.screenTasks, on => {
                        if (on === selection().screenTasks) return;
                        if (!on) { select({ screenTasks: false }); render(); return; }
                        const keep = able.some(m => m.id === use.screen) ? use.screen : account.screen;
                        question(SCREEN, { screenTasks: true, screenModel: keep });
                    });
                    screen._switch.sensitive = use.screenTasks || !!able.length;
                    rows.push(screen);
                    if (use.screenTasks) rows.push(picker('For screen tasks', use.screen, able, id => select({ screenModel: id })));
                    const refresh = row('Models', `${account.models.length} for your key`, button('Refresh', () => run('models')));
                    rows.push(refresh);
                }
                rows.push(row('Used with this key', `${used(account.usage)} Counted on this computer.`,
                    Gtk.LinkButton.new_with_label(usage, 'Usage at Anthropic')));
            } else if (!locked && !paused) {
                if (chosen() || open || using) {
                    rows.push(keyRow());
                    links.push(Gtk.LinkButton.new_with_label(keys, 'Get a key'));
                } else rows.push(row('Claude with an API key', 'Claude can answer or work on the screen. It needs a key from Anthropic.',
                    button('Set up', () => { open = true; if (error) run('status'); else render(); })));
            }
        }
        if (account?.saved || links.length || action === 'check')
            notes.push(dim('Anthropic bills your API key for each use. This is separate from a Claude plan.'));
        box.append(group('Claude', rows));
        for (const note of notes) box.append(note);
        for (const link of links) {
            link.halign = Gtk.Align.START;
            box.append(link);
        }
    }
    render();
    box.connect('map', () => { if (binary()) run('status'); });
    box.connect('unmap', () => {
        stop();
        open = false;
        error = '';
        render();
    });
    return {
        widget: box, stop, refresh: render, consent,
        recount() { if (binary() && !job) run('status'); },
        /** Undefined until the voice program has said whether there is a key. */
        ready: () => account?.saved,
        name: id => account?.models?.find(m => m.id === id)?.name ?? id,
    };
}
