import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { claudeWidget } from '../lib/claude-widget.js';
import { byFamily, claudeCommand, errors, used } from '../lib/claude.js';

const KEY = `sk-ant-api03-${'x'.repeat(24)}`;

export async function testClaude(Gtk, dir, check, until) {
    const now = GLib.DateTime.new_local(2026, 12, 17, 12, 0, 0);
    const at = (month, day, hour) => GLib.DateTime.new_local(2026, month, day, hour, 0, 0).to_unix();
    check(used([[at(11, 30, 23), 9, 9], [at(12, 1, 0), 1, 1000], [at(12, 17, 0), 1, 234]], now)
        === 'Today: 1 request, 234 tokens. This month: 2 requests, 1,234 tokens.', 'usage by local day and month');
    check(used(undefined, now).startsWith('Today: 0 requests, 0 tokens.'), 'no usage yet');
    const models = [
        { id: 'claude-sonnet-5-5', name: 'Sonnet 5.5', pictures: true },
        { id: 'claude-haiku-5-5', name: 'Haiku 5.5', pictures: true },
        { id: 'claude-opus-5-5', name: 'Opus 5.5', pictures: true },
        { id: 'claude-nova-1', name: 'Nova 1', pictures: false },
        { id: 'claude-opus-5', name: 'Opus 5', pictures: true },
    ];
    check(byFamily(models).map(m => m.name).join() === 'Opus 5.5,Opus 5,Sonnet 5.5,Haiku 5.5,Nova 1',
        'families together, the newest first');

    // The key goes through the pipe, and nowhere else.
    const fake = `${dir}/claude`;
    GLib.file_set_contents(fake, `#!/bin/sh
{ printf '%s\\n' "$@"; env; } > "${dir}/seen"
cat > "${dir}/stdin"
[ "$2" = wait ] && exec sleep 10
echo '{"saved":false}'
`);
    Gio.File.new_for_path(fake).set_attribute_uint32('unix::mode', 0o700, Gio.FileQueryInfoFlags.NONE, null);
    const text = name => new TextDecoder().decode(GLib.file_get_contents(`${dir}/${name}`)[1]);
    check((await claudeCommand(fake, 'check', KEY, new Gio.Cancellable())).saved === false, 'the answer comes back');
    check(text('stdin') === KEY && text('seen').startsWith('--claude\ncheck\n') && !text('seen').includes(KEY),
        'the key is no argument and no variable');
    const cancel = new Gio.Cancellable();
    const waiting = claudeCommand(fake, 'wait', KEY, cancel);
    cancel.cancel();
    check((await waiting).cancelled, 'cancel stops the check');

    let config = { answers: null, screen: null, screenTasks: false, active: false };
    let who = 'claude', localOnly = false, yes = false, reply = { saved: false }, hold = false;
    const calls = [], asked = [], saves = [];
    const win = new Gtk.Window();
    const panel = claudeWidget({
        binary: () => fake, window: () => win, chosen: () => who === 'claude', localOnly: () => localOnly,
        selection: () => config,
        select: patch => {
            saves.push(patch);
            if (!patch) config = { ...config, answers: null, screenTasks: false, active: false };
            else config = { answers: patch.answersModel ?? config.answers, screen: patch.screenModel ?? config.screen,
                screenTasks: patch.screenTasks ?? config.screenTasks, active: config.active || !!patch.answersModel };
            return true;
        },
        ask: async (_w, question) => { asked.push(question.join(' ')); return yes; },
        command: async (_b, action, key, stop) => {
            calls.push([action, key]);
            if (hold) return new Promise(resolve => stop.connect(() => resolve({ cancelled: true })));
            return reply;
        },
    });
    const all = [];
    const walk = (w = panel.widget) => {
        all.push(w);
        for (let child = w.get_first_child(); child; child = child.get_next_sibling()) walk(child);
    };
    const find = name => {
        all.length = 0;
        walk();
        return all.find(w => w._title?.label === name || w instanceof Gtk.Button && w.label === name);
    };
    const entry = () => { find(''); return all.find(w => w instanceof Gtk.PasswordEntry); };
    const said = () => { find(''); return all.filter(w => w instanceof Gtk.Label).map(w => w.label).join('\n'); };
    win.set_child(panel.widget);
    win.present();
    await until(() => entry(), 'no key');
    check(said().includes('separate from a Claude plan') && find('Get a key') && !find('Remove key'), 'the cost is named before the key');
    check(!find('Check and save').sensitive, 'nothing to check yet');

    entry().text = KEY;
    hold = true;
    const field = entry();
    find('Check and save').emit('clicked');
    check(field.text === '' && calls.at(-1).join() === `check,${KEY}` && find('Checking the key'), 'the field is empty at once');
    find('Cancel').emit('clicked');
    check(entry() && !said().includes(errors.unavailable), 'cancel is no error');
    hold = false;
    for (const error of ['invalidConfig', 'authentication', 'noCredit', 'offline', 'quota']) {
        reply = { error };
        entry().text = KEY;
        entry().emit('activate');
        await until(() => said().includes(errors[error]), error);
        check(entry().text === '' && !said().includes(KEY) && !saves.length && !asked.length, `${error} keeps Claude off`);
    }

    reply = { saved: true, models, answers: 'claude-haiku-5-5', screen: 'claude-opus-5-5', usage: [] };
    entry().text = KEY;
    entry().emit('activate');
    await until(() => asked.length === 1 && find('Send my words to Claude'), 'asks before the first words');
    check(asked[0].includes('Anthropic gets what you say') && !saves.length && !entry(), 'no is respected');
    check(!said().includes(KEY), 'the key is never shown');
    yes = true;
    find('Allow').emit('clicked');
    await until(() => find('For answers'), 'allowed');
    check(saves.at(-1).answersModel === 'claude-haiku-5-5' && !config.screenTasks && !find('For screen tasks'),
        'a fast model answers and the screen stays off');
    const list = line => { const m = line._dropdown.model; return Array.from({ length: m.get_n_items() }, (_, i) => m.get_item(i).get_string()); };
    check(list(find('For answers')).join() === 'Opus 5.5,Opus 5,Sonnet 5.5,Haiku 5.5,Nova 1'
        && find('For answers')._dropdown.selected === 3, 'the picker has every model');
    const section = i => { const m = find('For answers')._dropdown.model; return m.get_section(i).join(); };
    check(section(0) === '0,2' && section(3) === '3,4', 'each family is a section');
    const before = saves.length;
    find('For answers')._dropdown.selected = 2;
    check(saves.length === before + 1 && config.answers === 'claude-sonnet-5-5' && find('For answers')._dropdown.selected === 2, 'another model');

    yes = false;
    find('Use Claude for screen tasks')._switch.active = true;
    await until(() => asked.length === 3 && !find('Use Claude for screen tasks')._switch.active, 'a no turns the switch back');
    check(asked[2].includes('picture of the screen') && asked[2].includes('Every step') && !config.screenTasks, 'the screen has its own question');
    yes = true;
    find('Use Claude for screen tasks')._switch.active = true;
    await until(() => find('For screen tasks'), 'screen tasks on');
    check(config.screen === 'claude-opus-5-5' && config.answers === 'claude-sonnet-5-5', 'two models');
    check(!list(find('For screen tasks')).includes('Nova 1'), 'only models that read pictures');

    reply = { ...reply, models: models.filter(m => m.id !== 'claude-sonnet-5-5') };
    const settled = saves.length;
    find('Refresh').emit('clicked');
    await until(() => said().includes('no longer offers claude-sonnet-5-5'), 'a lost model is named');
    check(saves.length === settled && config.answers === 'claude-sonnet-5-5', 'and not replaced');
    check(find('For answers')._dropdown.selected === 0 && list(find('For answers'))[0] === 'Choose a model', 'it asks for a choice');
    find('For answers')._dropdown.selected = 1;
    check(config.answers === 'claude-opus-5-5' && !said().includes('no longer offers'), 'the choice counts');

    find('Use Claude for screen tasks')._switch.active = false;
    check(!config.screenTasks && config.active && asked.length === 4, 'off needs no question');
    localOnly = true;
    panel.refresh();
    check(find('Claude is paused') && !find('For answers') && find('Remove key'), 'local only pauses Claude');
    find('Turn off Claude').emit('clicked');
    check(saves.at(-1) === null && !config.active, 'and it can be turned off');
    localOnly = false;
    reply = { error: 'unavailable' };
    config.screenTasks = true;
    panel.refresh();
    find('Remove key').emit('clicked');
    check(saves.at(-1) === null && calls.at(-1)[0] === 'remove', 'stop the use before the key goes');
    await until(() => find('Try again'), 'the key could not be removed');
    const stops = saves.length;
    config.screenTasks = true;
    panel.refresh();
    find('Try again').emit('clicked');
    check(saves.length === stops + 1 && saves.at(-1) === null && calls.at(-1)[0] === 'remove', 'trying again stops the use as well');
    await until(() => find('Remove key'), 'failed again');
    reply = { saved: false };
    find('Remove key').emit('clicked');
    await until(() => entry(), 'removed');

    who = 'local';
    win.set_child(null);
    reply = { error: 'keyring' };
    win.set_child(panel.widget);
    await until(() => find('Set up'), 'one row for people who do not use it');
    check(!said().includes(errors.keyring) && !entry(), 'a locked keyring does not bother them');
    find('Set up').emit('clicked');
    await until(() => said().includes(errors.keyring), 'but it does when they want it');
    win.destroy();
}
