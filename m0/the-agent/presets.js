import Gtk from 'gi://Gtk?version=4.0';
import { box, button, clear, label, line, key, browse } from './picker.js';
import { readJson, writeJson, preserveBroken } from './magic-store.js';

const file = 'presets.json';
const safe = (v, max) => typeof v === 'string' && v.trim() && v.length <= max && !/[\p{C}]/u.test(v);
const idPattern = /^[a-zA-Z0-9_-]{1,128}$/;
export function botId(link) {
    const value = link.trim();
    const app = /^grokbot:\/\/app\/v1\/(?:prompt|bot)\?id=([\w-]{1,128})(?:&[^\s#]*)?$/.exec(value);
    if (app) return app[1];
    const web = /^https:\/\/(?:x\.ai|grok\.com)\/bot\/([\w-]{1,128})\/?$/.exec(value.split(/[?#]/, 1)[0]);
    if (!web || /^(?:plugin|plugins|prompt|download|settings|share|help|login|app|new)$/i.test(web[1])) return null;
    return web[1];
}

export function loadPresets(recover = false) {
    const saved = readJson(file, true);
    const initial = ['What is this?', 'Copy the text', 'Add to calendar'].map(title =>
        ({ kind: 'preset', title, text: title, destination: '' }));
    const presets = Array.isArray(saved?.presets) ? saved.presets.slice(0, 32).filter(p =>
        p?.kind === 'preset' && safe(p.title, 40) && safe(p.text, 2048) &&
        (p.destination === '' || safe(p.destination, 1100))) : initial;
    const bots = Array.isArray(saved?.bots) ? saved.bots.slice(0, 16).filter(b =>
        b?.kind === 'bot' && safe(b.title, 32) && typeof b.id === 'string' && idPattern.test(b.id)) : [];
    let backup;
    if (recover && (!Array.isArray(saved?.presets) || !Array.isArray(saved?.bots) ||
        saved.presets.length !== presets.length || saved.bots.length !== bots.length)) {
        backup = preserveBroken(file);
        // Keep the good ones where the sheet reads them.
        if (backup) writeJson(file, { presets, bots }, true);
    }
    return { presets, bots, backup };
}

export function editor(dir, done) {
    const widget = box(true, 10);
    let values;
    try { values = loadPresets(true); }
    catch {
        widget.append(label('Could not keep a backup of your presets. Your file has not changed.'));
        widget.append(button('Back', done));
        return { widget, back: done };
    }
    const { presets, bots, backup } = values;
    const heading = box();
    const title = label('Presets', { hexpand: true, css_classes: ['title'] });
    heading.append(title);
    const finishEditing = button('Done', done);
    heading.append(finishEditing);
    widget.append(heading);
    if (backup) widget.append(label('Some presets could not be read. The original file is saved as ' + backup + '.'));
    const form = box(true);
    widget.append(form);
    const error = label('', { visible: false });
    widget.append(error);
    const list = box(true, 4);
    widget.append(list);
    const explain = 'In Grok Bot, choose the bot name, then Share and Copy link.';
    let picker, updateDestination;
    const fail = why => { error.label = why; error.visible = true; };
    function save(change) {
        const before = [[...presets], [...bots]];
        change();
        try {
            writeJson(file, { presets, bots }, true);
            showList();
        } catch {
            presets.splice(0, Infinity, ...before[0]);
            bots.splice(0, Infinity, ...before[1]);
            fail('Could not save your presets.');
        }
    }
    function edit(current = null, bot = false) {
        picker = updateDestination = null;
        clear(form);
        clear(list);
        error.visible = false;
        finishEditing.visible = list.visible = false;
        form.visible = true;
        const items = bot ? bots : presets;
        title.label = (current ? 'Edit ' : 'New ') + (bot ? 'Grok Bot' : 'preset');
        const name = new Gtk.Entry({ max_length: bot ? 32 : 40, text: current?.title ?? '', placeholder_text: 'Name' });
        const text = new Gtk.Entry({ max_length: bot ? 512 : 2048, placeholder_text: bot ? 'Bot link' : 'Message',
            text: bot ? (current ? 'grokbot://app/v1/prompt?id=' + current.id : '') : current?.text ?? '' });
        form.append(name);
        if (bot) form.append(label(explain));
        form.append(text);
        let destination = current?.destination ?? '';
        let projectPath = current?.projectPath;
        if (!bot) {
            const choose = button('', () => {
                form.visible = list.visible = error.visible = false;
                const finish = target => {
                    widget.remove(picker.widget);
                    picker = null;
                    form.visible = true;
                    if (target !== undefined) {
                        destination = key(target);
                        projectPath = target?.path;
                        update();
                    }
                };
                picker = browse(dir, bots, finish, () => finish(), { other: dir.local });
                picker.widget.prepend(button('Use the current destination', () => finish(null)));
                widget.append(picker.widget);
                picker.search.grab_focus();
            });
            function update() {
                const t = dir.targets(bots).find(t => key(t) === destination);
                choose.set_child(label(destination ? 'Send to ' + (t?.title ?? 'saved destination') : 'Choose a fixed destination'));
            }
            updateDestination = update;
            if (destination.startsWith('thread:') || destination.startsWith('project:')) {
                dir.start();
                if (dir.paths.includes(projectPath)) dir.connection.more([projectPath]);
            }
            update();
            form.append(choose);
        }
        const actions = box();
        const submit = () => {
            const title = name.text.trim(), value = text.text.trim();
            if (!safe(title, bot ? 32 : 40) || !safe(value, 2048)) return fail(bot ? 'Enter a name and a bot link.' : 'Enter a name and a message.');
            const id = bot ? botId(value) : null;
            if (bot && !id) return fail('Paste the link you copied in Grok Bot.');
            if (items.some(t => t !== current && (t.title.toLowerCase() === title.toLowerCase() || (bot && t.id === id))))
                return fail('That name or link is already saved.');
            if (!current && items.length >= (bot ? 16 : 32)) return fail('Delete an item before adding another.');
            const item = bot ? { kind: 'bot', id, title } : { kind: 'preset', title, text: value, destination, projectPath };
            if (bot && current && current.id !== id) return fail('Add a new bot to use a different link.');
            save(() => {
                if (bot && current) {
                    const i = presets.findIndex(p => p.destination === key(current) && p.title === 'Send to ' + current.title);
                    if (i >= 0) presets[i] = { ...presets[i], title: 'Send to ' + title };
                }
                if (current) items[items.indexOf(current)] = item;
                else items.push(item);
                if (bot && !current && presets.length < 32)
                    presets.push({ kind: 'preset', title: 'Send to ' + title, text: 'What is this?', destination: key(item) });
            });
        };
        actions.append(button('Save', submit, 'send'));
        actions.append(button('Back', showList));
        form.append(actions);
        name.grab_focus();
    }
    function remove(item) {
        save(() => {
            const items = item.kind === 'bot' ? bots : presets;
            items.splice(items.indexOf(item), 1);
            if (item.kind === 'bot') {
                const i = presets.findIndex(p => p.destination === key(item) && p.title === 'Send to ' + item.title);
                if (i >= 0) presets.splice(i, 1);
            }
        });
    }
    function deleteButton(item) {
        const btn = button('', () => remove(item), 'flat');
        btn.icon_name = 'user-trash-symbolic';
        btn.tooltip_text = 'Delete ' + item.title;
        return btn;
    }
    function showList() {
        clear(form);
        clear(list);
        picker = updateDestination = null;
        title.label = 'Presets';
        form.visible = error.visible = false;
        finishEditing.visible = list.visible = true;
        for (const [i, p] of presets.entries()) {
            const row = box(false, 4);
            const open = line(p.title, '', () => edit(p));
            open.tooltip_text = 'Edit ' + p.title;
            open.hexpand = true;
            row.append(open);
            for (const step of [-1, 1]) {
                const at = i + step;
                if (!presets[at]) continue;
                const move = button(step < 0 ? '↑' : '↓',
                    () => save(() => { [presets[i], presets[at]] = [presets[at], presets[i]]; }));
                move.tooltip_text = step < 0 ? 'Move up' : 'Move down';
                row.append(move);
            }
            row.append(deleteButton(p));
            list.append(row);
        }
        list.append(button('New preset', () => edit(), 'send'));
        list.append(label('Grok Bot', { margin_top: 12, css_classes: ['title'] }));
        for (const b of bots) {
            const row = box();
            const open = line(b.title, '', () => edit(b, true));
            open.hexpand = true;
            row.append(open);
            row.append(deleteButton(b));
            list.append(row);
        }
        list.append(button('Add Grok Bot', () => edit(null, true)));
    }
    showList();
    return { widget, draw() { picker?.draw(); updateDestination?.(); },
        back() {
            if (picker) picker.back();
            else if (form.visible) showList();
            else done();
        },
    };
}
