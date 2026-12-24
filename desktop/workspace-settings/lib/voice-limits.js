// The apps and sites that Voice never sees. Core holds them back. This page
// shows its list, adds to it, and asks Core to open an entry that ships with
// Workspace.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import { activeConfig, clearCard, addRow, buttonRow, group, mutateConfig, row } from './widgets.js';

const CORE = ['org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1'];
const MOST = 200;

export function shipped() {
    const file = Gio.File.new_for_uri(import.meta.url).get_parent().get_child('voice-limits.json');
    return JSON.parse(new TextDecoder().decode(file.load_contents(null)[1]));
}

// "https://www.shop.example/cart" is "shop.example". Null if nothing is left.
export function cleanEntry(text) {
    const name = text.trim().toLowerCase()
        .replace(/^[a-z][a-z0-9+.-]*:\/\//, '')
        .replace(/[/?#].*$/, '')
        .replace(/^[^@]*@/, '')
        .replace(/:\d+$/, '')
        .replace(/^www\./, '');
    return name.length > 1 && new TextEncoder().encode(name).length <= 128 ? name : null;
}

function ownEntries(config = activeConfig()) {
    const list = config?.agent?.live?.never;
    return Array.isArray(list) ? list.filter(e => typeof e === 'string') : [];
}

function saveOwn(change) {
    return mutateConfig(doc => {
        const live = { ...doc.agent?.live };
        live.never = change(ownEntries(doc));
        doc.agent = { ...doc.agent, live };
    });
}

function ask(method, args, reply, cancel, done) {
    // The user may think about the question for as long as they like.
    Gio.DBus.session.call(...CORE, method, args, new GLib.VariantType(reply),
        Gio.DBusCallFlags.NO_AUTO_START, GLib.MAXINT32, cancel, (bus, result) => {
            try { done(bus.call_finish(result).deepUnpack()[0], null); }
            catch (e) { if (!cancel.is_cancelled()) done(null, e); }
        });
}

const shownName = entry => entry.startsWith('*') ? `ends in ${entry.slice(1)}` : entry;

export function limitsGroup(ctx, cancel) {
    const list = shipped();
    const box = group('Closed to Voice', [],
        'Voice never sees or uses these apps and sites. They are also left out of the pictures it gets. ' +
        'In each task Workspace asks once for every terminal window, because Voice would see everything it shows, ' +
        'also what programs printed earlier. It asks again when the title names a program for passwords or mail, ' +
        'and when a text editor shows a file such as .env or a key.');
    let open = null;
    let waiting = false;

    const field = new Gtk.Entry({ placeholder_text: 'shop.example', width_chars: 18, max_length: 256 });
    const add = new Gtk.Button({ label: 'Add', sensitive: false });
    const controls = new Gtk.Box({ spacing: 6 });
    controls.append(field);
    controls.append(add);
    const adding = row('Add an app or a site', 'A site includes everything below it.', controls);
    field.connect('changed', () => add.set_sensitive(!!cleanEntry(field.text)));
    function commit() {
        const name = cleanEntry(field.text);
        if (!name) return;
        const full = ownEntries().length >= MOST;
        if (full || !saveOwn(own => own.includes(name) ? own : [...own, name]))
            return ctx.oops(full ? `The list holds ${MOST} entries. Remove one first.` : 'Could not save the list.');
        field.text = '';
        refresh();
    }
    field.connect('activate', commit);
    add.connect('clicked', commit);

    function change(entry, allow) {
        waiting = true;
        refresh();
        ask('AllowVoice', new GLib.Variant('(sb)', [entry, allow]), '(b)', cancel, (_done, error) => {
            waiting = false;
            if (error) ctx.oops('Workspace could not change this entry.');
            load();
        });
    }

    const groups = list.never.map(g => {
        const chips = new Gtk.FlowBox({
            selection_mode: Gtk.SelectionMode.NONE, column_spacing: 6, row_spacing: 6,
            max_children_per_line: 12, margin_top: 8,
        });
        const buttons = [...new Set([...g.apps, ...g.sites])].map(entry => {
            const button = new Gtk.Button({ label: shownName(entry) });
            button.connect('clicked', () => change(entry, !open.includes(entry)));
            chips.append(button);
            return [entry, button];
        });
        const head = row(g.name, ' ');
        head.remove_css_class('settings-row');
        head.margin_start = 6;
        const expander = new Gtk.Expander({ label_widget: head, child: chips });
        expander.add_css_class('settings-row');
        return { ...g, head, buttons, expander };
    });
    const asks = list.ask.map(g => row(g.name, 'Voice asks first. It can then read there, but never sends anything.'));

    function refresh() {
        clearCard(box._card);
        addRow(box._card, adding);
        for (const entry of ownEntries()) {
            addRow(box._card, buttonRow(entry, 'Added by you', 'Remove', () => {
                if (!saveOwn(own => own.filter(e => e !== entry))) ctx.oops('Could not save the list.');
                refresh();
            }));
        }
        for (const g of groups) {
            const opened = g.buttons.filter(([entry]) => open?.includes(entry));
            g.head._subtitle.label = g.fixed ? 'Always closed.'
                : opened.length ? `You opened ${opened.map(([entry]) => shownName(entry)).join(', ')}.`
                    : open ? 'Click an entry to open it to Voice. Workspace asks you first.' : 'Closed.';
            for (const [entry, button] of g.buttons) {
                button.sensitive = !g.fixed && !!open && !waiting;
                const on = !!open?.includes(entry);
                button.label = on ? `${shownName(entry)}, open` : shownName(entry);
                if (on) button.add_css_class('suggested-action');
                else button.remove_css_class('suggested-action');
            }
            addRow(box._card, g.expander);
        }
        for (const r of asks) addRow(box._card, r);
    }

    function load() {
        ask('VoiceAllowed', null, '(as)', cancel, (found, error) => {
            open = error ? null : found;
            refresh();
        });
        refresh();
    }
    box.connect('map', load);
    refresh();
    return box;
}
