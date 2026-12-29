import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import { installUserTheme } from '../workspace-theme/theme.js';
import * as troubleshoot from '../workspace-assistant/troubleshoot.js';
import { launchQuestion } from './launch-help.js';

const CSS = `
window.launch-error { background: #26262b; color: #f2f2f5; }
.launch-error .launch-title { font-size: 1.22em; font-weight: 700; }
.launch-error .launch-how { opacity: 0.8; }
.launch-error .launch-output { background: alpha(currentColor, 0.07); color: inherit; border-radius: 12px; }
.launch-error .launch-output textview, .launch-error .launch-output text { background: none; color: inherit; font-size: 0.94em; }
`;

// On Wayland the app that copied a text serves it to the next app. Closing the
// last window would otherwise drop it before the user can paste.
function copyAndKeep(app, clipboard, text) {
    const content = Gdk.ContentProvider.new_for_value(text);
    if (!clipboard.set_content(content) || clipboard.get_content() !== content) return null;
    app.hold();
    let id = clipboard.connect('changed', () => {
        if (clipboard.get_content() !== content) release();
    });
    function release() {
        if (!id) return;
        clipboard.disconnect(id);
        id = 0;
        app.release();
    }
    return { content, release };
}

export function showLaunchError(app, text, retry, { helper, openDraft } = troubleshoot) {
    const css = new Gtk.CssProvider();
    css.load_from_string(CSS);
    Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    installUserTheme({ Gtk, Gdk, Gio, GLib });

    const title = `${text.name} did not start`;
    const cancel = new Gio.Cancellable();
    const win = new Gtk.ApplicationWindow({
        application: app, title, default_width: 620, css_classes: ['settings-dialog', 'launch-error'],
    });
    win.set_titlebar(new Gtk.Box({ visible: false }));
    win.connect('close-request', () => { cancel.cancel(); return false; });
    win.connect('unrealize', () => cancel.cancel());
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL, spacing: 14,
        margin_top: 24, margin_bottom: 20, margin_start: 24, margin_end: 24,
    });
    const line = (label, name) => new Gtk.Label({
        label, xalign: 0, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR, max_width_chars: 60, css_classes: [name],
    });
    const head = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 4 });
    head.append(line(title, 'launch-title'));
    head.append(line(text.how, 'launch-how'));
    box.append(head);
    const stack = new Gtk.Stack({ hhomogeneous: false, vhomogeneous: false });
    const details = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
    stack.add_child(details);
    box.append(stack);

    if (text.output) {
        const view = new Gtk.TextView({
            editable: false, cursor_visible: false, monospace: true, wrap_mode: Gtk.WrapMode.WORD_CHAR,
            top_margin: 12, bottom_margin: 12, left_margin: 14, right_margin: 14,
        });
        view.buffer.text = text.output;
        view.update_property([Gtk.AccessibleProperty.LABEL], ['What the app printed']);
        const scroll = new Gtk.ScrolledWindow({
            child: view, vexpand: true, css_classes: ['launch-output'], overflow: Gtk.Overflow.HIDDEN,
            propagate_natural_height: true, min_content_height: 90, max_content_height: 320,
        });
        details.append(scroll);
        // The end of the output is the part that matters.
        let scrollId = 0;
        const firstMap = view.connect_after('map', () => {
            scrollId = GLib.idle_add(GLib.PRIORITY_LOW, () => {
                scrollId = 0;
                if (view.get_mapped()) {
                    view.disconnect(firstMap);
                    view.scroll_to_iter(view.buffer.get_end_iter(), 0, false, 0, 0);
                }
                return GLib.SOURCE_REMOVE;
            });
        });
        view.connect('unmap', () => {
            if (scrollId) GLib.source_remove(scrollId);
            scrollId = 0;
        });
    } else {
        details.append(line('It printed nothing.', 'launch-how'));
    }

    const buttons = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
    const button = (label, clicked, style = null, row = buttons) => {
        const b = new Gtk.Button({ label });
        if (style) b.add_css_class(style);
        b.connect('clicked', () => clicked(b));
        row.append(b);
        return b;
    };
    const clipboard = win.get_clipboard();
    let kept = null;
    let resetDraft = null;
    const copy = button('Copy', (b) => {
        const all = [title, text.how, text.command && `Command: ${text.command}`, text.output].filter(Boolean).join('\n');
        const next = copyAndKeep(app, clipboard, all);
        if (!next) return;
        kept?.release();
        kept = next;
        b.label = 'Copied';
    });
    copy.set_size_request(84, -1);
    const changed = clipboard.connect('changed', () => {
        copy.label = 'Copy';
        resetDraft?.();
    });
    win.connect('unrealize', () => clipboard.disconnect(changed));
    const ask = button('Ask my assistant…', () => showDraft());
    ask.visible = false;
    // The Core waits for this process to exit before it retries the launch.
    if (text.again) button('Try again', () => { kept?.release(); retry(); win.close(); });
    const close = button('Close', () => win.close(), 'suggested-action');
    const notice = line('Looking for your assistant…', 'launch-how');
    notice.visible = !!text.ask;
    details.append(notice);
    details.append(buttons);
    win.set_child(new Gtk.WindowHandle({ child: box }));

    let agent = null;
    let draft = null;
    let pending = false;
    const back = () => {
        if (pending) return;
        resetDraft?.();
        stack.set_visible_child(details);
        ask.grab_focus();
    };
    function showDraft() {
        if (!agent) return;
        if (!draft) {
            draft = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
            stack.add_child(draft);
            draft.append(line(`Review the question for ${agent.name}. It leaves out the command line and full log.`, 'launch-how'));
            const edit = new Gtk.TextView({
                wrap_mode: Gtk.WrapMode.WORD_CHAR, top_margin: 12, bottom_margin: 12, left_margin: 14, right_margin: 14,
            });
            edit.buffer.text = launchQuestion({ ...text, name: text.full_name ?? text.name });
            edit.update_property([Gtk.AccessibleProperty.LABEL], ['Question for your assistant']);
            draft.append(new Gtk.ScrolledWindow({
                child: edit, vexpand: true, min_content_height: 150, max_content_height: 260,
                propagate_natural_height: true, css_classes: ['launch-output'], overflow: Gtk.Overflow.HIDDEN,
            }));
            const hint = 'Copy and open replaces your clipboard with this question.';
            const status = line(hint, 'launch-how');
            resetDraft = () => { status.label = hint; };
            edit.buffer.connect('changed', resetDraft);
            draft.append(status);
            const actions = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
            draft.append(actions);
            const previous = button('Back', back, null, actions);
            button('Close', () => win.close(), null, actions);
            const open = button('Copy and open', async () => {
                if (pending) return;
                pending = true;
                edit.editable = previous.sensitive = open.sensitive = false;
                resetDraft();
                try {
                    let question = null;
                    const result = await openDraft(agent, edit.buffer.text, prompt => {
                        const next = copyAndKeep(app, clipboard, prompt);
                        if (!next) throw Error('Could not copy the question.');
                        kept?.release();
                        kept = next;
                        question = next.content;
                    }, cancel);
                    if (cancel.is_cancelled()) return;
                    if (!result.ok) status.label = result.error;
                    else if (question && clipboard.get_content() === question) status.label = result.text;
                    else status.label = 'The clipboard changed. Copy the question again.';
                } catch {
                    if (!cancel.is_cancelled()) status.label = 'Could not open your assistant.';
                } finally {
                    pending = false;
                    if (!cancel.is_cancelled()) edit.editable = previous.sensitive = open.sensitive = true;
                }
            }, 'suggested-action', actions);
            draft._edit = edit;
        }
        stack.set_visible_child(draft);
        draft._edit.grab_focus();
    }

    const keys = new Gtk.EventControllerKey({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
    keys.connect('key-pressed', (_c, key) => {
        if (key !== Gdk.KEY_Escape) return false;
        if (draft && stack.get_visible_child() === draft) back();
        else win.close();
        return true;
    });
    win.add_controller(keys);
    win.present();
    close.grab_focus();
    helper().catch(() => null).then(found => {
        if (cancel.is_cancelled()) return;
        agent = found;
        if (!agent) {
            notice.label = 'Your coding assistant is unavailable. Check AI assistants in Settings.';
            return;
        }
        notice.visible = false;
        ask.label = `Ask ${agent.name}…`;
        ask.visible = true;
        if (text.ask) showDraft();
    });
    return win;
}
