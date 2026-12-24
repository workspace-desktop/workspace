// The `gamepad` section of config.json and what the Core says about connected
// controllers (Core1.Gamepads). The names of controls and actions, and the
// defaults, are the ones in desktop/workspace-core/src/gamepad/map.rs.

import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { keyLabel } from './recorder.js';
import { activeConfig, mutateConfig } from './widgets.js';

// What a button can be told to do: the config's name, the label in the menu,
// and the short label on the picture.
export const ACTIONS = [
    ['none', 'Nothing', ''],
    ['left-click', 'Left click'],
    ['right-click', 'Right click'],
    ['middle-click', 'Middle click'],
    ['enter', 'Enter'],
    ['escape', 'Escape'],
    ['space', 'Space'],
    ['tab', 'Tab'],
    ['backspace', 'Backspace'],
    ['page-up', 'Page up'],
    ['page-down', 'Page down'],
    ['super', 'Super key', 'Super'],
    ['ctrl', 'Ctrl key', 'Ctrl'],
    ['alt', 'Alt key', 'Alt'],
    ['shift', 'Shift key', 'Shift'],
    ['voice', 'Hold to talk to Voice', 'Hold for Voice'],
    ['overview', 'Open the overview', 'Overview'],
    ['app-grid', 'Show all apps', 'All apps'],
    ['launcher', 'Open the app launcher', 'App launcher'],
    ['show-desktop', 'Show the desktop', 'Desktop'],
    ['workspace-prev', 'Previous workspace'],
    ['workspace-next', 'Next workspace'],
    ['screenshot', 'Take a screenshot', 'Screenshot'],
    ['full-screen', 'Full screen'],
    ['toggle-floating', 'Float or tile the window', 'Float or tile'],
    ['minimize', 'Minimize the window', 'Minimize'],
    ['maximize', 'Maximize or restore', 'Maximize'],
    ['close', 'Close the window', 'Close window'],
];

// A recorded shortcut: "key:Super+E".
const CHORD = /^key:(?=.{1,64}$)(\w+\+)*\w+$/;
export const isChord = (id) => typeof id === 'string' && CHORD.test(id);

export const actionLabel = (id, short = false) => {
    if (isChord(id)) return keyLabel(id.slice(4));
    const action = ACTIONS.find(([name]) => name === id);
    return action ? (short ? action[2] ?? action[1] : action[1]) : '';
};

// Every control that can be bound and what it does when the user chose nothing.
export const DEFAULTS = {
    a: 'enter', b: 'escape', x: 'backspace', y: 'space',
    lb: 'workspace-prev', rb: 'workspace-next', lt: 'right-click', rt: 'left-click',
    view: 'tab', menu: 'none', steam: 'overview', quick: 'launcher',
    lstick: 'none', rstick: 'none', lpad: 'middle-click', rpad: 'left-click',
    l4: 'super', l5: 'page-up', r4: 'voice', r5: 'page-down',
};

const STEAM_NAMES = {
    a: 'A', b: 'B', x: 'X', y: 'Y', lb: 'L1', rb: 'R1', lt: 'L2', rt: 'R2',
    view: 'View', menu: 'Menu', steam: 'Steam', quick: 'Quick',
    lstick: 'Left stick', rstick: 'Right stick', lpad: 'Left pad', rpad: 'Right pad',
    l4: 'L4', l5: 'L5', r4: 'R4', r5: 'R5',
};
const XBOX_NAMES = {
    ...STEAM_NAMES, lb: 'LB', rb: 'RB', lt: 'LT', rt: 'RT', steam: 'Guide',
};
const PLAYSTATION_NAMES = {
    ...STEAM_NAMES, a: 'Cross', b: 'Circle', x: 'Square', y: 'Triangle',
    view: 'Create', menu: 'Options', steam: 'PS',
};
// Named by place: the maker's letters are the other way round.
const NINTENDO_NAMES = {
    ...STEAM_NAMES, a: 'B', b: 'A', x: 'Y', y: 'X', lb: 'L', rb: 'R', lt: 'ZL', rt: 'ZR',
    view: 'Minus', menu: 'Plus', steam: 'Home',
};

/** Whether a controller of this kind has two touch pads and back buttons. */
export const hasPads = (kind) => kind === 'steam' || kind === 'deck';

export function namesOf(kind) {
    if (kind === 'playstation') return PLAYSTATION_NAMES;
    if (kind === 'nintendo') return NINTENDO_NAMES;
    return hasPads(kind) || kind === 'steam-2015' ? STEAM_NAMES : XBOX_NAMES;
}

/** The controls a controller of this kind has, in the order the page lists them. */
export function controlsOf(kind) {
    const all = ['rt', 'lt', 'rb', 'lb', 'a', 'b', 'x', 'y', 'steam', 'quick', 'view', 'menu',
        'rpad', 'lpad', 'r4', 'r5', 'l4', 'l5', 'rstick', 'lstick'];
    if (hasPads(kind)) return all;
    return all.filter((c) => !['quick', 'rpad', 'lpad', 'r4', 'r5', 'l4', 'l5'].includes(c));
}

const plain = (v) => (v && typeof v === 'object' && !Array.isArray(v) ? v : {});

/** The section as the Core reads it: a wrong value counts as its default. */
export function normalizeGamepad(raw) {
    const s = plain(raw);
    const speed = (v) => (Number.isFinite(v) ? Math.min(4, Math.max(0.25, v)) : 1);
    const chosen = plain(s.buttons);
    const buttons = {};
    for (const [control, action] of Object.entries(DEFAULTS)) {
        const own = chosen[control];
        buttons[control] = isChord(own) || ACTIONS.some(([name]) => name === own) ? own : action;
    }
    return {
        enabled: s.enabled === true,
        pointerSpeed: speed(s.pointerSpeed),
        scrollSpeed: speed(s.scrollSpeed),
        naturalScroll: s.naturalScroll !== false,
        fullScreen: s.fullScreen === true,
        buttons,
    };
}

export function gamepadConfig() {
    const c = activeConfig();
    return normalizeGamepad(c === 'corrupt' ? {} : c.gamepad);
}

/** A controller was set up here before, so the page stays in the sidebar. */
export function gamepadKnown() {
    const c = activeConfig();
    return c !== 'corrupt' && typeof c.gamepad === 'object' && c.gamepad !== null;
}

/**
 * Merge `patch` into the section. A button set to its default, or
 * `buttons: null`, leaves nothing in the file. Returns false when it was not
 * saved.
 */
export function saveGamepad(patch) {
    return mutateConfig((cfg) => {
        const next = { ...plain(cfg.gamepad), ...patch };
        if (patch.buttons !== undefined) {
            const buttons = patch.buttons === null ? {} : { ...plain(cfg.gamepad?.buttons), ...patch.buttons };
            for (const [control, action] of Object.entries(buttons)) {
                if (DEFAULTS[control] === action) delete buttons[control];
            }
            if (Object.keys(buttons).length) next.buttons = buttons;
            else delete next.buttons;
        }
        cfg.gamepad = next;
    });
}

/** The controllers in a Core1.Gamepads value, or [] for anything else. */
export function parsePads(json) {
    try {
        const pads = JSON.parse(json)?.pads;
        return Array.isArray(pads) ? pads.filter((p) => p && typeof p === 'object') : [];
    } catch {
        return [];
    }
}

/** One sentence about what the controller is doing. `on` is the page's switch. */
export function statusText(pad, on) {
    const menu = 'Hold its Menu button for half a second';
    switch (pad.status) {
    case 'ready':
        return pad.mouseMode
            ? `It acts as a plain mouse now. ${menu} to use the buttons below.`
            : 'Ready to use.';
    case 'taken': {
        const by = Array.isArray(pad.by) ? pad.by.filter((n) => typeof n === 'string' && n) : [];
        if (by.length) return `In use by ${by.join(' and ')}. Workspace takes it back when that app lets go.`;
        return pad.hid
            ? 'In use by another app. Workspace takes it back when that app lets go.'
            : 'In use by another app, such as Steam, or asleep.';
    }
    case 'failed':
        return 'Workspace could not open it. Unplug it and plug it in again.';
    case 'checking':
        return 'Connected. Checking whether an app is using it.';
    default:
        return on ? 'Connected.' : 'Connected. Turn the switch on to use it.';
    }
}

/**
 * Call `update(pads)` now and whenever the Core's list changes, or
 * `update(null)` while there is no Core. Returns a function that stops it.
 */
export function watchGamepads(update) {
    const cancel = new Gio.Cancellable();
    const subs = [];
    let bus = null;
    // An answer that a signal overtook is older than what the signal said.
    let turn = 0;
    const fetch = () => {
        const mine = ++turn;
        bus.call('org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.freedesktop.DBus.Properties', 'Get',
            new GLib.Variant('(ss)', ['org.workspacedesktop.Core1', 'Gamepads']),
            new GLib.VariantType('(v)'), Gio.DBusCallFlags.NO_AUTO_START, 2000, cancel,
            (c, res) => {
                if (cancel.is_cancelled() || mine !== turn) return;
                try {
                    update(parsePads(c.call_finish(res).get_child_value(0).get_variant().deepUnpack()));
                } catch {
                    update(null); // no Core, or one from before this feature
                }
            });
    };
    Gio.bus_get(Gio.BusType.SESSION, cancel, (_s, res) => {
        if (cancel.is_cancelled()) return;
        try {
            bus = Gio.bus_get_finish(res);
        } catch {
            update(null);
            return;
        }
        subs.push(bus.signal_subscribe('org.workspacedesktop.Core', 'org.freedesktop.DBus.Properties',
            'PropertiesChanged', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1',
            Gio.DBusSignalFlags.NONE, (_c, _s2, _p, _i, _m, params) => {
                if (cancel.is_cancelled()) return;
                const val = params.get_child_value(1).lookup_value('Gamepads', null);
                if (!val) return;
                turn++;
                update(parsePads(val.deepUnpack()));
            }));
        subs.push(bus.signal_subscribe('org.freedesktop.DBus', 'org.freedesktop.DBus',
            'NameOwnerChanged', '/org/freedesktop/DBus', 'org.workspacedesktop.Core',
            Gio.DBusSignalFlags.NONE, (_c, _s2, _p, _i, _m, params) => {
                if (cancel.is_cancelled()) return;
                turn++;
                if (params.get_child_value(2).get_string()[0]) fetch();
                else update(null);
            }));
        fetch();
    });
    return () => {
        cancel.cancel();
        for (const id of subs.splice(0)) bus.signal_unsubscribe(id);
    };
}

const readText = (path) => new Promise((resolve) => {
    Gio.File.new_for_path(path).load_contents_async(null, (f, res) => {
        try {
            resolve(new TextDecoder().decode(f.load_contents_finish(res)[1]).trim());
        } catch {
            resolve('');
        }
    });
});

/** The battery below the HID device `dir`: { percent, charging }, or null. */
export async function battery(dir) {
    if (typeof dir !== 'string' || !dir.startsWith('/sys/')) return null;
    let name = null;
    try {
        const found = Gio.File.new_for_path(`${dir}/power_supply`)
            .enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
        name = found.next_file(null)?.get_name() ?? null;
        found.close(null);
    } catch { /* no battery */ }
    if (!name) return null;
    const [capacity, status] = await Promise.all(
        ['capacity', 'status'].map((f) => readText(`${dir}/power_supply/${name}/${f}`)));
    const percent = Number.parseInt(capacity, 10);
    if (!(percent >= 0 && percent <= 100)) return null;
    return { percent, charging: status === 'Charging' || status === 'Full' };
}
