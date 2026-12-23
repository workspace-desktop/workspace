// Mouse & Touchpad — live pointer tuning. Each control writes one key into
// config.json's `input` section and calls Core1.ReloadInput, which re-applies
// the whole section to every libinput device the compositor owns. Dragging the
// speed slider moves the real pointer while you drag it.
//
// UNSET IS NOT A VALUE. A control the user has never touched leaves its key out
// of the file entirely, and the Core then puts that device on its OWN libinput
// default — which differs per device (tap-to-click ships on for some touchpads,
// off for others). That is also why this page does not invent a default to draw
// the switches from: it asks the Core, via Core1.GetInputState, what the
// hardware is actually doing. A switch that guessed wrong would read "on" while
// the pad was off, so the user's first click would write `false` and nothing
// would appear to happen.
//
// "Reset to hardware defaults" removes the keys, and the Core reads an absent
// key as "restore this device's default" — so it resets the live devices, not
// just the file.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import {
    page, group, row, dim, switchRow, buttonRow, comboRow, clearCard,
    inputConfig, inputState, setInputOption, clearInputOptions, activeConfig,
} from '../lib/widgets.js';
import { readList } from '../lib/gestures.js';
import { buildGestures } from './gestures.js';

// Last-resort values for drawing the controls when the compositor can't be
// reached at all (a nested dev session). Never written to the file — they only
// decide which way a switch points before the real answer arrives.
const FALLBACK = {
    mouse: {
        speed: 0, accel: true, naturalScroll: false, leftHanded: false, middleEmulation: false,
        scrollSpeed: 1, buttons: {},
    },
    touchpad: {
        speed: 0, accel: true, naturalScroll: true, tapToClick: true,
        twoFingerScroll: true, disableWhileTyping: true, scrollSpeed: 1, buttons: {},
    },
};
// The extra buttons a mouse can have (linux/input-event-codes.h names, as the
// Core's config uses them) and what they can be told to do. The main three are
// deliberately not here: rebinding them would take the pointer away from every app.
const EXTRA_BUTTONS = [
    ['back', 'Back button'],
    ['forward', 'Forward button'],
    ['side', 'Side button'],
    ['extra', 'Extra button'],
    ['task', 'Task button'],
];
const BUTTON_ACTIONS = [
    ['none', 'Send to app', 'Send to app (default)'],
    ['overview', 'Toggle overview'],
    ['launcher', 'Open app launcher'],
    ['workspace-prev', 'Previous workspace'],
    ['workspace-next', 'Next workspace'],
    ['minimize', 'Minimize window'],
    ['maximize', 'Maximize or restore'],
    ['close', 'Close window'],
];
const BUTTON_LIST_LABELS = new Map(BUTTON_ACTIONS.map(([, btn, list]) => [btn, list || btn]));

// Keep the closed button concise ("Send to app") while marking the default
// entry in the open list ("Send to app (default)").
function attachButtonListFactory(dd) {
    const listFactory = new Gtk.SignalListItemFactory();
    const rows = [];
    dd.connect('notify::selected-item', () => {
        const sel = dd.get_selected_item();
        for (const box of rows) {
            box._check.set_opacity(box._item === sel ? 1 : 0);
        }
    });
    listFactory.connect('setup', (_f, listItem) => {
        const box = new Gtk.Box({ spacing: 8, valign: Gtk.Align.CENTER });
        const label = new Gtk.Label({ xalign: 0, hexpand: true });
        const check = new Gtk.Image({
            icon_name: 'object-select-symbolic',
            pixel_size: 14,
            valign: Gtk.Align.CENTER,
        });
        box.append(label);
        box.append(check);
        box._label = label;
        box._check = check;
        box._item = null;
        rows.push(box);
        listItem.set_child(box);
    });
    listFactory.connect('bind', (_f, listItem) => {
        const box = listItem.get_child();
        const item = listItem.get_item();
        if (!box || !item) return;
        const text = item.get_string();
        box._item = item;
        box._label.set_label(BUTTON_LIST_LABELS.get(text) ?? text);
        box._check.set_opacity(dd.get_selected_item() === item ? 1 : 0);
    });
    dd.set_list_factory(listFactory);
}

// A speed slider bound to one device class. -1 .. 1 is libinput's own
// normalized range; the tick at 0 is the hardware's neutral speed.
function speedRow(title, current, onCancel, onSet) {
    const scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, -1, 1, 0.05);
    scale.set_size_request(220, -1);
    scale.set_draw_value(false);
    scale.add_mark(0, Gtk.PositionType.BOTTOM, null);
    scale.set_value(current);
    // Coalesce the drag: a `value-changed` per pixel would be a config write
    // and a bus round-trip per pixel. 120 ms after the last move is still
    // "instant" to a hand on a slider.
    let pending = 0;
    scale.connect('value-changed', () => {
        if (pending) GLib.source_remove(pending);
        pending = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 120, () => {
            pending = 0;
            onSet(Math.round(scale.get_value() * 100) / 100);
            return GLib.SOURCE_REMOVE;
        });
    });
    // The page owns the cancel: a rebuild replaces this scale while its debounce
    // is still pending, and letting that fire would write a value the user has
    // already moved past. (Gtk.Widget::destroy can't do this job — in GJS it is
    // emitted from dispose, which the JS wrapper's own reference postpones.)
    onCancel(() => { if (pending) GLib.source_remove(pending); pending = 0; });
    return row(title, 'Left is slower, right is faster', scale);
}
// Scroll distance per notch / per finger-length, as a multiplier on what the
// device reports. libinput has no such setting — the compositor scales the
// events — so this is the one GNOME famously cannot offer. 1.0 = as reported.
function scrollRow(title, current, onCancel, onSet) {
    const scale = Gtk.Scale.new_with_range(Gtk.Orientation.HORIZONTAL, 0.25, 4, 0.05);
    scale.set_size_request(220, -1);
    scale.set_draw_value(false);
    scale.add_mark(1, Gtk.PositionType.BOTTOM, null);
    scale.set_value(Number.isFinite(current) ? current : 1);
    let pending = 0;
    scale.connect('value-changed', () => {
        if (pending) GLib.source_remove(pending);
        pending = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 120, () => {
            pending = 0;
            onSet(Math.round(scale.get_value() * 100) / 100);
            return GLib.SOURCE_REMOVE;
        });
    });
    onCancel(() => { if (pending) GLib.source_remove(pending); pending = 0; });
    return row(title, 'Left is shorter, right is further per scroll step', scale);
}

// The row that opens the Custom gestures page.
function gesturesRow(onOpen) {
    const count = () => {
        const cfg = activeConfig();
        const n = cfg === 'corrupt' ? 0 : readList(cfg).length;
        return n ? `${n} gesture${n === 1 ? '' : 's'}` : 'Bind gestures to apps, actions or commands';
    };
    const open = new Gtk.Button({ icon_name: 'go-next-symbolic', tooltip_text: 'Open custom gestures' });
    open.add_css_class('flat');
    open.update_property([Gtk.AccessibleProperty.LABEL], ['Custom gestures']);
    open.connect('clicked', onOpen);
    const r = row('Custom gestures', count(), open);
    // The whole row opens the page, as in GNOME's settings.
    const click = new Gtk.GestureClick();
    click.connect('released', () => onOpen());
    r.add_controller(click);
    r._refresh = () => r._subtitle.set_label(count());
    return r;
}

function build(ctx) {
    const { widget: mainPage, box } = page('Mouse & touchpad',
        'Applies to all mice or all touchpads right away.');

    // Mouse & touchpad and the pages it opens, one at a time.
    const widget = new Gtk.Stack({
        transition_type: Gtk.StackTransitionType.SLIDE_LEFT_RIGHT,
        hexpand: true,
        vexpand: true,
    });
    widget.add_named(mainPage, 'main');
    let gestures = null;
    let gestureRow = null;
    const showMain = () => {
        gestures?.leave();
        gestureRow?._refresh();
        widget.set_visible_child_name('main');
    };
    const openGestures = () => {
        if (!gestures) {
            gestures = buildGestures(ctx, { onBack: showMain });
            widget.add_named(gestures.widget, 'gestures');
        }
        gestures.refresh();
        widget.set_visible_child_name('gestures');
    };

    let cfg = inputConfig();   // what the file says the user chose
    let live = null;           // what the hardware reports (null until it answers)
    let destroyed = false;

    // The file wins where it has an opinion; otherwise show what the device is
    // really doing; only if the compositor never answered do we fall back to a
    // guess — and then the page says so rather than pretending.
    const valueOf = (cls, key) => {
        // A value of the wrong type in config.json counts as none, as in the Core.
        const chosen = cfg[cls][key];
        if (typeof chosen === typeof FALLBACK[cls][key]) return chosen;
        const reported = live?.[cls]?.present ? live[cls][key] : undefined;
        return reported ?? FALLBACK[cls][key];
    };

    let pendingRebuild = 0;
    let reads = 0; // only the newest read may redraw the page
    // The Core answers ReloadInput before it has applied the settings, so a read
    // straight after it can still report the old ones.
    const RELOAD_SETTLE_MS = 150;
    const rebuildSoon = () => {
        if (destroyed) return;
        reads += 1; // a read still under way asked before this change
        // Counted from the latest change, or an earlier wait would end too soon for it.
        if (pendingRebuild) GLib.source_remove(pendingRebuild);
        pendingRebuild = GLib.timeout_add(GLib.PRIORITY_DEFAULT, RELOAD_SETTLE_MS, () => {
            pendingRebuild = 0;
            if (destroyed) return GLib.SOURCE_REMOVE;
            refresh();
            return GLib.SOURCE_REMOVE;
        });
    };

    // Re-read both sources, then redraw. Called when the page opens, after a reset
    // and after a failed save.
    const refresh = async () => {
        cfg = inputConfig();
        const read = ++reads;
        const reported = await inputState();
        if (destroyed || read !== reads) return;
        if (reported) live = reported;
        rebuild();
    };

    const set = (cls, key, value) => {
        if (!setInputOption(cls, key, value)) {
            ctx.oops('Could not save pointer settings. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.');
            // Put the control back to the value still in force. Never from inside
            // the signal handler of the widget we're about to destroy.
            rebuildSoon();
            return;
        }
        // The control already shows the new value. A redraw here would replace it
        // under the user's hand: a slider drag would end, a switch would lose focus.
        cfg = inputConfig();
        resetRow?._subtitle.set_label(customizedText());
    };

    let resetRow = null;
    const customizedText = () => {
        const n = Object.keys(cfg.mouse).length + Object.keys(cfg.touchpad).length;
        return n ? `${n} setting${n === 1 ? '' : 's'} customized` : 'All devices use hardware defaults';
    };

    const content = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
    box.append(content);

    // Debounce cancels for the sliders currently on screen; dropped and rebuilt
    // with them.
    let cancels = [];
    const cancelPending = () => {
        for (const fn of cancels) fn();
        cancels = [];
    };

    const clear = () => {
        cancelPending();
        clearCard(content);
    };

    function rebuild() {
        clear();
        content.set_sensitive(true);

        content.append(group('Mouse', [
            speedRow('Pointer speed', valueOf('mouse', 'speed'), (c) => cancels.push(c),
                (v) => set('mouse', 'speed', v)),
            switchRow('Mouse acceleration', 'Turn off for a flat 1:1 pointer profile.',
                valueOf('mouse', 'accel'), (on) => set('mouse', 'accel', on)),
            switchRow('Natural scrolling', 'Content follows the wheel',
                valueOf('mouse', 'naturalScroll'), (on) => set('mouse', 'naturalScroll', on)),
            scrollRow('Scroll speed', valueOf('mouse', 'scrollSpeed'), (c) => cancels.push(c),
                (v) => set('mouse', 'scrollSpeed', v)),
            switchRow('Left-handed', 'Swap primary and secondary buttons',
                valueOf('mouse', 'leftHanded'), (on) => set('mouse', 'leftHanded', on)),
            switchRow('Middle-click emulation', 'Press left and right together to middle-click',
                valueOf('mouse', 'middleEmulation'), (on) => set('mouse', 'middleEmulation', on)),
        ]));

        content.append(group('Touchpad', [
            speedRow('Touchpad speed', valueOf('touchpad', 'speed'), (c) => cancels.push(c),
                (v) => set('touchpad', 'speed', v)),
            switchRow('Touchpad acceleration', null,
                valueOf('touchpad', 'accel'), (on) => set('touchpad', 'accel', on)),
            switchRow('Natural scrolling', 'Content follows your fingers',
                valueOf('touchpad', 'naturalScroll'), (on) => set('touchpad', 'naturalScroll', on)),
            scrollRow('Scroll speed', valueOf('touchpad', 'scrollSpeed'), (c) => cancels.push(c),
                (v) => set('touchpad', 'scrollSpeed', v)),
            switchRow('Tap to click', 'Tap the touchpad to click',
                valueOf('touchpad', 'tapToClick'), (on) => set('touchpad', 'tapToClick', on)),
            switchRow('Two-finger scrolling', 'Turn off to scroll along the right edge instead',
                valueOf('touchpad', 'twoFingerScroll'), (on) => set('touchpad', 'twoFingerScroll', on)),
            switchRow('Disable while typing', 'Ignore touchpad input briefly while typing',
                valueOf('touchpad', 'disableWhileTyping'), (on) => set('touchpad', 'disableWhileTyping', on)),
            (gestureRow = gesturesRow(openGestures)),
        ]));

        // Extra buttons: one row per button name the Core recognizes. A binding
        // writes into mouse.buttons; Send to app removes it.
        const bound = cfg.mouse.buttons && typeof cfg.mouse.buttons === 'object' ? cfg.mouse.buttons : {};
        content.append(group(
            'Extra mouse buttons',
            EXTRA_BUTTONS.map(([name, label]) => {
                const cur = BUTTON_ACTIONS.findIndex(([a]) => a === (bound[name] || 'none'));
                const r = comboRow(label, null, BUTTON_ACTIONS.map(([, l]) => l), Math.max(0, cur), (i) => {
                    // Read the file as it is now, not the render-time snapshot,
                    // so two picks in a row do not undo each other.
                    const latest = inputConfig().mouse.buttons;
                    const next = { ...(latest && typeof latest === 'object' ? latest : {}) };
                    if (BUTTON_ACTIONS[i][0] === 'none') delete next[name];
                    else next[name] = BUTTON_ACTIONS[i][0];
                    set('mouse', 'buttons', next);
                });
                attachButtonListFactory(r._dropdown);
                r._dropdown.add_css_class('settings-dark-dropdown');
                return r;
            }),
            'Most mice with side buttons report them as Back and Forward. Bound buttons do not reach apps.',
        ));
        resetRow = buttonRow('Reset to hardware defaults', customizedText(), 'Reset', () => {
            // A slider save still waiting for its debounce would undo the reset.
            for (const cancel of cancels) cancel();
            // Only the two pointer classes: this page doesn't own key repeat.
            if (!clearInputOptions(['mouse', 'touchpad'])) {
                ctx.oops('Could not reset pointer settings. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.');
            }
            // An edit made before the redraw would be dropped with its slider.
            content.set_sensitive(false);
            rebuildSoon();
        });
        content.append(group(null, [resetRow]));

        if (!live) {
            content.append(dim('Could not read current hardware values from the compositor. Controls show default values, and saving still works.'));
        } else if (!live.mouse.present && !live.touchpad.present) {
            content.append(dim('No pointing device is connected. Settings saved here apply once one connects.'));
        }
        content.append(dim('Settings apply to all mice or all touchpads. Per-device settings are not supported yet.'));
    }

    rebuild();
    refresh();
    ctx.onTeardown(() => {
        destroyed = true;
        gestures?.teardown();
        cancelPending();
        if (pendingRebuild) GLib.source_remove(pendingRebuild);
        pendingRebuild = 0;
    });
    return widget;
}

export default {
    id: 'mouse',
    title: 'Mouse & touchpad',
    icon: 'input-mouse-symbolic',
    group: 'Hardware',
    keywords: ['pointer', 'cursor', 'touchpad', 'scroll', 'speed', 'tap', 'left-handed', 'acceleration', 'gestures'],
    sections: [
        { title: "Pointer speed", label: "Mouse", keywords: ["sensitivity", "dpi"] },
        { title: "Mouse acceleration", keywords: ["accel", "profile", "flat"] },
        { title: "Natural scrolling", keywords: ["scroll direction", "reverse"] },
        { title: "Left-handed", keywords: ["swap buttons", "southpaw"] },
        { title: "Middle-click emulation", keywords: ["middle button"] },
        { title: "Tap to click", keywords: ["touchpad"] },
        { title: "Two-finger scrolling", keywords: ["touchpad", "edge scrolling"] },
        { title: "Disable while typing", keywords: ["palm rejection", "touchpad"] },
        { title: "Extra mouse buttons", keywords: ["side buttons", "back", "forward", "bind"] },
        { title: "Custom gestures", keywords: ["touchpad", "gesture", "swipe", "pinch", "fingers", "record"] },
    ],
    build,
};
