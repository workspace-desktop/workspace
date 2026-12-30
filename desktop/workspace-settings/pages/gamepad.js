// Game controller: use the desktop with a controller. The page writes the
// `gamepad` section of config.json, which the Core reads again when the file
// changes. The Core says which controllers are connected and who has them.
//
// The sidebar shows the page once a controller is connected or was set up here
// before. A search finds it at any time.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import PangoCairo from 'gi://PangoCairo';

import {
    page, group, row, dim, switchRow, sliderRow, comboRow, buttonRow, placeholder, clearCard, addRow,
    setRowVisible,
    activeConfig, shellConfig,
} from '../lib/widgets.js';
import { DEFAULT_ACCENT } from '../../workspace-theme/accent.js';
import { labOn } from '../lib/labs.js';
import { questionWindow } from '../lib/dialog.js';
import { recordKeys } from '../lib/recorder.js';
import {
    ACTIONS, DEFAULTS, actionLabel, battery, controlsOf, gamepadConfig, hasPads, isChord, namesOf,
    saveGamepad, statusText, watchGamepads,
} from '../lib/gamepads.js';


function accentRgb() {
    const a = shellConfig()?.accent;
    const hex = typeof a === 'string' && /^#[0-9a-fA-F]{6}$/.test(a) ? a : DEFAULT_ACCENT;
    return [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255);
}

// --- The picture -----------------------------------------------------------------

const PICTURE_HEIGHT = 330;
const LINE = 25;
// Below this width there is room for the controller but not for the labels.
const LABELS_FROM = 520;
// Where things are on the controller, from its middle, 300 wide.
const AT = {
    dpad: [-98, -34], abxy: [98, -34],
    lstick: [-50, -20], rstick: [50, -20],
    lpad: [-47, 34], rpad: [47, 34],
    view: [-66, -62], menu: [66, -62],
    steam: [0, -34], quick: [0, -4],
    lt: [-94, -104], rt: [94, -104], lb: [-94, -87], rb: [94, -87],
    l4: [-139, 24], r4: [139, 24], l5: [-133, 56], r5: [133, 56],
};
// A, B, X and Y around the middle of their group.
const FACE = { a: [0, 15], b: [15, 0], x: [-15, 0], y: [0, -15] };

function rounded(cr, x, y, w, h, r) {
    cr.newSubPath();
    cr.arc(x + w - r, y + r, r, -Math.PI / 2, 0);
    cr.arc(x + w - r, y + h - r, r, 0, Math.PI / 2);
    cr.arc(x + r, y + h - r, r, Math.PI / 2, Math.PI);
    cr.arc(x + r, y + r, r, Math.PI, 1.5 * Math.PI);
    cr.closePath();
}

function bodyPath(cr) {
    cr.moveTo(0, -80);
    cr.lineTo(84, -80);
    cr.curveTo(124, -80, 138, -56, 143, -20);
    cr.curveTo(150, 30, 156, 70, 148, 100);
    cr.curveTo(142, 122, 116, 122, 106, 102);
    cr.curveTo(94, 78, 84, 70, 60, 70);
    cr.lineTo(-60, 70);
    cr.curveTo(-84, 70, -94, 78, -106, 102);
    cr.curveTo(-116, 122, -142, 122, -148, 100);
    cr.curveTo(-156, 70, -150, 30, -143, -20);
    cr.curveTo(-138, -56, -124, -80, -84, -80);
    cr.closePath();
}

/**
 * The words around the picture: [control, name, what it does], top to bottom on
 * either side, and above and below the middle.
 */
export function pictureLabels(kind, buttons) {
    const names = namesOf(kind);
    const pads = hasPads(kind);
    const does = (control, also = null) => {
        const own = actionLabel(buttons[control], true);
        return [also, also ? own.toLowerCase() : own].filter(Boolean).join(' and ') || 'Nothing';
    };
    const entry = (control, also = null) => [control, names[control], does(control, also)];
    const left = [
        entry('lt'), entry('lb'), entry('view'),
        ['dpad', 'D-pad', 'Arrow keys'],
        entry('lstick', 'Scroll'),
        ...(pads ? [entry('lpad', 'Scroll'), entry('l4'), entry('l5')] : []),
    ];
    const right = [
        entry('rt'), entry('rb'), entry('menu'),
        entry('y'), entry('x'), entry('b'), entry('a'),
        entry('rstick', 'Pointer'),
        ...(pads ? [entry('rpad', 'Pointer'), entry('r4'), entry('r5')] : []),
    ];
    return { left, right, above: entry('steam'), below: pads ? entry('quick') : null };
}

function drawPicture(area, cr, width, height, kind, buttons, accent) {
    const c = area.get_color();
    const fg = [c.red, c.green, c.blue];
    const pads = hasPads(kind);
    const names = namesOf(kind);
    const labels = width >= LABELS_FROM;
    const scale = labels ? 0.78 : Math.min(1, width / 330);
    const cx = width / 2;
    const cy = height / 2 + 2;
    const place = ([x, y]) => [cx + x * scale, cy + y * scale];
    const used = (control) => buttons[control] !== 'none';

    const text = (words, x, y, { size = 9, weight = Pango.Weight.NORMAL, align = 0.5, alpha = 1, rgb = fg, max = 0 } = {}) => {
        const layout = area.create_pango_layout(words);
        const font = area.get_pango_context().get_font_description().copy();
        font.set_size(size * Pango.SCALE);
        font.set_weight(weight);
        layout.set_font_description(font);
        if (max > 0) {
            layout.set_width(max * Pango.SCALE);
            layout.set_ellipsize(Pango.EllipsizeMode.END);
            if (align === 1) layout.set_alignment(Pango.Alignment.RIGHT);
        }
        const [w, h] = layout.get_pixel_size();
        cr.setSourceRGBA(...rgb, alpha);
        cr.moveTo(max > 0 ? x : x - w * align, y - h / 2);
        PangoCairo.show_layout(cr, layout);
        return w;
    };

    cr.save();
    cr.translate(cx, cy);
    cr.scale(scale, scale);
    cr.setLineWidth(1.6);
    const shape = (on = true) => {
        cr.setSourceRGBA(...(on ? accent : fg), on ? 0.22 : 0.07);
        cr.fillPreserve();
        cr.setSourceRGBA(...(on ? accent : fg), on ? 0.95 : 0.4);
        cr.stroke();
    };
    // Triggers and bumpers stick out behind the body.
    for (const [control, w, h] of [['lt', 50, 22], ['rt', 50, 22], ['lb', 66, 14], ['rb', 66, 14]]) {
        const [x, y] = AT[control];
        rounded(cr, x - w / 2, y - h / 2, w, h, 6);
        shape(used(control));
    }
    bodyPath(cr);
    cr.setSourceRGBA(...fg, 0.06);
    cr.fillPreserve();
    cr.setSourceRGBA(...fg, 0.55);
    cr.setLineWidth(2);
    cr.stroke();
    cr.setLineWidth(1.6);

    // D-pad.
    const [dx, dy] = AT.dpad;
    cr.moveTo(dx - 6, dy - 19);
    for (const [x, y] of [[6, -19], [6, -6], [19, -6], [19, 6], [6, 6], [6, 19], [-6, 19], [-6, 6], [-19, 6],
        [-19, -6], [-6, -6]]) cr.lineTo(dx + x, dy + y);
    cr.closePath();
    shape();

    for (const [control, [ox, oy]] of Object.entries(FACE)) {
        cr.arc(AT.abxy[0] + ox, AT.abxy[1] + oy, 8.5, 0, 2 * Math.PI);
        shape(used(control));
    }
    for (const control of ['lstick', 'rstick']) {
        const [x, y] = AT[control];
        // Without pads the sticks sit lower, where the pads would be.
        const at = pads ? y : y + 36;
        cr.arc(x, at, 18, 0, 2 * Math.PI);
        shape();
        cr.arc(x, at, 11, 0, 2 * Math.PI);
        cr.stroke();
    }
    if (pads) {
        for (const [control, turn] of [['lpad', 0.12], ['rpad', -0.12]]) {
            cr.save();
            cr.translate(...AT[control]);
            cr.rotate(turn);
            rounded(cr, -21, -21, 42, 42, 9);
            shape();
            cr.restore();
        }
        // The back buttons, dashed because they are behind the grips.
        cr.setDash([4, 3], 0);
        for (const control of ['l4', 'l5', 'r4', 'r5']) {
            const [x, y] = AT[control];
            rounded(cr, x - 6, y - 13, 12, 26, 6);
            shape(used(control));
        }
        cr.setDash([], 0);
        cr.arc(...AT.quick, 6.5, 0, 2 * Math.PI);
        shape(used('quick'));
    }
    for (const control of ['view', 'menu']) {
        const [x, y] = AT[control];
        rounded(cr, x - 9, y - 5.5, 18, 11, 5.5);
        shape(used(control));
    }
    cr.arc(...AT.steam, 11, 0, 2 * Math.PI);
    shape(used('steam'));
    cr.restore();

    for (const [control, [ox, oy]] of Object.entries(FACE)) {
        const [x, y] = place([AT.abxy[0] + ox, AT.abxy[1] + oy]);
        if (names[control].length === 1) text(names[control], x, y, { size: 7.5, weight: Pango.Weight.BOLD });
    }

    if (!labels) return;
    const { left, right, above, below } = pictureLabels(kind, buttons);
    // The two controls in the middle, from above and from below.
    for (const [side, entry] of [[-1, above], [1, below]]) {
        if (!entry) continue;
        const [control, name, does] = entry;
        const [x, y] = place(AT[control]);
        const [, end] = place([0, side < 0 ? -88 : 80]);
        const idle = does === 'Nothing';
        cr.setSourceRGBA(...fg, idle ? 0.12 : 0.28);
        cr.setLineWidth(1);
        cr.moveTo(x, y);
        cr.lineTo(x, end);
        cr.stroke();
        cr.arc(x, y, 2, 0, 2 * Math.PI);
        cr.setSourceRGBA(...fg, idle ? 0.25 : 0.7);
        cr.fill();
        text(does, x, end + side * 11, { weight: Pango.Weight.MEDIUM, alpha: idle ? 0.4 : 1 });
        text(name, x, end + side * 27, { alpha: 0.6 });
    }
    const column = width / 2 - 168 * scale;
    for (const [side, entries] of [[-1, left], [1, right]]) {
        const top = cy - ((right.length - 1) * LINE) / 2;
        entries.forEach(([control, name, does], i) => {
            // Both sides keep step. The D-pad sits across from the four letters.
            const y = top + LINE * (side > 0 || i < 3 ? i : i === 3 ? 4.5 : i + 3);
            const idle = does === 'Nothing';
            const edge = side < 0 ? column : width - column;
            // A thin line from the words to the control.
            let target = FACE[control] ? [AT.abxy[0] + FACE[control][0], AT.abxy[1] + FACE[control][1]] : AT[control];
            if (!pads && /stick$/.test(control)) target = [target[0], target[1] + 36];
            const [tx, ty] = place(target);
            // A letter on the button says it already.
            if (!(FACE[control] && name.length === 1)) {
                cr.setSourceRGBA(...fg, idle ? 0.12 : 0.28);
                cr.setLineWidth(1);
                cr.moveTo(edge + side * -2, y);
                cr.lineTo(edge - side * 12, y);
                cr.lineTo(tx, ty);
                cr.stroke();
                cr.arc(tx, ty, 2, 0, 2 * Math.PI);
                cr.setSourceRGBA(...fg, idle ? 0.25 : 0.7);
                cr.fill();
            }

            const wide = text(name, side < 0 ? 0 : width, y, { alpha: 0.6, align: side < 0 ? 0 : 1 });
            const room = column - wide - 14;
            const from = side < 0 ? wide + 8 : edge + 6;
            text(does, from, y, {
                weight: Pango.Weight.MEDIUM, align: side < 0 ? 1 : 0, alpha: idle ? 0.4 : 1, max: room,
            });
        });
    }
}

// --- Recording a shortcut ----------------------------------------------------------

/**
 * Ask for the keys that the button `name` presses. `done(action)` gets
 * "key:Super+E", or null when the user left. Returns a function that closes it.
 */
function askKeys(parent, name, done) {
    const hint = 'Press one key, or hold Super, Ctrl, Alt or Shift and press a key.';
    let stop = null;
    let open = true;
    const answer = (action) => {
        if (!open) return;
        open = false;
        stop?.();
        win.destroy();
        done(action);
    };
    const win = questionWindow(parent, {
        title: `Press the keys for ${name}`, text: hint,
        buttons: [['Cancel', null, () => answer(null)]],
        escape: () => answer(null),
    });
    const left = new Gtk.Label({ label: ' ', xalign: 0, wrap: true, max_width_chars: 46 });
    left.add_css_class('dim-label');
    win._body.append(left);
    const listen = () => {
        stop = recordKeys(win, {
            alone: true,
            tick: (seconds) => { left.set_label(`Waiting for ${seconds} second${seconds === 1 ? '' : 's'}. Escape cancels.`); },
            done: (key, problem) => {
                if (key) answer(`key:${key}`);
                else if (!problem || /timed out/.test(problem)) answer(null);
                else {
                    win._text.set_label(problem);
                    listen();
                }
            },
        });
    };
    win.present();
    listen();
    return () => answer(null);
}

// --- The page --------------------------------------------------------------------

function build(ctx) {
    const { widget, box } = page('Game controller',
        'Use your desktop from the couch. Games always come first.');
    let cfg = gamepadConfig();
    let pads = null; // what the Core says, null until it answers or without one
    let accent = accentRgb();
    const kind = () => pads?.[0]?.kind ?? 'steam';

    const save = (patch) => {
        const ok = saveGamepad(patch);
        if (!ok) {
            ctx.oops('Could not save the controller settings. config.json is unreadable, unwritable, invalid, or was changed elsewhere. Try again.');
        }
        cfg = gamepadConfig();
        picture.queue_draw();
        return ok;
    };

    // --- Connected controllers and the switch ---
    const none = placeholder('input-gaming-symbolic', 'No controller connected',
        'Plug one in or pair it under Bluetooth, and it shows up here.');
    const enabled = switchRow('Use it with the desktop',
        'Move the pointer, click, switch workspaces and talk to Voice.', cfg.enabled, (on, sw) => {
            if (on === cfg.enabled) return;
            if (!save({ enabled: on })) sw.set_active(cfg.enabled);
            showPads();
        });
    const connected = group('Connected', []);
    box.append(none);
    box.append(group(null, [enabled]));
    box.append(connected);

    let shown = 0; // only the newest battery reading may be shown
    function showPads() {
        const token = ++shown;
        const list = pads ?? [];
        none.set_visible(list.length === 0);
        connected.set_visible(list.length > 0);
        clearCard(connected._card);
        for (const pad of list) {
            const charge = new Gtk.Label({ visible: false });
            charge.add_css_class('dim-label');
            const r = row(String(pad.name || 'Game controller'), statusText(pad, cfg.enabled), charge);
            addRow(connected._card, r);
            battery(pad.hid).then((b) => {
                if (!b || token !== shown) return;
                charge.set_label(`Battery ${b.percent}%${b.charging ? ', plugged in' : ''}`);
                charge.set_visible(true);
            }).catch((e) => logError(e, 'workspace-settings: reading a controller battery failed'));
        }
    }

    // --- The picture ---
    const picture = new Gtk.DrawingArea({
        content_height: PICTURE_HEIGHT, hexpand: true,
        margin_top: 8, margin_bottom: 8, margin_start: 14, margin_end: 14,
        accessible_role: Gtk.AccessibleRole.IMG,
    });
    picture.update_property([Gtk.AccessibleProperty.LABEL],
        ['A game controller with what each button does. The same list is under Buttons.']);
    picture.set_draw_func((area, cr, w, h) => {
        try {
            drawPicture(area, cr, w, h, kind(), cfg.buttons, accent);
        } finally {
            cr.$dispose();
        }
    });
    box.append(group('What each button does', [picture]));

    // --- Pointer ---
    const cancels = [];
    const syncs = []; // show what the file says now
    const speedRow = (title, subtitle, key) => {
        let pending = 0;
        cancels.push(() => {
            if (pending) GLib.source_remove(pending);
            pending = 0;
        });
        const r = sliderRow(title, subtitle, cfg[key], (v) => {
            if (pending) GLib.source_remove(pending);
            pending = 0;
            if (Math.abs(v - cfg[key]) < 0.005) return;
            pending = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 120, () => {
                pending = 0;
                if (!save({ [key]: Math.round(v * 100) / 100 })) r._scale.set_value(cfg[key]);
                return GLib.SOURCE_REMOVE;
            });
        }, { min: 0.25, max: 4, step: 0.05 });
        r._scale.add_mark(1, Gtk.PositionType.BOTTOM, null);
        syncs.push(() => { if (!pending) r._scale.set_value(cfg[key]); });
        return r;
    };
    const flagRow = (title, subtitle, key) => {
        const r = switchRow(title, subtitle, cfg[key], (on, sw) => {
            if (on !== cfg[key] && !save({ [key]: on })) sw.set_active(cfg[key]);
        });
        syncs.push(() => r._switch.set_active(cfg[key]));
        return r;
    };
    const natural = flagRow('Natural scrolling', 'Content follows your thumb on the left pad', 'naturalScroll');
    box.append(group('Pointer and scrolling', [
        speedRow('Pointer speed', 'Left is slower, right is faster', 'pointerSpeed'),
        speedRow('Scroll speed', 'Left is shorter, right is further', 'scrollSpeed'),
        natural,
    ]));

    // --- Games ---
    box.append(group('Games', [
        flagRow('Keep working in full screen',
            'For films and browsers in full screen. A game that opens the controller still gets it, and Steam games always do.',
            'fullScreen'),
    ], 'Workspace lets go of the controller as soon as a game or Steam opens it, and while a full screen window is in front.'));

    // --- Buttons ---
    const buttons = group('Buttons', [],
        'A button set to Super works like the key. Press it for the overview, twice for all apps, or hold it and drag a window with a click button.');
    box.append(buttons);
    let listed = null;
    let closeAsk = null;
    const rows = new Map();
    function showButtons() {
        if (listed === kind()) return;
        listed = kind();
        rows.clear();
        clearCard(buttons._card);
        setRowVisible(natural, hasPads(listed));
        const names = namesOf(listed);
        const press = { lstick: 'Press', rstick: 'Press', lpad: 'Press', rpad: 'Press' };
        for (const control of controlsOf(listed)) {
            const title = press[control] ? `${names[control]}, pressed` : names[control];
            const hold = control === 'menu' && hasPads(listed)
                ? 'Holding it for half a second always switches the controller between mouse and gamepad.' : null;
            // The actions, the recorded shortcut if there is one, and the way to record.
            const chord = () => (isChord(cfg.buttons[control]) ? [actionLabel(cfg.buttons[control])] : []);
            const index = () => (chord().length ? ACTIONS.length
                : ACTIONS.findIndex(([name]) => name === cfg.buttons[control]));
            const model = Gtk.StringList.new([...ACTIONS.map(([, label]) => label), 'Keyboard shortcut…']);
            let extra = 0; // entries for a recorded shortcut in the menu
            let syncing = true;
            const pick = (action) => {
                save({ buttons: { [control]: action } });
                r._sync();
                showReset();
            };
            const r = comboRow(title, hold, [], 0, (i) => {
                if (syncing || i === index()) return;
                if (i < ACTIONS.length) pick(ACTIONS[i][0]);
                else {
                    closeAsk?.();
                    closeAsk = askKeys(ctx.getWindow(), names[control], (action) => {
                        closeAsk = null;
                        if (action) pick(action);
                        else r._sync();
                    });
                }
            });
            r._dropdown.add_css_class('settings-dark-dropdown');
            r._sync = () => {
                syncing = true;
                model.splice(ACTIONS.length, extra, chord());
                extra = chord().length;
                r._dropdown.set_selected(index());
                syncing = false;
            };
            r._dropdown.set_model(model);
            r._sync();
            addRow(buttons._card, r);
            rows.set(control, r);
        }
        showReset();
    }
    const reset = buttonRow('Reset the buttons', ' ', 'Reset', () => {
        if (!save({ buttons: null })) return;
        for (const r of rows.values()) r._sync();
        showReset();
    });
    const resetButton = reset.get_last_child();
    function showReset() {
        const n = Object.keys(DEFAULTS).filter((c) => cfg.buttons[c] !== DEFAULTS[c]).length;
        reset._subtitle.set_label(n ? `${n} button${n === 1 ? '' : 's'} changed` : 'Nothing to reset. No button was changed.');
        resetButton.set_sensitive(n > 0);
    }
    box.append(group(null, [reset]));

    // --- Typing ---
    const typing = row('Typing with the controller', ' ', null);
    const openVoice = new Gtk.Button({ label: 'Voice' });
    openVoice.connect('clicked', () => ctx.openPage('voice'));
    openVoice.set_valign(Gtk.Align.CENTER);
    typing.append(openVoice);
    function showTyping() {
        const c = activeConfig();
        const on = c !== 'corrupt' && c.voice?.enabled === true;
        typingCard.set_visible(labOn(c, 'voice'));
        typing._subtitle.set_label(on
            ? 'There is no on-screen keyboard. Hold the Voice button and say what to type.'
            : 'There is no on-screen keyboard. Turn Voice on to say what to type.');
    }
    const typingCard = group(null, [typing]);
    box.append(typingCard);
    box.append(dim('Made for the 2026 Steam Controller. Other controllers use their sticks instead of the pads, and were not tested.'));

    // --- Life ---
    let stop = null;
    // The file may have changed while the page was away.
    const reread = () => {
        cfg = gamepadConfig();
        enabled._switch.set_active(cfg.enabled);
        for (const sync of syncs) sync();
        for (const r of rows.values()) r._sync();
        showReset();
    };
    const update = (list) => {
        pads = list;
        reread();
        showPads();
        showButtons();
        picture.queue_draw();
    };
    update(null);
    showTyping();
    // Only while the page is on screen.
    const map = widget.connect('map', () => {
        accent = accentRgb();
        showTyping();
        stop ??= watchGamepads(update);
    });
    const unmap = widget.connect('unmap', () => {
        stop?.();
        stop = null;
    });
    ctx.onTeardown(() => {
        widget.disconnect(map);
        widget.disconnect(unmap);
        stop?.();
        closeAsk?.();
        for (const cancel of cancels) cancel();
    });
    return widget;
}

export default {
    id: 'gamepad',
    title: 'Game controller',
    icon: 'input-gaming-symbolic',
    group: 'Hardware',
    keywords: ['gamepad', 'joystick', 'steam controller', 'xbox', 'playstation', 'dualsense', 'couch'],
    // Not in the sidebar until there is a controller to set up.
    whenGamepad: true,
    sections: [
        { title: 'Use it with the desktop', keywords: ['gamepad', 'controller', 'steam controller', 'couch'] },
        { title: 'Keep working in full screen', keywords: ['gamepad', 'controller', 'film'] },
        { title: 'Reset the buttons', keywords: ['gamepad', 'controller', 'mapping', 'bind', 'super key', 'keyboard shortcut', 'key combination'] },
    ],
    build,
};
