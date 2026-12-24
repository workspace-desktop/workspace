// Runs the search's actions (data/actions.json) with the backends the quick
// settings use: the GNOME interface GSettings key, `nightLight` in the shell's
// config.json (the Core warms the screens), the shell's notification daemon, nmcli, bluetoothctl, the Core's bus interfaces and
// logind. Destructive actions (log out, restart, power off) always ask on the
// Core's system prompt first.
//
// Pure: every system call goes through `backend`, so tests can check that
// each action reaches the right one. actions-gio.js has the real backend.
// The backend's methods all return promises:
//   gsettingsGet(schema, key)        the value, or undefined without the schema
//   setDarkStyle(on)                 resolves to whether the setting was written
//   call(bus, name, path, iface, method, args)
//                                    bus is 'session' or 'system'; args is
//                                    { sig, values }; resolves to the reply's
//                                    values as a list
//   run(argv)                        { ok, stdout }
//   backlights()                     [{ name, now, max }] of the built-in screens
//   tilingMode()                     the mode the Tiling toggle turns on
//   gone(error)                      whether `call` failed because the other side
//                                    ended before it answered (not a promise)
//   nightLight()                     `nightLight` from the config in use; fails
//                                    when the config cannot be read
//   setNightLight(patch)             merge `patch` into it; resolves to
//                                    whether the write went through
//
// Who runs what: the launcher runs every action here. In the overview the
// Core runs its own (tiling, layouts, screenshot, app grid, log out) and
// starts run-action.js for the rest (`coreOwns` below).

const IFACE = 'org.gnome.desktop.interface';
const NOTIFY = ['org.workspacedesktop.Notifications', '/org/workspacedesktop/Notifications', 'org.workspacedesktop.Notifications1'];
const CORE = ['org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1'];
const WORKSPACES = ['org.workspacedesktop.Core', '/org/workspacedesktop/Workspaces', 'org.workspacedesktop.Workspaces1'];
const OVERVIEW = ['org.workspacedesktop.Core', '/org/workspacedesktop/Overview', 'org.workspacedesktop.Overview1'];
const LOGIND = ['org.freedesktop.login1', '/org/freedesktop/login1', 'org.freedesktop.login1.Manager'];

/** Toggles whose state the overview reads through run-action.js --state. */
export const HELPER_TOGGLES = ['dark-style', 'night-light', 'dnd', 'wifi', 'bluetooth'];
/** Actions the Core runs itself in the overview. */
export function coreOwns(id) {
    return id === 'tiling' || id.startsWith('layout-') || ['screenshot', 'screen-recording', 'app-grid', 'overview', 'lock', 'logout'].includes(id);
}

// Every layout mode the Tiling toggle may turn on, and how it picks one.
// Shared with quick settings (workspace-bar/extensions/system-control@workspace/extension.js).
export const TILING_MODES = [
    'tiled', 'bsp', 'mixed', 'mixed-bsp', 'mixed-rows', 'mixed-row', 'rows', 'row',
    'monocle', 'stack', 'spiral', 'dwindle', 'smeary', 'smeary-horizontal',
    'smeary-vertical', 'rio', 'chill',
];
export function tilingModeFor(layout) {
    const l = layout && typeof layout === 'object' ? layout : {};
    const pick = (v) => (typeof v === 'string' && TILING_MODES.includes(v.toLowerCase()) ? v.toLowerCase() : 'chill');
    return typeof l.tilingMode === 'string' ? pick(l.tilingMode) : pick(l.newWorkspaces);
}

const LOGIND_METHODS = { suspend: 'Suspend', restart: 'Reboot', 'power-off': 'PowerOff' };

// The active workspace and its layout mode, from Workspaces1's properties.
async function activeLayout(backend) {
    const [props] = await backend.call('session', ...WORKSPACES.slice(0, 2), 'org.freedesktop.DBus.Properties', 'GetAll',
        { sig: '(s)', values: [WORKSPACES[2]] });
    const active = Number(props?.ActiveWorkspace ?? 0);
    let layouts = [];
    try { layouts = JSON.parse(props?.Layouts ?? '[]'); } catch (e) { /* none */ }
    return { active, mode: typeof layouts[active] === 'string' ? layouts[active] : 'floating' };
}

const setLayout = (backend, ws, mode) =>
    backend.call('session', ...WORKSPACES, 'SetLayout', { sig: '(us)', values: [ws, mode] });

/** The state of toggle `id`: true, false, or undefined when it cannot be read. */
export async function readToggle(backend, id) {
    try {
        switch (id) {
        case 'dark-style': {
            const v = await backend.gsettingsGet(IFACE, 'color-scheme');
            return v === undefined ? undefined : v === 'prefer-dark';
        }
        case 'night-light': {
            const n = await backend.nightLight();
            return n && typeof n === 'object' ? n.enabled === true : false;
        }
        case 'dnd': {
            const [on] = await backend.call('session', ...NOTIFY, 'GetDnd', null);
            return on === true;
        }
        case 'wifi': {
            const r = await backend.run(['nmcli', 'radio', 'wifi']);
            if (!r.ok) return undefined;
            const s = r.stdout.trim();
            return s === 'enabled' ? true : s === 'disabled' ? false : undefined;
        }
        case 'bluetooth': {
            // bluetoothctl waits forever for a bluetoothd that is not running.
            if (!(await bluezRunning(backend))) return undefined;
            const r = await backend.run(['bluetoothctl', 'show']);
            if (!r.ok || !r.stdout.includes('Controller')) return undefined;
            return /Powered:\s*yes/.test(r.stdout);
        }
        case 'tiling':
            return (await activeLayout(backend)).mode !== 'floating';
        default:
            return undefined;
        }
    } catch (e) {
        return undefined;
    }
}

async function bluezRunning(backend) {
    const [owned] = await backend.call('system', 'org.freedesktop.DBus', '/org/freedesktop/DBus',
        'org.freedesktop.DBus', 'NameHasOwner', { sig: '(s)', values: ['org.bluez'] });
    return owned === true;
}

/** Turn toggle `id` on or off. Resolves to whether the backend took it. */
export async function setToggle(backend, id, on) {
    try {
        switch (id) {
        case 'dark-style':
            return (await backend.setDarkStyle(!!on)) === true;
        case 'night-light':
            return (await backend.setNightLight({ enabled: !!on })) === true;
        case 'dnd':
            await backend.call('session', ...NOTIFY, 'SetDnd', { sig: '(b)', values: [!!on] });
            return true;
        case 'wifi':
            return (await backend.run(['nmcli', 'radio', 'wifi', on ? 'on' : 'off'])).ok;
        case 'bluetooth':
            if (!(await bluezRunning(backend))) return false;
            return (await backend.run(['bluetoothctl', 'power', on ? 'on' : 'off'])).ok;
        case 'tiling': {
            const { active } = await activeLayout(backend);
            await setLayout(backend, active, on ? await backend.tilingMode() : 'floating');
            return true;
        }
        default:
            return false;
        }
    } catch (e) {
        return false;
    }
}

// Ask on the Core's system prompt; true only for an explicit confirm.
async function confirm(backend, action) {
    const c = action.confirm ?? { title: action.title, body: '' };
    try {
        const [choice] = await backend.call('session', ...CORE, 'Confirm', { sig: '(ss)', values: [c.title, c.body] });
        return choice === 'confirm';
    } catch (e) {
        return false;
    }
}

/**
 * Run action `action` (an entry of actions.json). Toggles flip. Confirm
 * actions ask first and do nothing unless the user confirms. Resolves to
 * { ok, state } where state is a toggle's new state.
 */
export async function runAction(backend, action) {
    const id = action.id;
    if (action.kind === 'toggle') {
        const now = await readToggle(backend, id);
        if (now === undefined) return { ok: false };
        const ok = await setToggle(backend, id, !now);
        return { ok, state: ok ? !now : now };
    }
    if (action.kind === 'confirm' && !(await confirm(backend, action))) return { ok: false, cancelled: true };
    try {
        if (action.layout) {
            const { active } = await activeLayout(backend);
            await setLayout(backend, active, action.layout);
        } else if (id === 'screenshot' || id === 'screen-recording') {
            await backend.call('session', ...CORE, 'OpenScreenshotUI', null);
        } else if (id === 'overview') {
            await backend.call('session', ...OVERVIEW, 'Toggle', null);
        } else if (id === 'app-grid') {
            await backend.call('session', ...OVERVIEW, 'ShowAppGrid', null);
        } else if (id === 'lock') {
            await backend.call('session', ...CORE, 'Lock', null);
        } else if (id === 'logout') {
            await backend.call('session', ...CORE, 'Quit', null);
        } else if (LOGIND_METHODS[id]) {
            // interactive = true: polkit may ask, on the shell's own agent.
            await backend.call('system', ...LOGIND, LOGIND_METHODS[id], { sig: '(b)', values: [true] });
        } else {
            return { ok: false };
        }
        return { ok: true };
    } catch (e) {
        // The Core can end before it answers Quit: that is success.
        return { ok: id === 'logout' && backend.gone?.(e) === true };
    }
}

/** The run-action.js part of an action, for the Core: the logind call without asking again. */
export async function runConfirmed(backend, id) {
    if (!LOGIND_METHODS[id]) return false;
    try {
        await backend.call('system', ...LOGIND, LOGIND_METHODS[id], { sig: '(b)', values: [true] });
        return true;
    } catch (e) {
        return false;
    }
}

const PROPS = 'org.freedesktop.DBus.Properties';
const MPRIS = 'org.mpris.MediaPlayer2';
const MEDIA_METHODS = { play: 'Play', pause: 'Pause', next: 'Next', previous: 'Previous' };

/**
 * Send `action` (play, pause, next or previous) to the media player in use:
 * one that plays, else one that is paused, else any. Resolves to true, false,
 * or undefined when no player is open.
 */
export async function controlMedia(backend, action) {
    const method = MEDIA_METHODS[action];
    if (!method) return false;
    try {
        const [names] = await backend.call('session', 'org.freedesktop.DBus', '/org/freedesktop/DBus',
            'org.freedesktop.DBus', 'ListNames', null);
        const players = [];
        // playerctld repeats another player.
        for (const name of names.filter((n) => n.startsWith(`${MPRIS}.`) && n !== `${MPRIS}.playerctld`).slice(0, 16)) {
            try {
                const [state] = await backend.call('session', name, '/org/mpris/MediaPlayer2', PROPS, 'Get',
                    { sig: '(ss)', values: [`${MPRIS}.Player`, 'PlaybackStatus'] });
                players.push({ name, rank: ['Playing', 'Paused'].indexOf(state) });
            } catch (e) { /* it closed or does not answer */ }
        }
        const player = players.find((p) => p.rank === 0) ?? players.find((p) => p.rank === 1) ?? players[0];
        if (!player) return undefined;
        await backend.call('session', player.name, '/org/mpris/MediaPlayer2', `${MPRIS}.Player`, method, null);
        return true;
    } catch (e) {
        return false;
    }
}

/**
 * Set every screen that allows it to `to` percent, or step it with 'up' and
 * 'down'. It never goes below 1 percent, where some panels turn black.
 * Resolves to true, false, or undefined when no screen allows it.
 */
export async function setBrightness(backend, to) {
    const target = (now) => {
        const n = to === 'up' ? now + 10 : to === 'down' ? now - 10 : Number(to);
        return Math.max(1, Math.min(100, Math.round(n)));
    };
    if (to !== 'up' && to !== 'down' && !/^(\d{1,2}|100)$/.test(`${to}`)) return false;
    const done = [];
    // Without this list the screens with their own controls still get their turn.
    const panels = await backend.backlights().catch(() => []);
    for (const { name, now, max } of panels) {
        const raw = Math.max(1, Math.round((target(now * 100 / max) * max) / 100));
        try {
            await backend.call('system', LOGIND[0], '/org/freedesktop/login1/session/auto',
                'org.freedesktop.login1.Session', 'SetBrightness', { sig: '(ssu)', values: ['backlight', name, raw] });
            done.push(true);
        } catch (e) {
            done.push(false);
        }
    }
    // Screens with their own controls, as in the quick settings.
    const found = await backend.run(['ddcutil', 'detect', '--brief']);
    for (const [, n] of found.ok ? found.stdout.matchAll(/^Display\s+(\d+)/gm) : []) {
        const read = await backend.run(['ddcutil', 'getvcp', '10', '--brief', '--display', n]);
        const m = /^VCP\s+10\s+C\s+(\d+)\s+(\d+)/m.exec(read.stdout);
        const max = Number(m?.[2]);
        if (!read.ok || !(max > 0)) continue;
        const raw = Math.max(1, Math.round((target(Number(m[1]) * 100 / max) * max) / 100));
        done.push((await backend.run(['ddcutil', 'setvcp', '10', `${raw}`, '--display', n])).ok);
    }
    return done.length ? done.some(Boolean) : undefined;
}
