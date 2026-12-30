// Keyboard layout, repeat settings and shell shortcuts.
import { buildShortcuts } from './shortcuts.js';
import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import { readVoice } from '../lib/voice.js';

import {
    page, group, row, infoRow, dim, runCmd,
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

function build(ctx) {
    const { widget: main, box } = page('Keyboard');
    const widget = new Gtk.Stack({ hexpand: true, vexpand: true });
    widget.add_named(main, 'main');

    // Filled in when localectl answers; until then the rows say so.
    const layoutRow = infoRow('Layout', 'Loading…');
    const modelRow = infoRow('Model', 'Loading…');
    box.append(group('Input source', [layoutRow, modelRow]));

    (async () => {
        const res = await runCmd(['localectl', 'status']);
        // Without a value localectl writes "(unset)", in older versions "n/a".
        const get = (name) => {
            const value = (res.stdout?.match(new RegExp(`X11 ${name}:\\s*(.+)`)) || [])[1]?.trim();
            return ['(unset)', 'n/a'].includes(value) ? '' : value;
        };
        // The session's own value first: session/lib/keyboard-env.sh found it at the login.
        layoutRow._value.set_label(GLib.getenv('XKB_DEFAULT_LAYOUT') || get('Layout') || 'us (fallback)');
        modelRow._value.set_label(res.ok ? get('Model') || 'pc105' : 'Unknown');
    })();

    const voice = infoRow('Hold to talk', '');
    voice.connect('map', () => {
        const { valid, config } = readVoice();
        voice._value.set_label(valid && config.enabled ? config.key : `${config.key}, off`);
    });
    const open = new Gtk.Button({ icon_name: 'go-next-symbolic', tooltip_text: 'Open custom shortcuts' });
    open.add_css_class('flat');
    open.update_property([Gtk.AccessibleProperty.LABEL], ['Custom shortcuts']);
    let shortcuts;
    open.connect('clicked', () => {
        if (!shortcuts) {
            shortcuts = buildShortcuts(ctx, () => widget.set_visible_child_name('main'));
            widget.add_named(shortcuts.widget, 'shortcuts');
        }
        shortcuts.refresh();
        widget.set_visible_child_name('shortcuts');
    });
    box.append(group('Shell shortcuts', [
        voice,
        row('Custom shortcuts', 'Change shell shortcuts or add your own', open),
    ]));

    const cancels = [];
    ctx.onTeardown(() => { for (const fn of cancels) fn(); });
    const kb = inputConfig().keyboard;
    const saveRepeat = (key, value) => {
        if (!setInputOption('keyboard', key, value)) {
            ctx.oops('Could not save repeat settings. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.');
        }
    };
    box.append(group('Key repeat', [
        repeatRow('Delay', 'Milliseconds to hold a key before it repeats',
            kb.repeatDelay ?? DEFAULT_DELAY, { min: 100, max: 2000, step: 10 },
            (c) => cancels.push(c), (v) => saveRepeat('repeatDelay', v)),
        repeatRow('Speed', 'Repeats per second',
            kb.repeatRate ?? DEFAULT_RATE, { min: 1, max: 100, step: 1 },
            (c) => cancels.push(c), (v) => saveRepeat('repeatRate', v)),
    ]));

    box.append(dim('The layout comes from the system. You cannot add another one or switch between them here yet, and input methods, for example for Chinese, do not work yet.'));
    return widget;
}

export default {
    id: 'keyboard',
    title: 'Keyboard',
    icon: 'input-keyboard-symbolic',
    group: 'Hardware',
    keywords: ['shortcut', 'keybinding', 'layout', 'xkb', 'repeat', 'super', 'alt', 'tab', 'switcher', 'full screen', 'fullscreen'],
    sections: [
        { title: "Keyboard layout", keywords: ["language", "xkb", "input source"] },
        { title: "Shell shortcuts", keywords: ["keybinding", "hotkey", "super", "alt", "tab", "switcher", "full screen", "fullscreen"] },
        { title: "Custom shortcuts", keywords: ["keybinding", "bind"] },
        { title: "Key repeat", keywords: ["repeat rate", "delay", "speed", "hold"] },
    ],
    build,
};
