import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { page, group, row, dim, clearCard, activeConfig, mutateConfig } from '../lib/widgets.js';
import { validCommand, validAppId } from '../lib/gestures.js';
import { keyLabel, recordKeys } from '../lib/recorder.js';
import { bindings, canonical, change, conflicts, reset } from '../lib/shortcuts.js';

let cachedDefaults = null;
let cachedActions = null;

function readData(path) {
    const file = Gio.File.new_for_uri(import.meta.url).get_parent().resolve_relative_path(path);
    return JSON.parse(new TextDecoder().decode(file.load_contents(null)[1]));
}

function staticData() {
    cachedDefaults ??= readData('../lib/shortcuts.json');
    cachedActions ??= readData('../../workspace-search/data/actions.json').actions;
    return { defaults: cachedDefaults, actions: cachedActions };
}

const label = (key) => canonical(key) ? keyLabel(key) : 'Off';

function button(text, fn, style) {
    const b = new Gtk.Button({ label: text });
    if (style) b.add_css_class(style);
    b.connect('clicked', fn);
    return b;
}

function buttons(...children) {
    const box = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
    for (const child of children) box.append(child);
    return box;
}

export function buildShortcuts(ctx, onBack) {
    const { defaults, actions } = staticData();
    const { widget, box } = page('Custom shortcuts');
    const content = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 12 });
    box.append(content);
    let cfg, rows, stop, apps;
    let cleanups = [];
    const leave = (restore = true) => stop?.(restore);
    widget.connect('unmap', () => leave(false));
    ctx.onTeardown(() => {
        clear();
        apps = null;
        cfg = null;
        rows = null;
    });

    function clear() {
        leave(false);
        for (const fn of cleanups) fn();
        cleanups = [];
        clearCard(content);
        widget.get_vadjustment().set_value(0);
    }

    function viewButton(text, fn, style) {
        const b = new Gtk.Button({ label: text });
        if (style) b.add_css_class(style);
        const id = b.connect('clicked', fn);
        cleanups.push(() => b.disconnect(id));
        return b;
    }

    function save(next) {
        const saved = mutateConfig(doc => {
            if (JSON.stringify(doc.shortcuts ?? {}) !== JSON.stringify(cfg)) return false;
            doc.shortcuts = next;
            return true;
        });
        if (!saved) ctx.oops('Could not save shortcuts. Check config.json or reopen the page to load recent changes.');
        else refresh();
    }

    function refresh() {
        clear();
        const back = new Gtk.Button({ halign: Gtk.Align.START, hexpand: true });
        back.add_css_class('flat');
        const backLabel = new Gtk.Box({ spacing: 6 });
        backLabel.append(new Gtk.Image({ icon_name: 'go-previous-symbolic' }));
        backLabel.append(new Gtk.Label({ label: 'Keyboard' }));
        back.set_child(backLabel);
        back.connect('clicked', onBack);
        const toolbar = new Gtk.Box({ spacing: 8 });
        toolbar.append(back);
        content.append(toolbar);
        const doc = activeConfig();
        cfg = doc?.shortcuts ?? {};
        if (doc === 'corrupt' || typeof cfg !== 'object' || Array.isArray(cfg)
            || ('custom' in cfg && !Array.isArray(cfg.custom))) {
            content.append(dim('Fix the shortcuts section of config.json before editing shortcuts.'));
            return;
        }
        rows = bindings(defaults, cfg);
        const add = button('Add shortcut…', () => edit({ id: null, key: '', name: '' }), 'suggested-action');
        add.sensitive = (cfg.custom?.length ?? 0) < 64;
        const restore = button('Reset to defaults…', () => {
            clear();
            content.append(group('Reset shell shortcuts?', [
                row('Restore all default keys', 'Your custom shortcuts stay in the list. Those that use a default key turn off.'),
            ]));
            content.append(buttons(button('Cancel', refresh), button('Reset to defaults', () => save(reset(defaults, cfg)), 'destructive-action')));
        });
        toolbar.append(restore);
        toolbar.append(add);
        if (!add.sensitive) content.append(dim('Remove a shortcut before adding another. The limit is 64.'));
        const bindingRow = item => {
            const text = label(item.key);
            const b = button(text, () => edit(item));
            b.update_property([Gtk.AccessibleProperty.LABEL], [item.name + ', ' + text]);
            return row(item.name, null, b);
        };
        const custom = rows.filter(r => typeof r.id === 'number');
        if (custom.length) content.append(group('Your shortcuts', custom.map(bindingRow)));
        content.append(group('Shell shortcuts', rows.filter(r => typeof r.id === 'string').map(bindingRow),
            'Select a key combination to change it or turn it off.'));
        content.append(dim('Super + Escape releases shortcuts from a game or remote desktop. Ctrl + Alt and F1 through F12 switch virtual terminals.'));
    }

    function edit(item) {
        clear();
        const builtin = typeof item.id === 'string';
        let key = item.key;
        const name = builtin ? null : new Gtk.Entry({ text: item.name, placeholder_text: 'Shortcut name', max_length: 100 });
        const record = viewButton('Record shortcut', begin);
        const keyRow = row(label(key), 'Key combination', record);
        const controls = [keyRow];
        if (!builtin) controls.unshift(row('Name', null, name));
        const form = group(builtin ? item.name : item.id === null ? 'Add shortcut' : 'Edit shortcut', controls,
            item.id === 'logout' ? 'This ends your session without asking for confirmation.' : null);
        content.append(form);
        const problem = dim('');
        const fail = text => { problem.label = text; };
        let target = () => ({ key });
        const dropdowns = [];
        let actionGroup = null;
        let kindDd = null;
        let kindSig = 0;
        if (!builtin) {
            const makePicker = (title, items, id) => {
                const dd = Gtk.DropDown.new_from_strings(items.length ? items.map(a => a.title) : ['No apps found']);
                dd.set_selected(Math.max(0, items.findIndex(a => a.id === id)));
                dd.set_expression(Gtk.PropertyExpression.new(Gtk.StringObject, null, 'string'));
                dd.set_enable_search(true);
                dd.add_css_class('settings-dark-dropdown');
                dropdowns.push(dd);
                const r = row(title, null, dd);
                r._dropdown = dd;
                return r;
            };
            const shell = makePicker('Workspace action', actions, item.action);
            const entry = new Gtk.Entry({ placeholder_text: 'notify-send "Hello"', width_chars: 24,
                text: validCommand(item.command) ? item.command.map(a => GLib.shell_quote(a)).join(' ') : '' });
            const cmd = row('Command', 'Quote arguments that contain spaces. Shell expressions stay literal.', entry);
            let app = null;
            let choices = null;
            const ensureApp = () => {
                if (app) return app;
                apps ??= Gio.AppInfo.get_all().filter(a => a.should_show() && validAppId(a.get_id()))
                    .map(a => ({ id: a.get_id(), title: a.get_display_name() })).sort((a, b) => a.title.localeCompare(b.title));
                choices = [...apps];
                if (item.app && !choices.some(a => a.id === item.app)) choices.unshift({ id: item.app, title: item.app });
                app = makePicker('App', choices, item.app);
                actionGroup._card.insert_child_after(app, shell);
                return app;
            };
            const sync = i => {
                if (i === 1) ensureApp();
                shell.visible = i === 0;
                if (app) app.visible = i === 1;
                cmd.visible = i === 2;
            };
            kindDd = Gtk.DropDown.new_from_strings(['Workspace action', 'Open an app', 'Run a command']);
            kindDd.set_selected(item.app ? 1 : item.command ? 2 : 0);
            dropdowns.push(kindDd);
            const kind = row('Action', null, kindDd);
            kind._dropdown = kindDd;
            actionGroup = group('Action', [kind]);
            actionGroup._card.append(shell);
            actionGroup._card.append(cmd);
            content.append(actionGroup);
            sync(kindDd.get_selected());
            kindSig = kindDd.connect('notify::selected', self => sync(self.get_selected()));
            target = () => {
                const data = { name: name.text.trim(), key };
                if (!data.name) throw new Error('Enter a shortcut name.');
                const selectedKind = kindDd.get_selected();
                if (selectedKind === 0) data.action = actions[shell._dropdown.selected].id;
                else if (selectedKind === 1) {
                    const appRow = ensureApp();
                    data.app = choices[appRow._dropdown.selected]?.id;
                    if (!data.app) throw new Error('Choose an app.');
                } else {
                    try { [, data.command] = GLib.shell_parse_argv(entry.text.trim()); }
                    catch { throw new Error('Enter a command and close any open quotes.'); }
                    if (!validCommand(data.command)) throw new Error('The command is empty or too long.');
                }
                return data;
            };
        }
        const submit = viewButton('Save', () => {
            try { save(change(cfg, item.id, target(), conflicts(rows, item.id, key))); }
            catch (e) { fail(e.message); }
        }, 'suggested-action');
        cleanups.push(() => {
            if (kindDd && kindSig) {
                kindDd.disconnect(kindSig);
                kindSig = 0;
            }
            for (const dd of dropdowns) {
                dd.set_expression(null);
                dd.set_model(null);
            }
            dropdowns.length = 0;
            if (actionGroup) clearCard(actionGroup._card);
            clearCard(form._card);
        });
        function update(value) {
            key = value;
            keyRow._title.label = label(key);
            const others = conflicts(rows, item.id, key);
            submit.label = others.length ? 'Replace' : 'Save';
            submit.sensitive = item.id !== null || !!key;
            fail(others.length ? `${label(key)} already runs "${others.map(r => r.name).join('", "')}". Replace turns off the previous binding.` : '');
        }
        const actionsRow = buttons(viewButton('Cancel', refresh), submit);
        if (builtin) actionsRow.prepend(viewButton('Use default', () => update(item.fallback)));
        if (item.id !== null) actionsRow.prepend(viewButton('Turn off', () => update('')));
        if (!builtin && item.id !== null)
            actionsRow.prepend(viewButton('Remove', () => save(change(cfg, item.id, null)), 'destructive-action'));
        content.append(problem);
        content.append(actionsRow);
        update(key);

        function begin() {
            leave(false);
            const win = widget.get_root();
            if (!win?.get_surface()) return;
            const prompt = group('Record shortcut', [row('Waiting for keyboard access…', 'Press Escape to cancel.', button('Cancel', () => leave(true)))]);
            const title = prompt._card.get_first_child()._title;
            widget.get_vadjustment().set_value(0);
            const children = [];
            for (let child = content.get_first_child(); child; child = child.get_next_sibling()) {
                children.push(child);
                child.visible = false;
            }
            content.append(prompt);
            const stopRecording = recordKeys(win, {
                tick: (seconds) => { title.label = `Press a key combination within ${seconds} seconds`; },
                done: (value, why) => {
                    leave(true);
                    if (value) update(value);
                    else if (why) fail(why);
                },
            });
            stop = (restore = true) => {
                stop = null;
                stopRecording();
                if (prompt.get_parent() === content) content.remove(prompt);
                // Also when another page came up meanwhile: nothing else shows them again.
                for (const child of children) child.visible = true;
                if (restore) record.grab_focus();
            };
        }
    }
    return { widget, refresh };
}
