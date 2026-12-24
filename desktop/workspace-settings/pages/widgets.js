// Widgets on the desktop: which ones are there, their settings and keys, what they
// may reach, and the prompt for an agent that writes a new one. The widgets
// themselves run in workspace-widgets/widgets.js, which watches the same files.
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';

import { confirmDialog, questionWindow } from '../lib/dialog.js';
import { addRow, clearCard, comboRow, copyText, dim, group, openLink, page, row, runCmd, runCmdWithInput, switchRow } from '../lib/widgets.js';
import * as store from '../../workspace-widgets/lib/store.js';
import { permissionSentences, settingValue } from '../../workspace-widgets/lib/manifest.js';
import { agentPrompt } from '../../workspace-widgets/lib/prompt.js';
import { splitUrl } from '../../workspace-widgets/lib/rules.js';

const KEYRING = GLib.build_filenamev([store.KIT_DIR, 'keyring.js']);
const SAVE_MS = 700;

const wrap = (r) => {
    r._title.set_wrap_mode(Pango.WrapMode.WORD_CHAR);
    r._subtitle?.set_wrap_mode(Pango.WrapMode.WORD_CHAR);
    return r;
};
const button = (label, run, classes = []) => {
    const b = new Gtk.Button({ label, css_classes: classes });
    b.connect('clicked', run);
    return b;
};
const named = (w, text) => { w.update_property([Gtk.AccessibleProperty.LABEL], [text]); return w; };
const home = (path) => (path.startsWith(`${GLib.get_home_dir()}/`) ? `~${path.slice(GLib.get_home_dir().length)}` : path);

/** One keyring call. The value goes through stdin, never into the list of processes. */
async function keyringCall(action, widget, key, host, value = '') {
    const argv = ['gjs', '-m', KEYRING, action, widget, key, host];
    const r = action === 'store' ? await runCmdWithInput(argv, value, { timeoutMs: 120000 }) : await runCmd(argv, { timeoutMs: 120000 });
    return { ok: r.ok, message: r.stderr.trim().split('\n').pop() };
}

/** What the list says about a widget. */
function stateText(w) {
    if (!w.manifest) return `It has a mistake in line ${w.problems[0].line} of widget.json: ${w.problems[0].message}`;
    if (!store.readPlace(w.id)) return w.manifest.description;
    if (permissionSentences(w.manifest).length > 0 && !store.isAllowed(w)) return 'It waits for your answer on the desktop.';
    const error = store.readLast(w.id)?.error;
    return error ? `The last refresh failed: ${error.message}` : w.manifest.description;
}

export function buildWidgets(ctx, keyring = keyringCall) {
    const widget = new Gtk.Stack({ hexpand: true, vexpand: true, hhomogeneous: false, vhomogeneous: false });
    const cancel = new Gio.Cancellable();
    const timers = new Map();   // key -> { id, run }
    let monitors = [];
    let view = null;

    // A change that waits is written when the page closes.
    const later = (key, ms, run) => {
        const old = timers.get(key);
        if (old) GLib.source_remove(old.id);
        timers.set(key, {
            run, id: GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { timers.delete(key); run(); return GLib.SOURCE_REMOVE; }),
        });
    };
    const flush = () => {
        const all = [...timers.values()];
        timers.clear();
        for (const t of all) { GLib.source_remove(t.id); t.run(); }
    };
    ctx.onTeardown(() => {
        flush();
        cancel.cancel();
        for (const m of monitors) m.cancel();
        monitors = [];
    });
    const attempt = (run) => {
        try { return run(); } catch (e) { ctx.oops(e.message); return undefined; }
    };
    // A write to the settings file makes the host refresh the widget.
    const set = (w, key, value) => attempt(() => store.writeSetting(w, key, value));

    function watch() {
        for (const m of monitors) m.cancel();
        const placed = store.placedIds().map((id) => GLib.build_filenamev([store.STATE_DIR, id]));
        // A folder monitor does not look inside the folders in it. The user's widgets are not made here: one may just have gone.
        const own = store.allWidgets().filter((w) => !w.builtin).map((w) => w.dir);
        monitors = [store.DESKTOP_DIR, store.WIDGETS_DIR, ...placed, ...own].flatMap((path) => {
            try {
                if (!own.includes(path)) GLib.mkdir_with_parents(path, 0o700);
                const m = Gio.File.new_for_path(path).monitor_directory(Gio.FileMonitorFlags.WATCH_MOVES, null);
                m.connect('changed', () => later('sync', 250, () => { if (!cancel.is_cancelled()) { watch(); view?.sync(); } }));
                return [m];
            } catch (e) {
                logError(e, 'workspace-settings: could not watch the widgets');
                return [];
            }
        });
    }

    function show(next) {
        flush();
        const old = widget.get_visible_child();
        view = next;
        widget.add_child(next.widget);
        widget.set_visible_child(next.widget);
        if (old) widget.remove(old);
        next.start?.grab_focus();
    }

    function ask(message, detail, action, done) {
        confirmDialog(ctx.getWindow(), { message, detail, action, cancellable: cancel }).then((yes) => {
            if (yes && !cancel.is_cancelled()) done();
        });
    }

    function copy(text, b) {
        if (!copyText(text, b)) return ctx.oops('Could not copy the text.');
        const { label } = b;
        if (label === 'Copied') return undefined;
        b.label = 'Copied';
        GLib.timeout_add(GLib.PRIORITY_DEFAULT, 2000, () => { b.label = label; return GLib.SOURCE_REMOVE; });
        return undefined;
    }

    const openFolder = (path) => openLink(GLib.filename_to_uri(path, null), (e) => ctx.oops(e.message));

    // After a failure the switch shows again where the widget is.
    const place = (w, sw) => {
        const placed = () => store.readPlace(w.id) !== null;
        if (sw.active === placed()) return;
        attempt(() => {
            if (sw.active) store.writePlace(w.id, {});
            else store.removePlace(w.id);
        });
        sw.active = placed();
    };

    // --- the list ------------------------------------------------------------------

    function listRow(w) {
        const name = w.manifest?.name ?? w.id;
        const inner = wrap(row(name, stateText(w), new Gtk.Image({ icon_name: 'go-next-symbolic', css_classes: ['dim-label'] })));
        const open = new Gtk.Button({ child: inner, css_classes: ['flat', 'storage-link'], hexpand: true });
        named(open, name);
        open.connect('clicked', () => showWidget(w.id));
        const on = store.readPlace(w.id) !== null;
        const sw = new Gtk.Switch({ active: on, valign: Gtk.Align.CENTER, margin_end: 16, sensitive: w.manifest !== null || on });
        named(sw, `${name} on the desktop`);
        sw.tooltip_text = sw.sensitive ? 'On the desktop' : 'Fix the mistake first';
        sw.connect('notify::active', () => place(w, sw));
        const line = new Gtk.Box({});
        line.append(open);
        line.append(sw);
        Object.assign(line, { _title: inner._title, _subtitle: inner._subtitle, _open: open, _switch: sw });
        return line;
    }

    function showList(from = null) {
        const { widget: scroller, box } = page('Widgets', 'Small cards on your desktop. Hold Super and drag one to move it, or drag its bottom right corner to change its size.');
        const own = group('Your widgets', []);
        const shipped = group('Widgets from Workspace', []);
        const write = button('Copy the prompt for an agent', () => copy(agentPrompt(), write));
        const makeOne = wrap(row('Let your AI agent write one', 'Copy the prompt, paste it into your agent and write what you want to see. The agent makes the widget, checks it and puts it on the desktop. You decide what it may reach.', null));
        const actions = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END, css_classes: ['scratch-actions'] });
        actions.append(button('Open the folder', () => { GLib.mkdir_with_parents(store.WIDGETS_DIR, 0o755); openFolder(store.WIDGETS_DIR); }));
        actions.append(write);
        const make = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        make.append(makeOne);
        make.append(actions);
        for (const g of [own, shipped, group('Make a widget', [make])]) box.append(g);
        const next = { widget: scroller, rows: new Map(), copyButton: write };
        let drawn = null;
        next.sync = () => {
            const all = store.allWidgets();
            const now = JSON.stringify(all.map((w) => [w.id, w.builtin, w.manifest?.name, stateText(w), store.readPlace(w.id) !== null]));
            if (now === drawn) return;
            drawn = now;
            const focus = [...next.rows].find(([, r]) => r._open.is_focus() || r._switch.is_focus());
            const onSwitch = focus?.[1]._switch.is_focus();
            next.rows.clear();
            for (const g of [own, shipped]) {
                clearCard(g._card);
                for (const w of all.filter((x) => x.builtin === (g === shipped))) {
                    const r = listRow(w);
                    next.rows.set(w.id, r);
                    addRow(g._card, r);
                }
                g.visible = g._card.get_first_child() !== null;
            }
            const again = next.rows.get(focus?.[0]);
            if (again) (onSwitch ? again._switch : again._open).grab_focus();
        };
        next.sync();
        next.start = next.rows.get(from)?._open ?? null;
        show(next);
    }

    // --- one widget ------------------------------------------------------------------

    /** A text that is saved a moment after the last key, once it is valid. */
    function textSetting(w, s, value) {
        const entry = new Gtk.Entry({ text: value, width_chars: 18, hexpand: false, max_length: 2000 });
        const wrong = 'Write the whole address, starting with https://';
        const r = wrap(row(s.label, s.help ?? (s.type === 'url' ? ' ' : null), entry));
        named(entry, s.label);
        entry.connect('changed', () => {
            const fits = settingValue(s, entry.text) !== undefined;
            if (s.type === 'url') r._subtitle.label = fits ? s.help ?? '' : wrong;
            if (s.type === 'url' && fits) r._subtitle.visible = Boolean(s.help);
            else if (r._subtitle) r._subtitle.visible = true;
            if (fits) later(`${w.id} ${s.key}`, SAVE_MS, () => set(w, s.key, entry.text));
            else later(`${w.id} ${s.key}`, SAVE_MS, () => {});
        });
        if (s.type === 'url' && !s.help) r._subtitle.visible = false;
        r._entry = entry;
        return r;
    }

    function pathSetting(w, s, value) {
        const folder = s.type === 'folder';
        const choose = button('Choose…', () => {
            const d = new Gtk.FileDialog({ title: s.label });
            const done = (_d, result) => {
                try {
                    const path = (folder ? d.select_folder_finish(result) : d.open_finish(result))?.get_path();
                    if (!path) return;
                    set(w, s.key, path);
                    r._subtitle.label = home(path);
                } catch { /* closed */ }
            };
            if (folder) d.select_folder(ctx.getWindow(), cancel, done);
            else d.open(ctx.getWindow(), cancel, done);
        });
        named(choose, `Choose: ${s.label}`);
        const r = wrap(row(s.label, value ? home(value) : s.help ?? (folder ? 'No folder is chosen yet.' : 'No file is chosen yet.'), choose));
        return r;
    }

    function numberSetting(w, s, value) {
        const whole = [s.min, s.max, s.default, value].every((n) => n === undefined || Number.isInteger(n));
        const spin = Gtk.SpinButton.new_with_range(s.min ?? -1e9, s.max ?? 1e9, whole ? 1 : 0.1);
        spin.value = value;
        spin.connect('value-changed', () => later(`${w.id} ${s.key}`, SAVE_MS, () => set(w, s.key, whole ? spin.get_value_as_int() : spin.value)));
        named(spin, s.label);
        return wrap(row(s.label, s.help ?? null, spin));
    }

    /** A small window with fields. `done(values)` may return a text that says what is wrong. */
    function form(title, text, fields, action, done) {
        let win = null;
        const fault = new Gtk.Label({ xalign: 0, wrap: true, visible: false, css_classes: ['settings-question-text'] });
        const submit = () => {
            const problem = done();
            fault.label = problem ?? '';
            fault.visible = Boolean(problem);
            if (!problem) win.destroy();
        };
        win = questionWindow(ctx.getWindow(), { title, text, escape: () => win.destroy(), buttons: [['Cancel', null, () => win.destroy()], [action, 'suggested-action', submit]] });
        for (const [label, w] of fields) {
            const l = new Gtk.Label({ label, xalign: 0 });
            win._body.append(l);
            win._body.append(named(w, label));
            if (w instanceof Gtk.Entry) w.connect('activate', submit);
        }
        win._body.append(fault);
        win.present();
        fields[0][1].grab_focus();
        return win;
    }

    function linkRows(w, s, redraw) {
        const links = () => store.readSettings(w)[s.key];
        const rows = links().map((l, i) => {
            const remove = new Gtk.Button({ icon_name: 'edit-delete-symbolic', css_classes: ['flat'], tooltip_text: 'Remove' });
            named(remove, `Remove ${l.label}`);
            remove.connect('clicked', () => { set(w, s.key, links().filter((_x, j) => j !== i)); redraw(); });
            return wrap(row(l.label, l.url ?? `App: ${l.app}`, remove));
        });
        // A list that does not pass the check reads as empty, and the next save would lose every link.
        const addLink = (link) => {
            const next = [...links(), link];
            if (settingValue(s, next) === undefined) return next.length > 30 ? 'There are 30 links already. Remove one first.' : 'This link cannot be saved.';
            set(w, s.key, next);
            redraw();
            return null;
        };
        const site = button('Add a website…', () => {
            const name = new Gtk.Entry({ max_length: 60 });
            const url = new Gtk.Entry({ max_length: 2000, placeholder_text: 'https://' });
            form('Add a website', '', [['Address', url], ['Name', name]], 'Add', () => {
                const address = /^[a-z]+:\/\//i.test(url.text.trim()) ? url.text.trim() : `https://${url.text.trim()}`;
                const at = splitUrl(address);
                if (!at || !at.host.includes('.')) return 'Write an address such as https://example.com';
                return addLink({ label: name.text.trim() || at.host.replace(/^www\./, '').slice(0, 60), url: address });
            });
        });
        const app = button('Add an app…', () => {
            const apps = Gio.AppInfo.get_all().filter((a) => a.should_show()).sort((a, b) => a.get_name().localeCompare(b.get_name()));
            const pick = Gtk.DropDown.new_from_strings(apps.map((a) => a.get_name()));
            pick.enable_search = true;
            pick.expression = Gtk.PropertyExpression.new(Gtk.StringObject.$gtype, null, 'string');
            form('Add an app', '', [['App', pick]], 'Add', () => {
                const a = apps[pick.selected];
                if (!a) return 'Choose an app';
                return addLink({ label: a.get_name().slice(0, 60), app: a.get_id().replace(/\.desktop$/, '') });
            });
        });
        const add = new Gtk.Box({ spacing: 8 });
        add.append(site);
        add.append(app);
        return [wrap(row(s.label, s.help ?? null, add)), ...rows];
    }

    function settingRows(w, redraw) {
        const values = store.readSettings(w);
        return w.manifest.settings.flatMap((s) => {
            const value = values[s.key];
            switch (s.type) {
            case 'switch': return [wrap(switchRow(s.label, s.help ?? null, value, (on) => set(w, s.key, on)))];
            case 'choice': return [wrap(comboRow(s.label, s.help ?? null, s.choices.map((c) => c.label), s.choices.findIndex((c) => c.value === value), (i) => set(w, s.key, s.choices[i].value)))];
            case 'number': return [numberSetting(w, s, value)];
            case 'file': case 'folder': return [pathSetting(w, s, value)];
            case 'links': return linkRows(w, s, redraw);
            default: return [textSetting(w, s, value)];
            }
        });
    }

    function keyRow(w, key, k) {
        const entry = new Gtk.PasswordEntry({ show_peek_icon: true, width_chars: 18 });
        const save = button('Save', () => change('store'));
        const remove = button('Remove', () => change('clear'));
        const line = new Gtk.Box({ spacing: 8 });
        for (const x of [entry, save, remove]) line.append(x);
        named(entry, k.label);
        const r = wrap(row(k.label, 'Looking in your keyring…', line));
        const state = (has) => {
            entry.visible = !has;
            save.visible = !has;
            remove.visible = has;
            r._subtitle.label = has ? `Your keyring keeps it. Workspace adds it to requests for ${k.host}.` : k.help ?? `It goes into your keyring. Workspace adds it to requests for ${k.host}.`;
        };
        const busy = (on) => { for (const x of [entry, save, remove]) x.sensitive = !on; if (!on) save.sensitive = entry.text.trim() !== ''; };
        async function change(action) {
            busy(true);
            const a = await keyring(action, w.id, key, k.host, entry.text);
            if (cancel.is_cancelled()) return;
            busy(false);
            if (!a.ok) { r._subtitle.label = `The keyring did not ${action === 'store' ? 'save' : 'remove'} it. ${a.message}`; return; }
            entry.text = '';
            state(action === 'store');
            // The host looks at the settings file, so writing it again refreshes the widget.
            attempt(() => store.touchSettings(w));
        }
        entry.connect('changed', () => { save.sensitive = entry.text.trim() !== ''; });
        entry.connect('activate', () => { if (save.sensitive) change('store'); });
        state(false);
        busy(false);
        r._subtitle.label = 'Looking in your keyring…';
        keyring('has', w.id, key, k.host).then((a) => { if (!cancel.is_cancelled()) state(a.ok); });
        Object.assign(r, { _entry: entry, _save: save, _remove: remove });
        return r;
    }

    function copyWidget(w) {
        let id = `${w.id.slice(0, 40)}-copy`;
        for (let n = 2; store.findWidget(id); n++) id = `${w.id.slice(0, 40)}-copy-${n}`;
        attempt(() => {
            store.copyWidget(w, id);
            showWidget(id);
        });
    }

    function deleteWidget(w) {
        ask(`Delete "${w.manifest?.name ?? w.id}"?`, 'Its folder goes to the trash. Its settings, keys and saved content are gone for good.', 'Delete', () => forget(w));
    }

    // Every key of the widget goes, also one that widget.json no longer names.
    async function forget(w) {
        const r = await keyring('forget', w.id, '', '');
        // Without its folder nobody could ask again for the keys that are left.
        if (!r.ok) {
            if (cancel.is_cancelled()) log(`workspace-settings: "${w.id}" was not deleted, its keys are still in the keyring`);
            else ctx.oops(`The keys of "${w.id}" are still in the keyring, so the widget was not deleted: ${r.message}`);
            return;
        }
        // The person said yes, so the folder goes also when the window is closed by now.
        if (cancel.is_cancelled()) {
            Gio.File.new_for_path(w.dir).trash(null);
            store.forget(w.id);
            return;
        }
        attempt(() => {
            Gio.File.new_for_path(w.dir).trash(null);
            store.forget(w.id);
            showList();
        });
    }

    function showWidget(id) {
        const w = store.findWidget(id);
        if (!w) { showList(); return; }
        const { manifest } = w;
        const { widget: scroller, box } = page(manifest?.name ?? id, manifest?.description ?? 'This widget has a mistake.');
        const inside = new Gtk.Box({ spacing: 6 });
        inside.append(new Gtk.Image({ icon_name: 'go-previous-symbolic' }));
        inside.append(new Gtk.Label({ label: 'Widgets' }));
        const back = new Gtk.Button({ child: inside, halign: Gtk.Align.START, css_classes: ['flat'] });
        back.connect('clicked', () => showList(id));
        box.prepend(back);
        const keys = new Gtk.EventControllerKey();
        keys.connect('key-pressed', (_c, key) => {
            if (key !== Gdk.KEY_Escape) return Gdk.EVENT_PROPAGATE;
            showList(id);
            return Gdk.EVENT_STOP;
        });
        scroller.add_controller(keys);
        const body = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
        box.append(body);
        const next = { widget: scroller, start: back, id, keys: new Map(), settings: null };

        if (!manifest) {
            body.append(group('What is wrong', w.problems.map((p) => wrap(row(`Line ${p.line} of widget.json`, p.message)))));
        } else {
            const on = switchRow('On the desktop', null, store.readPlace(id) !== null, (_on, sw) => place(w, sw));
            const error = wrap(row('The last refresh failed', ' ', button('Show the log', () => {
                const win = questionWindow(ctx.getWindow(), { title: `Log of ${manifest.name}`, width: 640, escape: () => win.destroy(), buttons: [['Close', null, () => win.destroy()]] });
                const text = new Gtk.Label({ label: store.readLog(id).trimEnd() || 'It has not written anything yet.', xalign: 0, yalign: 0, selectable: true, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR, css_classes: ['ts-mono'] });
                win._body.append(new Gtk.ScrolledWindow({ child: text, height_request: 320, hscrollbar_policy: Gtk.PolicyType.NEVER }));
                win.present();
            })));
            const card = group(null, [on, error]);
            body.append(card);
            next.onSwitch = on._switch;
            if (manifest.settings.length) {
                const g = group(`Settings`, []);
                next.settings = g;
                const fill = () => { clearCard(g._card); for (const r of settingRows(w, fill)) addRow(g._card, r); };
                fill();
                body.append(g);
            }
            const secrets = Object.entries(manifest.permissions.keys);
            if (secrets.length) {
                body.append(group(`Keys`, secrets.map(([key, k]) => { const r = keyRow(w, key, k); next.keys.set(key, r); return r; })));
            }
            const may = permissionSentences(manifest);
            const reach = group(`What it may reach`, may.length
                ? may.map((s) => { const [head, command] = s.split('\n'); return wrap(row(head, command ?? null)); })
                : [row('Nothing', 'It only sees its own settings and what it saved itself.')]);
            if (may.length) {
                const undo = button('Take back', () => attempt(() => { store.disallow(id); store.removePlace(id); }));
                const answer = wrap(row('You allowed this', 'If you take it back, the widget leaves the desktop and asks again next time.', undo));
                addRow(reach._card, answer);
                next.answer = answer;
                next.takeBack = undo;
            }
            // With commands, what they can do comes first, so a long one cannot hide it.
            if (Object.keys(manifest.permissions.commands).length > 0) {
                body.append(dim('Its code runs in a closed space, but the commands it lists run as you. They can read and change your files. Its code only opens or changes something after you click.'));
                body.append(reach);
            } else {
                body.append(reach);
                body.append(dim('A widget runs in a closed space. It cannot see your files, and it only opens or changes something after you click. This protects you from a bad widget, not from other programs you run.'));
            }
            next.sync = () => {
                const now = store.findWidget(id);
                if (!now) { showList(); return; }
                // An agent changed the files: the page has to show the new rules.
                if (JSON.stringify(now.manifest) !== JSON.stringify(manifest)) { showWidget(id); return; }
                const placed = store.readPlace(id) !== null;
                if (on._switch.active !== placed) on._switch.active = placed;
                const last = placed ? store.readLast(id)?.error : null;
                error.visible = Boolean(last);
                const line = error.get_prev_sibling();
                if (line) line.visible = error.visible;
                error._subtitle.label = last?.message ?? '';
                if (next.answer) {
                    const yes = store.isAllowed(w);
                    next.takeBack.visible = yes;
                    next.answer._title.label = yes ? 'You allowed this' : placed ? 'It waits for your answer' : 'You have not allowed this yet';
                    next.answer._subtitle.label = yes ? 'If you take it back, the widget leaves the desktop and asks again next time.'
                        : placed ? 'The question is on your screen. You can also open it with the button on the widget.' : 'Workspace asks you when you put it on the desktop.';
                }
            };
        }
        next.sync ??= () => {
            const now = store.findWidget(id);
            if (!now) showList();
            else if (now.manifest || JSON.stringify(now.problems) !== JSON.stringify(w.problems)) showWidget(id);
        };

        const file = wrap(row('Folder', home(w.dir), button('Open', () => openFolder(w.dir))));
        const files = group(`Files`, [file]);
        addRow(files._card, wrap(row(w.builtin ? 'Make it yours' : 'A second one', w.builtin
            ? 'A copy is yours to change. Your agent can work on it too.' : 'A copy has its own place, settings and content.', button('Make a copy', () => copyWidget(w)))));
        if (!w.builtin) addRow(files._card, wrap(row('Delete this widget', 'The folder goes to the trash.', button('Delete…', () => deleteWidget(w)))));
        body.append(files);
        next.sync();
        show(next);
    }

    showList();
    watch();
    widget.connect('map', () => view?.sync());
    // "settings widgets <id>" and the widget's own menu open its page.
    widget._openItem = (id) => { if (store.findWidget(id)) showWidget(id); };
    widget._view = () => view;
    widget._forget = (id) => forget(store.findWidget(id));
    return widget;
}

export default {
    id: 'widgets',
    lab: 'widgets',
    title: 'Widgets',
    icon: 'view-app-grid-symbolic',
    group: 'Display & shell',
    keywords: ['widget', 'desktop', 'card', 'weather', 'to-do', 'todo', 'links', 'pull requests', 'agent', 'prompt', 'api', 'key', 'token'],
    sections: [
        { title: 'Let your AI agent write one', keywords: ['prompt', 'agent', 'write a widget', 'custom widget', 'create'] },
    ],
    build: (ctx) => buildWidgets(ctx),
};
