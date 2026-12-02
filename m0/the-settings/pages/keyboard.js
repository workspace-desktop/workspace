// Keyboard — the current layout (read live from systemd-localed, the same
// source the Core's TTY backend uses for XKB), plus the shell's REAL built-in
// shortcuts (documented from the compositor's input handling, not invented)
// and live key-repeat tuning (config.json `input.keyboard` -> the Core's seat).
// Custom shortcuts arrive with the Shortcuts1 bus interface.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import {
    page, group, row, infoRow, dim, runCmd, plannedRow,
    inputConfig, setInputOption,
} from '../lib/widgets.js';

// The Core's own fallback when the section is absent — matches its historical
// `add_keyboard(_, 200, 25)`, so the sliders open where the session already is.
const DEFAULT_DELAY = 200;
const DEFAULT_RATE = 25;

// A repeat slider: coalesced like the pointer sliders, because each change is a
// config write plus a bus call. Live — hold a key in any text field to feel it.
function repeatRow(title, subtitle, value, { min, max, step }, onCancel, onSet) {
    const scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, min, max, step);
    scale.set_size_request(220, -1);
    scale.set_draw_value(true);
    scale.set_value_pos(Gtk.PositionType.RIGHT);
    scale.set_digits(0);
    scale.set_value(value);
    let pending = 0;
    scale.connect('value-changed', () => {
        if (pending) GLib.source_remove(pending);
        pending = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 150, () => {
            pending = 0;
            onSet(Math.round(scale.get_value()));
            return GLib.SOURCE_REMOVE;
        });
    });
    // Owned by the page, not by Gtk.Widget::destroy — see the note in mouse.js.
    onCancel(() => { if (pending) GLib.source_remove(pending); pending = 0; });
    return row(title, subtitle, scale);
}

const SHORTCUTS = [
    ['Super (tap)', 'Toggle the overview'],
    ['Super (double-tap)', 'Open the app grid'],
    ['Super + Space', 'Open the app launcher'],
    ['Super + T', 'Tile this workspace (BSP)'],
    ['Super + M', 'Mixed layout (float + tile zones)'],
    ['Super + G', 'Floating layout'],
    ['Super + F', 'Float / unfloat the focused window'],
    ['Shift + Super + F', 'Always float this app'],
    ['Print Screen', 'Screenshot UI'],
    ['Esc', 'Close the overview'],
];

function build(ctx) {
    const { widget, box } = page('Keyboard');

    // Filled in when localectl answers; until then the rows say so.
    const layoutRow = infoRow('Layout', 'Loading…');
    const modelRow = infoRow('Model', 'Loading…');
    box.append(group('Input Source', [layoutRow, modelRow]));

    (async () => {
        const res = await runCmd(['localectl', 'status']);
        if (res.ok) {
            const layout = (res.stdout.match(/X11 Layout:\s*(.+)/) || [])[1] || 'default';
            const model = (res.stdout.match(/X11 Model:\s*(.+)/) || [])[1] || 'pc105';
            layoutRow._value.set_label(layout.trim());
            modelRow._value.set_label(model.trim());
        } else {
            layoutRow._value.set_label('us (fallback)');
            modelRow._value.set_label('unknown');
        }
    })();

    box.append(group('Shell Shortcuts', SHORTCUTS.map(([k, d]) => infoRow(d, k))));

    const cancels = [];
    ctx.onTeardown(() => { for (const fn of cancels) fn(); });
    const kb = inputConfig().keyboard;
    const saveRepeat = (key, value) => {
        if (!setInputOption('keyboard', key, value)) {
            ctx.oops('Could not save the repeat settings — config.json is unwritable or changed under us. Try again.');
        }
    };
    box.append(group('Key Repeat', [
        repeatRow('Delay', 'How long a key is held before it starts repeating (ms)',
            kb.repeatDelay ?? DEFAULT_DELAY, { min: 100, max: 2000, step: 10 },
            (c) => cancels.push(c), (v) => saveRepeat('repeatDelay', v)),
        repeatRow('Speed', 'Repeats per second once it starts',
            kb.repeatRate ?? DEFAULT_RATE, { min: 1, max: 100, step: 1 },
            (c) => cancels.push(c), (v) => saveRepeat('repeatRate', v)),
    ]));

    const add = new Gtk.Button({ label: 'Add Shortcut…' });
    box.append(group('Coming soon', [
        plannedRow('Custom shortcuts', 'Bind commands and shell actions (Shortcuts1 bus interface)', add),
    ]));
    box.append(dim('Layout switching per-session and input-method support are on the long tail (M8+).'));
    return widget;
}

export default {
    id: 'keyboard',
    title: 'Keyboard',
    icon: 'input-keyboard-symbolic',
    group: 'Hardware',
    keywords: ['shortcut', 'keybinding', 'layout', 'xkb', 'repeat', 'super'],
    sections: [
        { title: "Keyboard layout", keywords: ["language", "xkb", "input source"] },
        { title: "Shell shortcuts", keywords: ["keybinding", "hotkey", "super"] },
        { title: "Custom shortcuts", keywords: ["keybinding", "bind"] },
        { title: "Key Repeat", keywords: ["repeat rate", "delay", "speed", "hold"] },
    ],
    build,
};
