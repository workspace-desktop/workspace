// Custom touchpad gestures (config.json `gestures.custom`), read, described and
// edited for the Custom gestures page.
//
// Pure: no gi imports, so the tests run it under node. The compositor reads
// the same list (workspace-core/src/gesture_bind.rs) and keeps the same rules: the
// finger counts per type, the directions, the action names and which shapes
// belong to the shell's own swipes.

export const TYPES = Object.freeze(['swipe', 'pinch', 'hold']);

// The fewest fingers per type. libinput reports swipes from 3 fingers (2 are
// scrolling) and pinches from 2. A hold of 1 or 2 fingers is a resting hand.
const MIN_FINGERS = Object.freeze({ swipe: 3, pinch: 2, hold: 3 });
export const MAX_FINGERS = 10;

const DIRECTIONS = Object.freeze({
    swipe: ['up', 'down', 'left', 'right'],
    pinch: ['in', 'out', 'clockwise', 'counterclockwise'],
    hold: [],
});

// The shell actions, in the compositor's names, with the labels the page shows.
export const SHELL_ACTIONS = Object.freeze([
    ['overview', 'Overview'],
    ['app-grid', 'App grid'],
    ['show-desktop', 'Show desktop'],
    ['launcher', 'App launcher'],
    ['workspace-prev', 'Previous workspace'],
    ['workspace-next', 'Next workspace'],
    ['screenshot', 'Screenshot tool'],
    ['full-screen', 'Full screen (Super+Ctrl+F)'],
    ['toggle-floating', 'Float or tile window'],
    ['minimize', 'Minimize window'],
    ['maximize', 'Maximize or restore window'],
    ['close', 'Close window'],
]);
const SHELL_LABEL = new Map(SHELL_ACTIONS);

export const MAX_GESTURES = 64;
const MAX_ARGS = 64;
const MAX_ARG_BYTES = 4096;

// A shape the compositor accepts: a known type, a finger count that type
// allows, and a direction exactly when the type has them.
export function validShape(shape) {
    if (!shape || typeof shape !== 'object') return false;
    const { type, fingers, direction } = shape;
    if (!TYPES.includes(type)) return false;
    if (!Number.isInteger(fingers) || fingers < MIN_FINGERS[type] || fingers > MAX_FINGERS) return false;
    if (type === 'hold') return direction === undefined || direction === null;
    return DIRECTIONS[type].includes(direction);
}

const sameShape = (a, b) => a.type === b.type && a.fingers === b.fingers
    && (a.direction ?? null) === (b.direction ?? null);

// Just the shape keys, in the order the config writes them.
function shapeOf(entry) {
    const s = { type: entry.type, fingers: entry.fingers };
    if (entry.type !== 'hold') s.direction = entry.direction;
    return s;
}

export function validAppId(id) {
    return typeof id === 'string' && id.length > 0 && id.length <= 255 && !id.startsWith('.')
        && /^[A-Za-z0-9._-]+$/.test(id);
}

export function validCommand(argv) {
    return Array.isArray(argv) && argv.length > 0 && argv.length <= MAX_ARGS
        && argv.every((a) => typeof a === 'string' && !a.includes('\0')
            && new TextEncoder().encode(a).length <= MAX_ARG_BYTES)
        && argv[0].trim().length > 0;
}

// The action of an entry as { kind: 'shell'|'app'|'command', value }, or null
// when it has none or more than one, or a bad one.
export function actionOf(entry) {
    const keys = ['action', 'app', 'command'].filter((k) => Object.hasOwn(entry, k));
    if (keys.length !== 1) return null;
    if (keys[0] === 'action') return SHELL_LABEL.has(entry.action) ? { kind: 'shell', value: entry.action } : null;
    if (keys[0] === 'app') return validAppId(entry.app) ? { kind: 'app', value: entry.app } : null;
    return validCommand(entry.command) ? { kind: 'command', value: [...entry.command] } : null;
}

// The config entry for a shape and an action.
export function makeEntry(shape, action, replace = false) {
    const e = shapeOf(shape);
    if (action.kind === 'shell') e.action = action.value;
    else if (action.kind === 'app') e.app = action.value;
    else e.command = [...action.value];
    if (replace) e.replace = true;
    return e;
}

// The shape of a raw entry, or null when it has no valid one.
function rawShape(entry) {
    if (!entry || typeof entry !== 'object' || Array.isArray(entry)) return null;
    const shape = { type: entry.type, fingers: entry.fingers };
    if (entry.direction !== undefined && entry.direction !== null) shape.direction = entry.direction;
    return validShape(shape) ? shapeOf(shape) : null;
}

// The raw `gestures.custom` array of a config, or [].
export function rawList(cfg) {
    const raw = cfg && typeof cfg === 'object' ? cfg.gestures?.custom : undefined;
    return Array.isArray(raw) ? raw : [];
}

// The usable entries of a config's `gestures.custom`, as the compositor reads
// them: each { index, shape, action, replace }, `index` being its place in the
// raw array.
export function readList(cfg) {
    const out = [];
    rawList(cfg).slice(0, MAX_GESTURES).forEach((entry, index) => {
        const shape = rawShape(entry);
        if (!shape) return;
        const action = actionOf(entry);
        if (!action) return;
        if (entry.replace !== undefined && typeof entry.replace !== 'boolean') return;
        if (out.some((o) => sameShape(o.shape, shape))) return; // the first one counts
        out.push({ index, shape, action, replace: entry.replace === true });
    });
    return out;
}

// The shell gesture a shape belongs to: 3 and 4 finger swipes.
export function builtinFor(shape) {
    if (shape.type !== 'swipe' || (shape.fingers !== 3 && shape.fingers !== 4)) return null;
    if (shape.direction === 'left' || shape.direction === 'right') return 'workspaces';
    if (shape.direction === 'up' || shape.direction === 'down') return 'overview';
    return null;
}

export const BUILTIN_LABEL = Object.freeze({
    workspaces: 'switching workspaces',
    overview: 'the overview and app grid',
});
// What the built-in swipe does, as a sentence.
const BUILTIN_DOES = Object.freeze({
    workspaces: 'This swipe switches workspaces.',
    overview: 'This swipe opens the overview and app grid.',
});

const NUMBERS = ['', 'one', 'two', 'three', 'four', 'five', 'six', 'seven', 'eight', 'nine', 'ten'];
const fingerWord = (n) => `${NUMBERS[n] ?? n}-finger`;

// "Five-finger pinch in", "Three-finger swipe up", "Four-finger hold".
export function describeShape(shape) {
    const f = fingerWord(shape.fingers);
    const head = f.charAt(0).toUpperCase() + f.slice(1);
    if (shape.type === 'hold') return `${head} hold`;
    const turn = shape.direction === 'clockwise' || shape.direction === 'counterclockwise';
    return turn ? `${head} turn ${shape.direction}` : `${head} ${shape.type} ${shape.direction}`;
}

// "App grid", "Open Files", "Run notify-send hello". `appName` maps a desktop
// id to its display name (null when unknown).
export function describeAction(action, appName = () => null) {
    if (action.kind === 'shell') return SHELL_LABEL.get(action.value) ?? action.value;
    if (action.kind === 'app') return `Open ${appName(action.value) ?? action.value}`;
    return `Run ${commandText(action.value)}`;
}

// An argv shown as one line, quoting the arguments that need it.
export function commandText(argv) {
    return argv.map((a) => (/^[A-Za-z0-9@%+=:,./_-]+$/.test(a) ? a : `'${a.replace(/'/g, "'\\''")}'`)).join(' ');
}

// What the page says about a gesture next to its action, or null:
// - a 3 or 4 finger swipe without `replace` does nothing (the shell's wins);
// - with `replace` it takes the shell's place;
// - every other bound shape takes all gestures of its type and finger count
//   away from apps, and a 2-finger pinch is the zoom most apps use.
export function conflictNote(shape, replace) {
    const b = builtinFor(shape);
    if (b && !replace) return { level: 'inactive', text: `Not active. ${BUILTIN_DOES[b]}` };
    if (b) return { level: 'replaces', text: `Replaces ${BUILTIN_LABEL[b]} in this direction` };
    if (shape.type === 'pinch' && shape.fingers === 2) {
        return { level: 'apps', text: 'Apps no longer get two-finger pinches to zoom' };
    }
    return null;
}

// The item of `list` (from readList) already bound to `shape`, other than the
// one at raw index `except`, or null.
export function findShape(list, shape, except = -1) {
    return list.find((item) => item.index !== except && sameShape(item.shape, shape)) ?? null;
}

// The new `gestures.custom` array after saving `entry` in place of the raw
// entry at `index`, or at the end for -1. Any other entry with the same shape
// is dropped: the saved one replaces it. Entries the page could not read stay
// as they were.
// Null when the entry would land past the first MAX_GESTURES, which the
// compositor does not read.
export function saveEntry(raw, entry, index) {
    const list = Array.isArray(raw) ? [...raw] : [];
    const shape = shapeOf(entry);
    const placed = index >= 0 && index < list.length ? index : list.length;
    list[placed] = entry;
    const out = list.filter((e, i) => {
        if (i === placed) return true;
        const s = rawShape(e);
        return !(s && sameShape(s, shape));
    });
    return out.indexOf(entry) < MAX_GESTURES ? out : null;
}

// The `gestures.custom` array without the raw entry at `index`.
export function removeEntry(raw, index) {
    const list = Array.isArray(raw) ? [...raw] : [];
    if (index >= 0 && index < list.length) list.splice(index, 1);
    return list;
}

// The shape `Core1.RecordGesture` returned, or null for "" (cancelled or out
// of time) and anything the page could not bind.
export function parseRecorded(json) {
    if (typeof json !== 'string' || !json) return null;
    try {
        const v = JSON.parse(json);
        const shape = { type: v?.type, fingers: v?.fingers };
        if (v?.direction !== undefined) shape.direction = v.direction;
        return validShape(shape) ? shapeOf(shape) : null;
    } catch (_e) {
        return null;
    }
}
