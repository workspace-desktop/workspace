// Custom gestures: the page Mouse & touchpad opens from its Touchpad group.
//
// Each gesture is a shape (swipe, pinch or hold, a finger count and a
// direction) and what it does: open an app, run a Workspace action, or run a
// command. The list lives in config.json `gestures.custom`; the compositor
// re-reads the file when it changes, so a save needs no reload call.
//
// Add asks the compositor to record the next gesture (Core1.RecordGesture,
// which only this app may call) and waits for the answer. While it waits,
// gestures do nothing else, so the wait is short and always ends: on an
// answer, on Cancel, when the page goes away, or after RECORD_SECONDS.

import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import {
    page, group, row, dim, switchRow, comboRow, addRow, clearCard, segmentedControl, activeConfig, mutateConfig,
} from '../lib/widgets.js';
import {
    SHELL_ACTIONS, builtinFor, conflictNote, describeAction, describeShape, findShape, makeEntry,
    parseRecorded, rawList, readList, removeEntry, saveEntry, validAppId, validCommand, BUILTIN_LABEL,
    MAX_GESTURES,
} from '../lib/gestures.js';

// How long a recording waits for a gesture.
const RECORD_SECONDS = 20;

// --- the compositor ----------------------------------------------------------------------

const CORE = ['org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1'];

// Wait for the next gesture. Resolves { shape } (null when cancelled or out of
// time) or { error } when the compositor could not be asked.
function recordGesture(seconds) {
    return new Promise((resolve) => {
        try {
            Gio.DBus.session.call(...CORE, 'RecordGesture', new GLib.Variant('(u)', [seconds * 1000]),
                new GLib.VariantType('(s)'), Gio.DBusCallFlags.NONE, (seconds + 5) * 1000, null,
                (bus, res) => {
                    try {
                        const [json] = bus.call_finish(res).deep_unpack();
                        resolve({ shape: parseRecorded(json) });
                    } catch (e) {
                        resolve({ error: e.message });
                    }
                });
        } catch (e) {
            resolve({ error: e.message });
        }
    });
}

function cancelRecording() {
    try {
        Gio.DBus.session.call(...CORE, 'CancelGestureRecording', null, null,
            Gio.DBusCallFlags.NONE, 2000, null, (bus, res) => {
                try { bus.call_finish(res); } catch (_e) { /* nothing was waiting */ }
            });
    } catch (_e) { /* no compositor */ }
}

// --- apps --------------------------------------------------------------------------------

// The apps a gesture can open: shown in menus, with a desktop id the compositor
// accepts, sorted by name.
function listApps() {
    const apps = Gio.AppInfo.get_all()
        .filter((a) => a.should_show() && validAppId(a.get_id() ?? ''))
        .map((a) => ({ id: a.get_id(), name: a.get_display_name() || a.get_name() || a.get_id() }));
    apps.sort((a, b) => a.name.localeCompare(b.name));
    return apps;
}

// --- the page ----------------------------------------------------------------------------

const ACTION_KINDS = [
    { label: 'App', value: 'app' },
    { label: 'Workspace action', value: 'shell' },
    { label: 'Command', value: 'command' },
];

/**
 * Build the page. `onBack` returns to Mouse & touchpad. Returns { widget,
 * refresh, leave }: refresh re-reads the config when the page is shown, leave
 * drops an edit or a recording. Hiding the page any other way, such as
 * picking another Settings page in the sidebar, also ends a recording, so the
 * compositor does not keep taking gestures for nobody.
 */
export function buildGestures(ctx, { onBack, record = recordGesture, cancel = cancelRecording } = {}) {
    const back = new Gtk.Button();
    back.add_css_class('flat');
    const backBox = new Gtk.Box({ spacing: 6 });
    backBox.append(new Gtk.Image({ icon_name: 'go-previous-symbolic' }));
    backBox.append(new Gtk.Label({ label: 'Mouse & touchpad' }));
    back.set_child(backBox);
    back.set_halign(Gtk.Align.START);
    back.connect('clicked', () => onBack());

    const { widget, box } = page('Custom gestures',
        'Bind a touchpad gesture to an app, a Workspace action or a command.');
    box.prepend(back);

    const content = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
    box.append(content);

    let apps = null;
    const appsList = () => (apps ??= listApps());
    const appName = (id) => appsList().find((a) => a.id === id)?.name ?? null;

    let destroyed = false;
    let recording = 0;    // id of the recording in flight, 0 for none
    let recordings = 0;   // counts them all, so a late answer meets no new one
    let countdown = 0;    // its countdown timer
    let mode = 'list';

    const clear = () => {
        clearCard(content);
    };

    const stopCountdown = () => {
        if (countdown) GLib.source_remove(countdown);
        countdown = 0;
    };

    // End a recording the page no longer wants.
    const stopRecording = () => {
        stopCountdown();
        if (recording) {
            recording = 0;
            cancel();
        }
    };

    // `mutate` returns the new list, or null when it is full. The result is
    // 'full', true when saved, or false (and an error shown) otherwise.
    const save = (mutate) => {
        let full = false;
        const ok = mutateConfig((cfg) => {
            const g = cfg.gestures && typeof cfg.gestures === 'object' && !Array.isArray(cfg.gestures)
                ? { ...cfg.gestures } : {};
            g.custom = mutate(rawList(cfg));
            if (!g.custom) {
                full = true;
                return false;
            }
            if (!g.custom.length) delete g.custom;
            if (Object.keys(g).length) cfg.gestures = g;
            else delete cfg.gestures;
        });
        if (full) return 'full';
        if (!ok) {
            ctx.oops('Could not save the gestures. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.');
        }
        return ok;
    };

    // --- list ------------------------------------------------------------------------

    function showList() {
        stopRecording();
        mode = 'list';
        clear();
        const cfg = activeConfig();
        if (cfg === 'corrupt') {
            content.append(dim('config.json does not read as JSON. Fix or remove it to edit gestures here.'));
            return;
        }
        const list = readList(cfg);
        const g = group('Your gestures');
        if (!list.length) {
            addRow(g._card, row('No custom gestures yet', 'Add one, then do it on your touchpad.'));
        }
        for (const item of list) {
            const note = conflictNote(item.shape, item.replace);
            const sub = describeAction(item.action, appName) + (note ? `\n${note.text}` : '');
            const controls = new Gtk.Box({ spacing: 4 });
            const edit = new Gtk.Button({ icon_name: 'document-edit-symbolic', tooltip_text: 'Edit' });
            edit.add_css_class('flat');
            edit.update_property([Gtk.AccessibleProperty.LABEL], [`Edit ${describeShape(item.shape)}`]);
            edit.connect('clicked', () => showEditor(item.shape, item));
            const del = new Gtk.Button({ icon_name: 'user-trash-symbolic', tooltip_text: 'Remove' });
            del.add_css_class('flat');
            del.update_property([Gtk.AccessibleProperty.LABEL], [`Remove ${describeShape(item.shape)}`]);
            del.connect('clicked', () => {
                // Removed by place, and only when that place still holds this
                // gesture: another writer may have moved the list since.
                if (save((raw) => {
                    const at = readList({ gestures: { custom: raw } }).find((i) => i.index === item.index);
                    return at && describeShape(at.shape) === describeShape(item.shape)
                        ? removeEntry(raw, item.index) : raw;
                })) showList();
            });
            controls.append(edit);
            controls.append(del);
            const r = row(describeShape(item.shape), sub, controls);
            if (note?.level === 'inactive') r._title.add_css_class('dim-label');
            addRow(g._card, r);
        }
        content.append(g);

        const add = new Gtk.Button({ label: 'Add gesture', halign: Gtk.Align.START });
        add.add_css_class('suggested-action');
        add.connect('clicked', () => startRecording(null));
        content.append(add);

        content.append(group('Built-in gestures', [
            row('Three or four fingers, left or right', 'Switch workspace'),
            row('Three or four fingers, up or down', 'Overview, then the app grid'),
        ], 'Gestures you bind here no longer reach apps, in any direction with the same type and fingers. '
            + 'To use a built-in swipe for something else, record it and turn on Replace.'));
    }

    // --- recording -------------------------------------------------------------------

    // Record a gesture, then edit it. `editing` is the list item being changed,
    // or null for a new gesture. `form` is what the editor showed before.
    async function startRecording(editing, form = null) {
        const back = () => (form ? showEditor(form.shape, editing, form) : showList());
        stopRecording();
        mode = 'record';
        clear();
        const id = recording = ++recordings;

        const panel = new Gtk.Box({
            orientation: Gtk.Orientation.VERTICAL, spacing: 10, halign: Gtk.Align.FILL,
            margin_top: 28, margin_bottom: 28, margin_start: 16, margin_end: 16,
        });
        panel.append(new Gtk.Image({ icon_name: 'input-touchpad-symbolic', pixel_size: 64 }));
        const title = new Gtk.Label({ label: 'Do the gesture on your touchpad now', wrap: true, justify: Gtk.Justification.CENTER });
        title.add_css_class('title-3');
        panel.append(title);
        const hint = dim('Swipe, pinch or turn, or hold still for half a second, with three or more fingers. A pinch can use two.');
        hint.set_xalign(0.5);
        hint.set_justify(Gtk.Justification.CENTER);
        panel.append(hint);
        const left = dim('');
        left.set_xalign(0.5);
        panel.append(left);
        const cancelBtn = new Gtk.Button({ label: 'Cancel', halign: Gtk.Align.CENTER });
        cancelBtn.connect('clicked', () => {
            stopRecording();
            back();
        });
        panel.append(cancelBtn);

        const card = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
        card.add_css_class('settings-card');
        card.append(panel);
        content.append(card);

        let seconds = RECORD_SECONDS;
        const tick = () => left.set_label(`${seconds} s left`);
        tick();
        countdown = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 1, () => {
            seconds = Math.max(0, seconds - 1);
            tick();
            if (seconds > 0) return GLib.SOURCE_CONTINUE;
            countdown = 0;
            return GLib.SOURCE_REMOVE;
        });

        const answer = await record(RECORD_SECONDS);
        if (destroyed || recording !== id || mode !== 'record') return;
        recording = 0;
        stopCountdown();
        if (answer.error) {
            showRecordProblem(editing, form, back, 'Could not ask the compositor to record a gesture. Settings must run inside a Workspace session.');
        } else if (!answer.shape) {
            showRecordProblem(editing, form, back, 'No gesture came in.');
        } else {
            showEditor(answer.shape, editing, form);
        }
    }

    function showRecordProblem(editing, form, back, text) {
        mode = 'problem';
        clear();
        const g = group(null, [row(text, null, null)]);
        content.append(g);
        const buttons = new Gtk.Box({ spacing: 8 });
        const again = new Gtk.Button({ label: 'Try again' });
        again.add_css_class('suggested-action');
        again.connect('clicked', () => startRecording(editing, form));
        const close = new Gtk.Button({ label: 'Cancel' });
        close.connect('clicked', back);
        buttons.append(close);
        buttons.append(again);
        content.append(buttons);
    }

    // --- editor ----------------------------------------------------------------------

    // Choose what `shape` does. `editing` is the list item it came from (its
    // action and place), or null for a new gesture. `form` is what the user had
    // chosen here before recording again.
    function showEditor(shape, editing, form = null) {
        stopRecording();
        mode = 'edit';
        clear();
        const list = readList(activeConfig());
        const builtin = builtinFor(shape);
        const before = form ?? editing;
        let replace = before && builtinFor(before.shape) === builtin ? before.replace : false;
        const saved = editing?.action;
        const start = form ?? {
            kind: saved?.kind ?? 'shell',
            app: saved?.kind === 'app' ? saved.value : null,
            shell: saved?.kind === 'shell' ? saved.value : null,
            command: saved?.kind === 'command' ? saved.value.map((a) => GLib.shell_quote(a)).join(' ') : '',
        };
        let kind = start.kind;

        const recordAgain = new Gtk.Button({ label: 'Record again' });
        recordAgain.connect('clicked', () => startRecording(editing, {
            shape, kind, replace, app: pickedApp()?.id ?? null, shell: pickedShell(), command: entry.get_text(),
        }));
        const shapeRow = row(describeShape(shape), null, recordAgain);
        shapeRow._title.add_css_class('settings-row-strong');
        const gestureGroup = group('Gesture', [shapeRow]);
        const noteRow = row('', null, null);
        const setNote = () => {
            const note = conflictNote(shape, replace);
            noteRow._title.set_label(note ? note.text : '');
            noteRow.set_visible(Boolean(note));
        };
        if (builtin) {
            addRow(gestureGroup._card, switchRow('Replace the built-in gesture',
                `Swiping this way stops ${BUILTIN_LABEL[builtin]} and runs your action instead.`,
                replace, (on) => { replace = on; setNote(); }));
        }
        addRow(gestureGroup._card, noteRow);
        setNote();
        const other = findShape(list, shape, editing?.index ?? -1);
        if (other) {
            addRow(gestureGroup._card, row('This gesture is already bound',
                `Saving replaces its current action, ${describeAction(other.action, appName)}.`));
        }
        content.append(gestureGroup);

        // The action: one of three controls, shown by kind.
        const appItems = [...appsList()];
        // An app that is gone stays the choice until the user picks another.
        if (start.app && !appName(start.app)) appItems.unshift({ id: start.app, name: `${start.app} (not installed)` });
        const appIdx = Math.max(0, appItems.findIndex((a) => a.id === start.app));
        const appRow = comboRow('App', null, appItems.length ? appItems.map((a) => a.name) : ['No apps found'], appIdx, () => {});
        appRow._dropdown.set_enable_search(true);
        appRow._dropdown.set_expression(Gtk.PropertyExpression.new(Gtk.StringObject, null, 'string'));
        appRow._dropdown.add_css_class('settings-dark-dropdown');
        if (!appItems.length) appRow._dropdown.set_sensitive(false);

        const pickedApp = () => appItems[appRow._dropdown.get_selected()];

        const shellIdx = Math.max(0, SHELL_ACTIONS.findIndex(([n]) => n === start.shell));
        const shellRow = comboRow('Workspace action', null, SHELL_ACTIONS.map(([, l]) => l), shellIdx, () => {});
        shellRow._dropdown.add_css_class('settings-dark-dropdown');
        const pickedShell = () => SHELL_ACTIONS[shellRow._dropdown.get_selected()][0];

        const entry = new Gtk.Entry({
            hexpand: true, width_chars: 24,
            placeholder_text: 'notify-send "Hello"',
            text: start.command,
        });
        const cmdRow = row('Command', 'Runs as a program, not through a shell. Quote arguments that contain spaces.', entry);
        const problem = dim('');
        problem.set_visible(false);

        const { widget: segWidget, setValue } = segmentedControl(ACTION_KINDS, {
            onSelect: (value) => { kind = value; syncKind(); },
        });
        const kindRow = row('Does', null, segWidget);
        const syncKind = () => {
            appRow.set_visible(kind === 'app');
            shellRow.set_visible(kind === 'shell');
            cmdRow.set_visible(kind === 'command');
            problem.set_visible(false);
        };
        setValue(kind);
        const actionGroup = group('Action', [kindRow, appRow, shellRow, cmdRow]);
        content.append(actionGroup);
        content.append(problem);
        syncKind();

        const buttons = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
        const cancelBtn = new Gtk.Button({ label: 'Cancel' });
        cancelBtn.connect('clicked', () => showList());
        const saveBtn = new Gtk.Button({ label: 'Save' });
        saveBtn.add_css_class('suggested-action');
        saveBtn.connect('clicked', () => {
            let action;
            if (kind === 'app') {
                const app = pickedApp();
                if (!app) return fail('Pick an app.');
                action = { kind: 'app', value: app.id };
            } else if (kind === 'shell') {
                action = { kind: 'shell', value: pickedShell() };
            } else {
                let argv;
                try {
                    [, argv] = GLib.shell_parse_argv(entry.get_text().trim());
                } catch (_e) {
                    return fail('The command has an unclosed quote, or is empty.');
                }
                if (!validCommand(argv)) return fail('The command is empty or too long.');
                action = { kind: 'command', value: argv };
            }
            const item = makeEntry(shape, action, Boolean(builtin) && replace);
            const result = save((raw) => {
                // Edit in place only while that place still holds the gesture
                // being edited; otherwise add (another writer moved the list).
                const at = editing ? readList({ gestures: { custom: raw } }).find((i) => i.index === editing.index) : null;
                const index = at && describeShape(at.shape) === describeShape(editing.shape) ? editing.index : -1;
                return saveEntry(raw, item, index);
            });
            if (result === 'full') return fail(`There are already ${MAX_GESTURES} gestures. Remove one first.`);
            if (result) showList();
            return undefined;
        });
        const fail = (text) => {
            problem.set_label(text);
            problem.set_visible(true);
            return undefined;
        };
        buttons.append(cancelBtn);
        buttons.append(saveBtn);
        content.append(buttons);
    }

    widget.connect('unmap', () => {
        if (mode === 'record') showList();
    });

    showList();
    return {
        widget,
        refresh: () => { if (mode === 'list') showList(); },
        // Back to Mouse & touchpad: an unsaved edit or a recording is dropped.
        leave: () => { if (mode !== 'list') showList(); },
        teardown: () => { destroyed = true; stopRecording(); },
        // For the tests.
        _state: () => ({ mode }),
    };
}
