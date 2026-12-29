// The window: start, checks, questions, result. It uses the rows and the style sheet of
// Settings, so every theme that reaches Settings reaches it too.

import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import Pango from 'gi://Pango';
import System from 'system';

import { clamp, copyText, dim, group, openLink, buttonRow, row, segmentedControl } from '../../../workspace-settings/lib/widgets.js';
import { installUserTheme } from '../../../workspace-theme/theme.js';
import { CHECKS, STATES, system } from './checks.js';
import { ROOT, io, playSound, runAll, stopAll } from './io.js';
import { ANSWERS, NOTE_MAX, buildReport, questionsFor, reportText } from './report.js';
import { sendReport } from './send.js';

const ISSUES = 'https://github.com/workspace-desktop/workspace/issues/new';
const COUNTED = { works: 'fine', problem: 'with a problem', missing: 'not there', untested: 'not tested' };
const VERTICAL = Gtk.Orientation.VERTICAL;

const button = (label, clicked, style = null) => {
    const b = new Gtk.Button({ label, hexpand: true });
    if (style) b.add_css_class(style);
    b.connect('clicked', clicked);
    return b;
};

/** One page: a title, content that scrolls, and the buttons that stay below it. */
function page(title, children, footer) {
    const box = new Gtk.Box({ orientation: VERTICAL, spacing: 12, margin_top: 20, margin_bottom: 20, margin_start: 16, margin_end: 16, hexpand: true });
    const heading = new Gtk.Label({ label: title, xalign: 0, wrap: true, css_classes: ['settings-page-title'] });
    box.append(heading);
    for (const c of children) box.append(c);
    const below = new Gtk.Box({ orientation: VERTICAL, spacing: 10, margin_top: 12, margin_bottom: 16, margin_start: 16, margin_end: 16, hexpand: true });
    for (const c of footer) below.append(c);
    const widget = new Gtk.Box({ orientation: VERTICAL });
    widget.append(new Gtk.ScrolledWindow({ child: clamp(box, 680), vexpand: true, hscrollbar_policy: Gtk.PolicyType.NEVER }));
    widget.append(clamp(below, 680));
    return { widget, box, heading };
}

/** `services` replaces the checks, the sound and the network in the tests. */
export function checkWindow(app, services = {}) {
    const { all, play, send, facts, open } = {
        all: runAll, play: playSound, send: sendReport, facts: () => system(io), open: openLink, ...services,
    };
    const win = new Gtk.ApplicationWindow({ application: app, title: 'Hardware check', default_width: 520, default_height: 720 });
    win.add_css_class('workspace-settings');
    win.add_css_class('workspace-check');
    win.set_titlebar(new Gtk.HeaderBar());
    const stack = new Gtk.Stack({ transition_type: Gtk.StackTransitionType.CROSSFADE });
    win.set_child(stack);
    const show = (name, { widget }) => {
        stack.add_named(widget, name);
        stack.set_visible_child_name(name);
    };

    // The old page still takes clicks while it fades out.
    const step = (label, next) => {
        const pressed = button(label, () => { pressed.set_sensitive(false); next(); }, 'suggested-action');
        return pressed;
    };

    const answers = {};
    let results = null;

    async function check() {
        const rows = new Map(CHECKS.map((c) => {
            const badge = new Gtk.Label({ css_classes: ['check-state'], visible: false });
            const r = row(c.title, 'Waiting', badge);
            r._badge = badge;
            return [c.id, r];
        }));
        // It moves with every picture the screen shows, which is what "Drawing speed" measures.
        const bar = new Gtk.ProgressBar({ pulse_step: 0.01 });
        const tick = bar.add_tick_callback(() => { bar.pulse(); return GLib.SOURCE_CONTINUE; });
        const next = step('Next', ask);
        next.set_sensitive(false);
        const p = page('Checking this computer', [group(null, [...rows.values()])], [bar, next]);
        show('checks', p);
        rows.get(CHECKS[0].id)._subtitle.set_label('Checking');
        results = await all((c, result) => {
            const r = rows.get(c.id);
            r._subtitle.set_label(result.detail);
            r._badge.set_label(STATES[result.state]);
            r._badge.add_css_class(`check-${result.state}`);
            r._badge.set_visible(true);
            rows.get(CHECKS[CHECKS.indexOf(c) + 1]?.id)?._subtitle.set_label('Checking');
        }, true);
        if (!results) return; // The window closed.
        bar.remove_tick_callback(tick);
        bar.set_visible(false);
        p.heading.set_label('The checks are done');
        next.set_sensitive(true);
    }

    function ask() {
        const rows = questionsFor(results).map((q) => {
            answers[q.id] = 'not tried';
            const r = row(q.title, q.hint);
            r.set_orientation(VERTICAL);
            if (q.id === 'sound') {
                const b = button('Play a sound', async () => {
                    b.set_sensitive(false);
                    r._subtitle.set_label(await play() ? q.hint : 'The sound could not be played.');
                    b.set_sensitive(true);
                });
                r.append(b);
            }
            const choice = segmentedControl([['Works', 'works'], ['Problem', 'problem'], ['Not tried', 'not tried']]
                .map(([label, value]) => ({ label, value })), { labelWidget: r._title, onSelect: (value) => { answers[q.id] = value; } });
            r.append(choice.widget);
            return r;
        });
        show('questions', page('What only you can tell', [
            dim('Try what you like and leave the rest. The window can stay open meanwhile.'), group(null, rows),
        ], [step('Next', finish)]));
    }

    function finish() {
        const top = facts();
        const note = new Gtk.TextView({ wrap_mode: Gtk.WrapMode.WORD_CHAR, accepts_tab: false, css_classes: ['check-note'] });
        note.update_property([Gtk.AccessibleProperty.LABEL], ['Note']);
        const report = new Gtk.Label({ xalign: 0, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR, selectable: true });
        const frame = new Gtk.Box({ css_classes: ['settings-card', 'check-report'], visible: false });
        frame.append(report);
        const left = dim('');
        const text = () => reportText(buildReport({ facts: top, results, answers, note: note.buffer.text }));
        const update = () => {
            const length = [...note.buffer.text].length;
            left.set_label(length > NOTE_MAX ? `The report takes only the first ${NOTE_MAX} characters.` : `${length} of ${NOTE_MAX} characters`);
            if (frame.visible) report.set_label(text());
        };
        note.buffer.connect('changed', update);
        const toggle = button('Show the report', () => {
            frame.set_visible(!frame.visible);
            toggle.set_label(frame.visible ? 'Hide the report' : 'Show the report');
            update();
        });

        const status = new Gtk.Label({ xalign: 0, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR, visible: false });
        const say = (words) => { status.set_label(words); status.set_visible(true); };
        const copy = () => copyText(text(), win);
        const sendButton = button('Send', async () => {
            sendButton.set_sensitive(false);
            // The report on the screen stays the one that was sent.
            note.set_editable(false);
            say('Sending');
            const answer = await send(text());
            if (answer === 'sent') return say('Sent. Thank you.');
            note.set_editable(true);
            sendButton.set_sensitive(true);
            return say(answer === 'closed' ? 'Reports are not open yet. Copy the report or save it instead.'
                : 'The report could not be sent. Try again, or copy or save it.');
        }, 'suggested-action');
        const buttons = new Gtk.Box({ spacing: 8, homogeneous: true });
        for (const b of [sendButton,
            button('Copy', () => say(copy() ? 'Copied.' : 'The report could not be copied.')),
            button('Save', () => {
                try { say(`Saved to ${save(text())}`); } catch (e) { say(`The report could not be saved: ${e.message}`); }
            })]) buttons.append(b);

        const number = (state) => Object.values(results).filter((r) => r.state === state).length;
        const wrong = [
            ...CHECKS.filter((c) => results[c.id].state === 'problem').map((c) => row(c.title, results[c.id].detail)),
            ...questionsFor(results).filter((q) => answers[q.id] === 'problem').map((q) => row(q.title, 'You chose Problem.')),
        ];
        show('result', page('Your result', [
            dim(`${CHECKS.length} checks: ${Object.keys(COUNTED).filter(number).map((s) => `${number(s)} ${COUNTED[s]}`).join(', ')}.`),
            ...(wrong.length ? [group('Problems', wrong)] : []),
            group('Note', [note], 'What went wrong, if something did. Do not write names or anything private.'), left,
            toggle, frame,
            group(null, [buttonRow('Open an issue', 'Copies the report and opens GitHub. Paste it there.', 'Open', () => {
                say(copy() ? 'Copied. Paste the report into the issue.' : 'The report could not be copied.');
                open(ISSUES, () => say(`No browser opened. The address is ${ISSUES}`));
            })]),
        ], [status, dim('The Workspace project gets the report. It is kept by PostHog in the EU.'), buttons]));
        update();
    }

    show('start', page('Hardware check', [
        new Gtk.Label({ xalign: 0, wrap: true, label: 'See which parts of this computer work with Workspace. The checks take about ten seconds, or up to a minute and a half when something hangs. Keep this window in view until then. A few questions follow.' }),
        dim('The report holds your hardware, the versions of your system, the results and your answers. Nothing is sent until you press Send.'),
    ], [step('Start', () => check().catch(logError))]));
    return win;
}

// Straight into a folder: a file dialog needs the portal, which may be what is broken.
function save(text) {
    const folder = GLib.get_user_special_dir(GLib.UserDirectory.DIRECTORY_DOWNLOAD) ?? GLib.get_home_dir();
    const name = `${folder}/workspace-hardware-check-${GLib.DateTime.new_now_local().format('%Y-%m-%d-%H%M%S')}`;
    let path = `${name}.json`;
    for (let n = 2; GLib.file_test(path, GLib.FileTest.EXISTS); n++) path = `${name}-${n}.json`;
    GLib.mkdir_with_parents(folder, 0o755);
    GLib.file_set_contents(path, text);
    return path.replace(GLib.get_home_dir(), '~');
}

/** Runs until the window closes. `services`: see checkWindow. */
export async function main(services) {
    const app = new Gtk.Application({ application_id: 'org.workspacedesktop.Check' });
    app.connect('activate', () => {
        if (app.active_window) { app.active_window.present(); return; }
        Gtk.Settings.get_default().gtk_decoration_layout = ':close';
        for (const file of [`${ROOT}/workspace-settings/style.css`, `${ROOT}/tools/workspace-check/style.css`]) {
            const provider = new Gtk.CssProvider();
            provider.load_from_path(file);
            Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), provider, Gtk.STYLE_PROVIDER_PRIORITY_APPLICATION);
        }
        const win = checkWindow(app, services);
        win._theme = installUserTheme({ Gtk, Gdk, Gio, GLib });
        win.connect('close-request', () => { stopAll(); return false; });
        win.present();
    });
    await app.runAsync([System.programInvocationName]);
}
