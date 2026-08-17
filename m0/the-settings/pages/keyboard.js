// Keyboard — the current layout (read live from systemd-localed, the same
// source the Core's TTY backend uses for XKB), plus the shell's REAL built-in
// shortcuts (documented from the compositor's input handling, not invented).
// Custom shortcuts arrive with the Shortcuts1 bus interface.

import Gtk from 'gi://Gtk?version=4.0';

import { page, group, infoRow, dim, runCmd, plannedRow } from '../lib/widgets.js';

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

function build(_ctx) {
    const { widget, box } = page('Keyboard');

    const layoutRow = infoRow('Layout', '…');
    const modelRow = infoRow('Model', '…');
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

    const add = new Gtk.Button({ label: 'Add Shortcut…' });
    const repeat = Gtk.DropDown.new_from_strings(['Fast', 'Default', 'Slow']);
    repeat.set_selected(1);
    box.append(group('Coming soon', [
        plannedRow('Custom shortcuts', 'Bind commands and shell actions (Shortcuts1 bus interface)', add),
        plannedRow('Repeat rate', 'Key repeat delay and speed', repeat),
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
        { title: "Repeat rate", keywords: ["delay", "speed"] },
    ],
    build,
};
