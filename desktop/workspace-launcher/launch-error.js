// "X did not start": the window behind the notification's button. It shows what the
// app printed, so nobody has to open a terminal to find out.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import system from 'system';
import { installUserTheme } from '../workspace-theme/theme.js';

const AGAIN = 10; // launchfail.rs

const CSS = `
window.launch-error { background: #26262b; color: #f2f2f5; }
.launch-error .launch-title { font-size: 1.22em; font-weight: 700; }
.launch-error .launch-how { opacity: 0.8; }
.launch-error .launch-output { background: alpha(currentColor, 0.07); color: inherit; border-radius: 12px; }
.launch-error .launch-output textview, .launch-error .launch-output text { background: none; color: inherit; font-size: 0.94em; }
`;

// GLib 2.80 moved this to GioUnix.
const UnixInputStream = (await import('gi://GioUnix').catch(() => null))?.default.InputStream ?? Gio.UnixInputStream;

function readText() {
    const stdin = new UnixInputStream({ fd: 0, close_fd: false });
    const out = Gio.MemoryOutputStream.new_resizable();
    out.splice(stdin, Gio.OutputStreamSpliceFlags.CLOSE_TARGET, null);
    return JSON.parse(new TextDecoder().decode(out.steal_as_bytes().toArray()));
}

const text = { name: 'The app', how: '', output: '', command: '', again: false, ...readText() };
let code = 0;
const app = new Gtk.Application({ application_id: 'org.workspacedesktop.LaunchError', flags: Gio.ApplicationFlags.NON_UNIQUE });

app.connect('activate', () => {
    const css = new Gtk.CssProvider();
    css.load_from_string(CSS);
    Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), css, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
    installUserTheme({ Gtk, Gdk, Gio, GLib });

    const title = `${text.name} did not start`;
    const win = new Gtk.ApplicationWindow({
        application: app, title, default_width: 620, css_classes: ['settings-dialog', 'launch-error'],
    });
    win.set_titlebar(new Gtk.Box({ visible: false }));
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
        box.append(scroll);
        // The end of the output is the part that matters.
        view.connect_after('map', () => GLib.idle_add(GLib.PRIORITY_LOW, () => {
            view.scroll_to_iter(view.buffer.get_end_iter(), 0, false, 0, 0);
            return GLib.SOURCE_REMOVE;
        }));
    } else {
        box.append(line('It printed nothing.', 'launch-how'));
    }

    const buttons = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
    const button = (label, clicked, style = null) => {
        const b = new Gtk.Button({ label });
        if (style) b.add_css_class(style);
        b.connect('clicked', () => clicked(b));
        buttons.append(b);
        return b;
    };
    button('Copy', (b) => {
        const all = [title, text.how, text.command && `Command: ${text.command}`, text.output].filter(Boolean).join('\n');
        win.get_clipboard().set(all);
        b.label = 'Copied';
    }).set_size_request(84, -1);
    if (text.again) button('Try again', () => { code = AGAIN; win.close(); });
    const close = button('Close', () => win.close(), 'suggested-action');
    box.append(buttons);
    win.set_child(new Gtk.WindowHandle({ child: box }));

    const keys = new Gtk.EventControllerKey({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
    keys.connect('key-pressed', (_c, key) => {
        if (key !== Gdk.KEY_Escape) return false;
        win.close();
        return true;
    });
    win.add_controller(keys);
    win.present();
    close.grab_focus();
});

app.run([]);
system.exit(code);
