// Run with workspace-settings/tests/private-buses.py --broadway gjs -m
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import { TOOLS } from '../../workspace-assistant/registry.js';
import { showLaunchError } from '../launch-dialog.js';

function check(value, why) { if (!value) throw Error(why); }
check(GLib.getenv('WORKSPACE_TEST_ROOT') && GLib.getenv('GDK_BACKEND') === 'broadway', 'needs a private test display');

// The notification makes a cheap decision from the config. The dialog checks installation.
const dir = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
const core = new TextDecoder().decode(GLib.file_get_contents(dir + '/../../workspace-core/src/launchfail.rs')[1]);
const canAsk = core.match(/fn can_ask\([^]*?\n\}/)[0];
const ids = [...canAsk.matchAll(/"([\w-]+)"/g)].map(m => m[1]).filter(id => !['localOnly', 'default'].includes(id));
const coding = TOOLS.filter(tool => tool.kind === 'cli' || tool.id === 't3-code').map(tool => tool.id);
check(ids.sort().join() === coding.sort().join(), 'the notification and registry agree about coding assistants');

Gtk.init();
const app = new Gtk.Application({ application_id: 'org.workspacedesktop.TestLaunch', flags: Gio.ApplicationFlags.NON_UNIQUE });
app.register(null);
const tick = () => new Promise(resolve => GLib.idle_add(GLib.PRIORITY_LOW, () => { resolve(); return GLib.SOURCE_REMOVE; }));
function find(w, match) {
    if (!w.get_visible() || !w.get_child_visible()) return null;
    if (match(w)) return w;
    for (let child = w.get_first_child(); child; child = child.get_next_sibling()) {
        const found = find(child, match);
        if (found) return found;
    }
    return null;
}
const button = (win, name) => find(win, w => w instanceof Gtk.Button && w.label === name);
const says = (win, text) => find(win, w => w instanceof Gtk.Label && w.label.includes(text));
function escape(win) {
    const list = win.observe_controllers();
    for (let i = 0; i < list.get_n_items(); i++) {
        const c = list.get_item(i);
        if (c instanceof Gtk.EventControllerKey && c.propagation_phase === Gtk.PropagationPhase.CAPTURE
            && c.emit('key-pressed', Gdk.KEY_Escape, 9, 0)) return;
    }
    throw Error('Escape did not reach the window');
}

let attempts = 0, retries = 0, finish, request;
const tools = {
    helper: async () => ({ id: 'test', name: 'Test' }),
    openDraft: (_, prompt, _copy, cancel) => {
        attempts++;
        request = { prompt, cancel };
        return new Promise(resolve => { finish = resolve; });
    },
};
const text = { name: 'Draw', how: 'Could not open Draw.', again: false, code: 127,
    output: 'private log\nerror while loading shared libraries: liba.so.6: missing', command: 'draw --private' };
const show = (props, help = tools) => showLaunchError(app, { ...text, ...props }, () => retries++, help);
let win = show({ ask: true });
await tick();
const editor = find(win, w => w instanceof Gtk.TextView);
check(editor?.editable && editor.buffer.text.includes('liba.so.6') && !editor.buffer.text.includes('private'), 'review a limited draft');
check(says(win, 'clipboard') && !attempts && button(win, 'Close'), 'opening the draft performs no handoff');
editor.buffer.text = 'My question';
const open = button(win, 'Copy and open');
open.emit('clicked');
escape(win);
check(attempts === 1 && request.prompt === 'My question' && !request.cancel.is_cancelled() && !open.sensitive
    && win.get_visible() && !button(win, 'Copy'), 'Escape keeps a pending draft open');
finish({ ok: false, error: 'Could not copy.' });
await tick();
check(says(win, 'Could not copy.') && open.sensitive && editor.editable, 'can retry after an error');
escape(win);
check(!button(win, 'Try again') && button(win, 'Ask Test…'), 'refused files have no retry action');
button(win, 'Ask Test…').emit('clicked');
check(editor.buffer.text === 'My question', 'Back keeps the edits');
open.emit('clicked');
button(win, 'Close').emit('clicked');
check(request.cancel.is_cancelled(), 'closing the draft cancels the request');
finish({ ok: true, text: 'Late answer' });
await tick();
win = show({ ask: true, again: true }, { helper: async () => null });
await tick();
check(says(win, 'unavailable') && !button(win, 'Ask my assistant…') && !retries, 'a removed assistant falls back to details');
button(win, 'Try again').emit('clicked');
check(retries === 1, 'retry requires a click');
win = show({ ask: false });
await tick();
check(button(win, 'Ask Test…') && !button(win, 'Copy and open') && attempts === 2, 'details stay on the first page');
button(win, 'Ask Test…').emit('clicked');
button(win, 'Copy and open').emit('clicked');
win.destroy();
check(request.cancel.is_cancelled(), 'destroying the window cancels a late result too');
finish({ ok: false, error: 'Cancelled' });
await tick();

const copied = { ok: true, text: 'Paste the question into Test.' };
const working = {
    ...tools,
    openDraft: async (_, prompt, copy) => { copy(prompt); return copied; },
};
win = show({ ask: true, again: true }, working);
await tick();
const clipboard = win.get_clipboard();
const draft = find(win, w => w instanceof Gtk.TextView);
const copyDraft = button(win, 'Copy and open');
const paste = () => says(win, copied.text);
copyDraft.emit('clicked');
await tick();
check(paste() && clipboard.is_local(), 'only the copied question gets a paste instruction');
draft.buffer.text = 'Another question';
check(!paste(), 'editing removes the old paste instruction');
copyDraft.emit('clicked');
await tick();
check(paste(), 'can copy the new question');
clipboard.set('Something else');
check(!paste(), 'a different selection clears the paste instruction');
copyDraft.emit('clicked');
await tick();
button(win, 'Back').emit('clicked');
button(win, 'Copy').emit('clicked');
button(win, 'Ask Test…').emit('clicked');
check(!paste() && draft.buffer.text === 'Another question', 'the log is never described as the question');
copyDraft.emit('clicked');
await tick();
escape(win);
button(win, 'Try again').emit('clicked');
check(retries === 2, 'retry can exit after the question was copied');

win = show({ ask: true }, {
    ...tools,
    openDraft: async (_, prompt, copy) => { copy(prompt); clipboard.set('Changed during launch'); return copied; },
});
await tick();
button(win, 'Copy and open').emit('clicked');
await tick();
check(!paste() && says(win, 'clipboard changed'), 'a late success cannot restore a stale paste instruction');
win.close();

// The copied log stays on the clipboard when the window closes, until something else is copied.
let holds = 0;
app.hold = () => { holds++; };
app.release = () => { holds--; };
win = show({ ask: false });
await tick();
button(win, 'Copy').emit('clicked');
check(button(win, 'Copied') && holds === 1, 'the log keeps the app alive');
button(win, 'Copied').emit('clicked');
check(holds === 1, 'copying twice holds once');
win.close();
await tick();
check(holds === 1 && clipboard.is_local(), 'closing keeps the log');
clipboard.set('Something else');
check(holds === 0, 'the next copy lets it go');
print('Launch dialog navigation, clipboard changes, retry, draft review, cancellation and assistant list passed.');
