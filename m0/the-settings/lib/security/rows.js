// Rows the Security pages share. Labels never read markup, so a file or device name
// is always shown as plain text.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Pango from 'gi://Pango';

import { group, row, dim } from '../widgets.js';
import { installCommand } from './distro.js';
import { explainError } from './units.js';

/** A titled card with one sentence on what it protects against. */
export function section(title, explanation) {
    const g = group(title, []);
    const text = dim(explanation);
    text.add_css_class('settings-row-subtitle');
    text.set_margin_start(4);
    g.insert_child_after(text, g.get_first_child());
    return g;
}

/** Text from a file, a device or a tool: control and direction characters show as a box. */
export const plain = (text) => `${text}`.replace(/[\p{C}\p{Zl}\p{Zp}]/gu, '□');

const small = (label) => {
    label.add_css_class('settings-row-subtitle');
    return label;
};

/**
 * Give a row an error line under its subtitle: row.say(text), '' hides it.
 * Returns the row, with its subtitle always present and settable with row.tell(text).
 */
export function talkingRow(title, subtitle, control = null) {
    const r = row(title, subtitle || ' ', control);
    const column = r._subtitle.get_parent();
    // A long path has no spaces to break at and would widen the page.
    r._subtitle.set_wrap_mode(Pango.WrapMode.WORD_CHAR);
    const problem = small(new Gtk.Label({ xalign: 0, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR, visible: false }));
    problem.add_css_class('settings-problem');
    column.append(problem);
    r._problem = problem;
    r.tell = (text) => {
        r._subtitle.set_label(text || '');
        r._subtitle.set_visible(!!text);
    };
    r.say = (text) => {
        problem.set_label(text || '');
        problem.set_visible(!!text);
    };
    r.tell(subtitle);
    return r;
}

/**
 * A switch that only ever shows what the system reports. A click starts `onWant(want)`
 * and the switch stays where it was until the page calls set() with the new state.
 * When `onWant` rejects, the row says why.
 */
export function liveSwitch(title, subtitle, onWant) {
    const sw = new Gtk.Switch({ sensitive: false });
    const r = talkingRow(title, subtitle, sw);
    let state = { on: false, usable: false, text: subtitle };
    let waiting = false;
    const show = () => {
        sw.set_active(state.on);
        sw.set_sensitive(state.usable && !waiting);
        r.tell(waiting ? 'Waiting for the system. It may ask for permission.' : state.text);
    };
    r.set = (next) => {
        state = { ...state, ...next };
        show();
    };
    sw.connect('notify::active', async () => {
        // Only a person makes the switch differ from the state. show() puts it back, and
        // GTK may report that change late, when a flag around it would already be off.
        const want = sw.get_active();
        if (waiting || want === state.on) return;
        waiting = true;
        r.say('');
        show();
        try { await onWant(want); } catch (e) { r.say(explainError(e)); }
        waiting = false;
        show();
    });
    r._switch = sw;
    return r;
}

/** A button that is off while its work runs and reports a failure in its row. */
export function workButton(label, r, work, { suggested = false, destructive = false } = {}) {
    const b = new Gtk.Button({ label, valign: Gtk.Align.CENTER });
    if (suggested) b.add_css_class('suggested-action');
    if (destructive) b.add_css_class('destructive-action');
    b.connect('clicked', async () => {
        b.set_sensitive(false);
        r().say('');
        try { await work(); } catch (e) { r().say(explainError(e)); }
        b.set_sensitive(true);
    });
    return b;
}

/** A row that explains a step only an administrator can do, with the command to copy. */
export function commandRow(title, explanation, command) {
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
    box.add_css_class('settings-row');
    const t = new Gtk.Label({ label: title, xalign: 0, wrap: true });
    box.append(t);
    const e = small(dim(explanation));
    box.append(e);
    if (command) {
        const line = new Gtk.Box({ spacing: 10 });
        line.add_css_class('settings-command');
        line.append(new Gtk.Label({
            label: command, xalign: 0, hexpand: true, wrap: true,
            wrap_mode: Pango.WrapMode.WORD_CHAR,
        }));
        const copy = new Gtk.Button({ label: 'Copy', valign: Gtk.Align.START });
        copy.connect('clicked', () => {
            copy.get_clipboard().set(command);
            copy.set_label('Copied');
        });
        line.append(copy);
        box.append(line);
    }
    box._title = t;
    box._command = command;
    return box;
}

/** The one row a page shows while a tool is not installed. */
export function missingTool(title, what, tool) {
    const command = installCommand(tool);
    return commandRow(title, command
        ? `${what} It is not installed. Run this in a terminal to install it:`
        : `${what} It is not installed. Install the package "${tool}" with your package manager.`, command);
}

/** A file: its path shortened in the middle, a second line, and buttons. */
export function fileRow(path, detail, buttons = []) {
    const name = plain(path);
    const controls = new Gtk.Box({ spacing: 6 });
    for (const b of buttons) controls.append(b);
    const r = talkingRow(name, detail, controls);
    r._title.set_wrap(false);
    r._title.set_ellipsize(Pango.EllipsizeMode.MIDDLE);
    r._title.set_tooltip_text(name);
    return r;
}

/** Ask before something that is hard to undo. Resolves true when the user agrees. */
export function confirm(win, message, detail, yesLabel) {
    const dialog = new Gtk.AlertDialog({ message, detail, modal: true });
    dialog.set_buttons(['Cancel', yesLabel]);
    dialog.set_cancel_button(0);
    dialog.set_default_button(0);
    return new Promise((resolve) => dialog.choose(win, null, (d, res) => {
        try { resolve(d.choose_finish(res) === 1); } catch (e) { resolve(false); }
    }));
}

/**
 * Runs `read` now and after every ask(), one at a time, and never after the window
 * closed. Several changes in a short time lead to one more read. `note` is the label
 * that says why the page is empty when the system could not be read.
 */
export function refresher(ctx, note, read) {
    let running = false;
    let again = false;
    let timer = 0;
    let closed = false;
    const run = async () => {
        if (running) {
            again = true;
            return;
        }
        running = true;
        do {
            again = false;
            try {
                await read(() => closed);
                if (!closed) note.set_visible(false);
            } catch (e) {
                if (closed) break;
                note.set_label(`The current state could not be read, so it may be out of date. ${explainError(e)}`);
                note.set_visible(true);
            }
        } while (again && !closed);
        running = false;
    };
    ctx.onTeardown(() => {
        closed = true;
        if (timer) GLib.source_remove(timer);
        timer = 0;
    });
    const ask = () => {
        if (timer || closed) return;
        timer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 100, () => {
            timer = 0;
            run();
            return GLib.SOURCE_REMOVE;
        });
    };
    return { run, ask };
}

/** Let the user pick one folder. Resolves its path, or null. */
export function pickFolder(win, title) {
    return new Promise((resolve) => new Gtk.FileDialog({ title }).select_folder(win, null, (d, res) => {
        try { resolve(d.select_folder_finish(res)?.get_path() ?? null); } catch (e) {
            if (!e.matches?.(Gtk.DialogError, Gtk.DialogError.DISMISSED)
                && !e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED)) logError(e, 'the-settings: folder dialog');
            resolve(null);
        }
    }));
}
