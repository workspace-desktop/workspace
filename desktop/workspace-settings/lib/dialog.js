// The small windows Settings opens to ask something. They have no title bar: the
// question is the title. GTK's own alert looks like no other part of Workspace and
// takes nothing from the user's theme.

import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';

/**
 * A window with a question, a text under it and a row of buttons.
 * `buttons` is a list of [label, style class or null, clicked]. `escape` runs when
 * the user presses Escape or closes the window, and takes the window away. Returns the
 * window, not shown yet, with the parts as `_text` (the label) and `_body` (add more
 * below the text).
 */
export function questionWindow(parent, { title, text = '', buttons, escape, width = 400 }) {
    const win = new Gtk.Window({
        css_classes: ['workspace-settings', 'settings-dialog', 'settings-question'],
        accessible_role: Gtk.AccessibleRole.ALERT_DIALOG,
        title, transient_for: parent, modal: parent !== null, destroy_with_parent: true,
        resizable: false, default_width: width,
    });
    // An empty title bar keeps the shadow and the round corners of a decorated window.
    win.set_titlebar(new Gtk.Box({ visible: false }));

    // A word longer than the line breaks too, so no text can push the window off the screen.
    const heading = new Gtk.Label({ label: title, xalign: 0, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR, max_width_chars: 36 });
    heading.add_css_class('settings-question-title');
    win._text = new Gtk.Label({ label: text, xalign: 0, yalign: 0, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR, max_width_chars: 46, visible: text !== '' });
    win._text.add_css_class('settings-question-text');
    win._body = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
    win._body.append(heading);
    // A long text scrolls, so the buttons stay on the screen.
    win._body.append(new Gtk.ScrolledWindow({ child: win._text, hscrollbar_policy: Gtk.PolicyType.NEVER, propagate_natural_height: true, max_content_height: 460, overlay_scrolling: false, visible: text !== '' }));

    // Long labels go below each other, the main one on top.
    const stacked = buttons.reduce((n, [label]) => n + label.length, 0) > 40;
    const line = new Gtk.Box({
        orientation: stacked ? Gtk.Orientation.VERTICAL : Gtk.Orientation.HORIZONTAL,
        spacing: 8, halign: stacked ? Gtk.Align.FILL : Gtk.Align.END,
    });
    win._buttons = buttons.map(([label, style, clicked]) => {
        const b = new Gtk.Button({ label });
        if (style) b.add_css_class(style);
        b.connect('clicked', clicked);
        if (stacked) line.prepend(b);
        else line.append(b);
        return b;
    });

    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 20 });
    box.append(win._body);
    box.append(line);
    // Grab the window anywhere to see what is behind it.
    win.set_child(new Gtk.WindowHandle({ child: box }));

    const keys = new Gtk.EventControllerKey({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
    keys.connect('key-pressed', (_c, key) => {
        if (key !== Gdk.KEY_Escape) return false;
        escape();
        return true;
    });
    win.add_controller(keys);
    win.connect('close-request', () => {
        escape();
        return true; // `escape` closes it, maybe only once its call has landed
    });
    return win;
}

/**
 * Gtk.AlertDialog's calls, in the window above. The main button takes the accent,
 * unless the default is to cancel: then no button invites a click.
 */
export class AskDialog {
    constructor({ message, detail = '', buttons = ['Close'], cancel_button = -1, default_button = -1, destructive_button = -1 }) {
        Object.assign(this, { message, detail, buttons, cancel_button, default_button, destructive_button });
    }

    /** Ask. `done(this, result)` runs once, when the window is gone. */
    choose(parent, cancellable, done) {
        let open = true;
        let stop = 0;
        const answer = (result) => {
            if (!open) return;
            open = false;
            // Disconnecting waits for a handler that runs, and this may be it.
            if (stop && !cancellable.is_cancelled()) cancellable.disconnect(stop);
            win.destroy();
            done?.(this, result);
        };
        const main = this.buttons.length === 1 ? 0 : this.default_button;
        const win = questionWindow(parent ?? null, {
            title: this.message, text: this.detail,
            buttons: this.buttons.map((label, i) => [label,
                i === this.destructive_button ? 'destructive-action' : i === main && (i !== this.cancel_button || this.buttons.length === 1) ? 'suggested-action' : null,
                () => answer({ index: i })]),
            escape: () => answer(this.cancel_button < 0 ? { dismissed: true } : { index: this.cancel_button }),
        });
        if (cancellable?.is_cancelled()) {
            answer({ dismissed: true });
            return;
        }
        stop = cancellable?.connect(() => {
            // Never close it inside the cancel call.
            GLib.idle_add(GLib.PRIORITY_DEFAULT, () => {
                answer({ dismissed: true });
                return GLib.SOURCE_REMOVE;
            });
        }) ?? 0;
        win.present();
        win._buttons[main < 0 ? 0 : main].grab_focus();
    }

    /** The button's place in `buttons`. Throws when the question was dismissed. */
    choose_finish(result) {
        if (result.dismissed) throw new GLib.Error(Gio.io_error_quark(), Gio.IOErrorEnum.CANCELLED, 'Dismissed');
        return result.index;
    }

    /** Tell something that needs no answer. */
    show(parent) {
        this.choose(parent, null, null);
    }
}

/** Open an AskDialog and resolve to the chosen button index, or -1 if dismissed. */
export function chooseDialog(parent, options, cancellable = null) {
    return new Promise((resolve) => {
        new AskDialog(options).choose(parent, cancellable, (d, res) => {
            try { resolve(d.choose_finish(res)); } catch { resolve(-1); }
        });
    });
}

/** Open a two-button confirmation dialog and resolve true only when `action` is chosen. */
export function confirmDialog(parent, {
    message, detail = '', action, cancel = 'Cancel', defaultAction = false, destructive = false, cancellable = null,
}) {
    return chooseDialog(parent, {
        message, detail,
        buttons: [cancel, action],
        cancel_button: 0,
        default_button: defaultAction ? 1 : 0,
        destructive_button: destructive ? 1 : -1,
    }, cancellable).then((picked) => picked === 1);
}
