// node desktop/workspace-search/tests/actions.test.js
//
// Search actions against a mock backend: every toggle reads and writes the
// backend the quick settings use, destructive actions run only after an
// explicit confirm, and the Tiling mode matches the quick settings' choice.
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { controlMedia, coreOwns, HELPER_TOGGLES, readToggle, runAction, runConfirmed, setBrightness, tilingModeFor } from '../actions.js';
import * as qs from '../../workspace-bar/extensions/system-control@workspace/extension.js';
import { check, finish } from './harness.js';

const here = dirname(fileURLToPath(import.meta.url));
const actions = JSON.parse(readFileSync(join(here, '..', 'data', 'actions.json'), 'utf8')).actions;
const byId = (id) => actions.find((a) => a.id === id);

function mock({ night = {}, gs = {}, dnd = false, wifi = 'enabled', bt = 'Controller x\n\tPowered: yes\n', layouts = ['chill', 'floating'], active = 1, confirm = 'confirm', mode = 'rio', bluez = true } = {}) {
    const log = [];
    const state = { gs: { ...gs }, dnd, night: { ...night } };
    return {
        log,
        state,
        async gsettingsGet(schema, key) { log.push(['get', schema, key]); return state.gs[`${schema} ${key}`]; },
        async setDarkStyle(on) { log.push(['dark-style', on]); state.gs['org.gnome.desktop.interface color-scheme'] = on ? 'prefer-dark' : 'default'; return true; },
        async call(bus, name, path, iface, method, args) {
            log.push(['call', bus, iface, method, args?.values ?? null]);
            if (method === 'GetDnd') return [state.dnd];
            if (method === 'SetDnd') { state.dnd = args.values[0]; return []; }
            if (method === 'GetAll') return [{ ActiveWorkspace: active, Layouts: JSON.stringify(layouts) }];
            if (method === 'Confirm') return [confirm];
            if (method === 'NameHasOwner') return [bluez];
            return [];
        },
        async run(argv) {
            log.push(['run', ...argv]);
            if (argv.join(' ') === 'nmcli radio wifi') return { ok: true, stdout: `${wifi}\n` };
            if (argv.join(' ') === 'bluetoothctl show') return { ok: true, stdout: bt };
            return { ok: true, stdout: '' };
        },
        async tilingMode() { return mode; },
        async nightLight() { log.push(['nightLight']); return state.night; },
        async setNightLight(patch) { log.push(['setNightLight', patch]); state.night = { ...state.night, ...patch }; return true; },
    };
}
const has = (log, entry) => log.some((e) => JSON.stringify(e) === JSON.stringify(entry));

// Toggles.
{
    const b = mock({ gs: { 'org.gnome.desktop.interface color-scheme': 'prefer-dark' } });
    const r = await runAction(b, byId('dark-style'));
    check('dark style turns off through color-scheme', r.ok && r.state === false
        && has(b.log, ['dark-style', false]));
}
{
    // The Core warms the screens from `nightLight` in config.json; GNOME's
    // night light key has no reader under Workspace.
    const b = mock({ night: { enabled: false, temperature: 3500 } });
    const r = await runAction(b, byId('night-light'));
    check('night light turns on through the shell config', r.ok && r.state === true
        && has(b.log, ['setNightLight', { enabled: true }])
        && !b.log.some((e) => e[0] === 'dark-style'));
    const r2 = await runAction(b, byId('night-light'));
    check('night light turns off again', r2.ok && r2.state === false && b.state.night.temperature === 3500);
    const empty = mock();
    check('night light reads off when the config has no nightLight', (await readToggle(empty, 'night-light')) === false);
}
{
    const b = mock({ dnd: false });
    const r = await runAction(b, byId('dnd'));
    check('do not disturb goes to the notification daemon', r.ok && r.state === true
        && has(b.log, ['call', 'session', 'org.workspacedesktop.Notifications1', 'SetDnd', [true]]));
}
{
    const b = mock({ wifi: 'enabled' });
    const r = await runAction(b, byId('wifi'));
    check('wifi turns off with nmcli', r.ok && r.state === false && has(b.log, ['run', 'nmcli', 'radio', 'wifi', 'off']));
}
{
    const b = mock();
    const r = await runAction(b, byId('bluetooth'));
    check('bluetooth powers off with bluetoothctl', r.ok && r.state === false && has(b.log, ['run', 'bluetoothctl', 'power', 'off']));
}
{
    const b = mock({ layouts: ['chill', 'floating'], active: 1, mode: 'rio' });
    const r = await runAction(b, byId('tiling'));
    check('tiling turns on the configured mode on the active workspace', r.ok && r.state === true
        && has(b.log, ['call', 'session', 'org.workspacedesktop.Workspaces1', 'SetLayout', [1, 'rio']]));
    const b2 = mock({ layouts: ['chill'], active: 0 });
    await runAction(b2, byId('tiling'));
    check('tiling turns off to floating', has(b2.log, ['call', 'session', 'org.workspacedesktop.Workspaces1', 'SetLayout', [0, 'floating']]));
}
{
    const b = mock({ gs: {} });
    check('a missing schema reads as unknown', (await readToggle(b, 'dark-style')) === undefined);
    const r = await runAction(b, byId('dark-style'));
    check('an unknown state does not flip', !r.ok && !b.log.some((e) => e[0] === 'dark-style'));
    const nobt = mock({ bt: '' });
    check('no Bluetooth controller reads as unknown', (await readToggle(nobt, 'bluetooth')) === undefined);
    const nod = mock({ bluez: false });
    check('no bluetoothd reads as unknown without running bluetoothctl',
        (await readToggle(nod, 'bluetooth')) === undefined && !nod.log.some((e) => e[1] === 'bluetoothctl'));
}

// Actions.
{
    const b = mock({ active: 0 });
    await runAction(b, byId('layout-rio'));
    check('a layout action sets that mode', has(b.log, ['call', 'session', 'org.workspacedesktop.Workspaces1', 'SetLayout', [0, 'rio']]));
    const s = mock();
    await runAction(s, byId('screenshot'));
    check('screenshot asks the Core', has(s.log, ['call', 'session', 'org.workspacedesktop.Core1', 'OpenScreenshotUI', null]));
    const g = mock();
    await runAction(g, byId('app-grid'));
    check('app grid asks the overview', has(g.log, ['call', 'session', 'org.workspacedesktop.Overview1', 'ShowAppGrid', null]));
    const lock = mock();
    await runAction(lock, byId('lock'));
    check('lock asks the Core', coreOwns('lock') && has(lock.log, ['call', 'session', 'org.workspacedesktop.Core1', 'Lock', null]));
    const sus = mock();
    await runAction(sus, byId('suspend'));
    check('suspend goes to logind without a prompt', has(sus.log, ['call', 'system', 'org.freedesktop.login1.Manager', 'Suspend', [true]])
        && !sus.log.some((e) => e[3] === 'Confirm'));
}
for (const [id, method] of [['logout', 'Quit'], ['restart', 'Reboot'], ['power-off', 'PowerOff']]) {
    const yes = mock({ confirm: 'confirm' });
    await runAction(yes, byId(id));
    const asked = yes.log.findIndex((e) => e[3] === 'Confirm');
    const ran = yes.log.findIndex((e) => e[3] === method);
    check(`${id} asks first, then runs`, asked >= 0 && ran > asked);
    const no = mock({ confirm: 'cancel' });
    const r = await runAction(no, byId(id));
    check(`${id} does nothing when cancelled`, r.cancelled && !no.log.some((e) => e[3] === method));
}
for (const [gone, ok] of [[true, true], [false, false]]) {
    const b = mock({ confirm: 'confirm' });
    const call = b.call;
    b.call = async (...a) => {
        if (a[4] === 'Quit') throw new Error('no answer');
        return call(...a);
    };
    b.gone = () => gone;
    check(`log out without an answer is ${ok ? 'done when the Core is gone' : 'a failure when the Core refused'}`,
        (await runAction(b, byId('logout'))).ok === ok);
}
{
    const b = mock();
    b.nightLight = async () => { throw new Error('unreadable config'); };
    check('night light is unknown when the config cannot be read', (await readToggle(b, 'night-light')) === undefined
        && !(await runAction(b, byId('night-light'))).ok && !b.log.some((e) => e[0] === 'setNightLight'));
}
{
    const b = mock();
    check('run-action restart is the logind call', (await runConfirmed(b, 'restart'))
        && has(b.log, ['call', 'system', 'org.freedesktop.login1.Manager', 'Reboot', [true]]));
    check('run-action refuses other ids', !(await runConfirmed(mock(), 'wifi')));
}

// Who runs what in the overview.
check('the Core runs tiling, layouts, screenshots and log out', ['tiling', 'layout-chill', 'screenshot', 'logout'].every(coreOwns));
check('run-action.js runs the rest', HELPER_TOGGLES.every((id) => !coreOwns(id)) && !coreOwns('power-off'));
check('every action is runnable somewhere', actions.every((a) => coreOwns(a.id) || HELPER_TOGGLES.includes(a.id)
    || ['suspend', 'restart', 'power-off'].includes(a.id)));

// The Tiling mode follows the quick settings' rule.
for (const layout of [null, {}, { tilingMode: 'rio' }, { tilingMode: 'bogus' }, { newWorkspaces: 'mixed' }, { newWorkspaces: 'floating' }, { tilingMode: 'Smeary' }]) {
    check(`tiling mode for ${JSON.stringify(layout)}`, tilingModeFor(layout) === qs.tilingModeFor(layout));
}
// Media keys by voice.
{
    const media = (players) => {
        const sent = [];
        return {
            sent,
            async call(bus, name, path, iface, method) {
                if (method === 'ListNames') return [['org.workspacedesktop.Core', 'org.mpris.MediaPlayer2.playerctld', ...Object.keys(players)]];
                if (method === 'Get') {
                    if (players[name] === null) throw new Error('gone');
                    return [players[name]];
                }
                sent.push(`${name.split('.').pop()} ${method}`);
                return [];
            },
        };
    };
    const M = 'org.mpris.MediaPlayer2';
    const b = media({ [`${M}.gone`]: null, [`${M}.quiet`]: 'Paused', [`${M}.loud`]: 'Playing' });
    check('media goes to the player that plays', await controlMedia(b, 'next') === true && b.sent.join() === 'loud Next');
    const paused = media({ [`${M}.idle`]: 'Stopped', [`${M}.quiet`]: 'Paused' });
    check('play resumes the paused player', await controlMedia(paused, 'play') === true && paused.sent.join() === 'quiet Play');
    check('no player is not a success', await controlMedia(media({}), 'pause') === undefined);
    check('an unknown media action does nothing', await controlMedia(b, 'Quit') === false && b.sent.length === 1);
}

// Brightness by voice.
{
    const screens = (backlights, ddc = '') => {
        const sent = [];
        return {
            sent,
            async backlights() { return backlights; },
            async call(bus, name, path, iface, method, args) { sent.push(args.values.join(' ')); return []; },
            async run(argv) {
                if (argv[1] === 'detect') return { ok: ddc !== '', stdout: ddc };
                if (argv[1] === 'getvcp') return { ok: true, stdout: 'VCP 10 C 40 80\n' };
                sent.push(argv.slice(1).join(' '));
                return { ok: true, stdout: '' };
            },
        };
    };
    const laptop = screens([{ name: 'intel', now: 200, max: 400 }]);
    await setBrightness(laptop, '25');
    await setBrightness(laptop, 'up');
    await setBrightness(laptop, '0');
    check('brightness sets, steps and never turns a panel off',
        laptop.sent.join() === 'backlight intel 100,backlight intel 240,backlight intel 4', laptop.sent);
    const two = screens([{ name: 'broken', now: 1, max: 100 }, { name: 'intel', now: 1, max: 100 }]);
    const set = two.call;
    two.call = async (...a) => {
        if (a[5].values[1] === 'broken') throw new Error('refused');
        return set(...a);
    };
    check('a screen that refuses does not stop the next one',
        await setBrightness(two, '50') === true && two.sent.join() === 'backlight intel 50', two.sent);
    const blind = screens([], 'Display 1\n');
    blind.backlights = async () => { throw new Error('no list'); };
    check('screens with their own controls do not need the list of panels', await setBrightness(blind, 'down') === true
        && blind.sent.join() === 'setvcp 10 32 --display 1', blind.sent);
    const desk = screens([], 'Display 1\n   Monitor: A\nDisplay 2\n   Monitor: B\n');
    await setBrightness(desk, 'down');
    check('brightness reaches every external screen',
        desk.sent.join() === 'setvcp 10 32 --display 1,setvcp 10 32 --display 2', desk.sent);
    desk.sent.length = 0;
    await setBrightness(desk, '100');
    check('its percent counts in the steps of that screen, 80 here', desk.sent[0] === 'setvcp 10 80 --display 1', desk.sent);
    const none = screens([]);
    check('no adjustable screen is not a success', await setBrightness(none, '50') === undefined);
    check('brightness refuses other values', await setBrightness(laptop, '500') === false && laptop.sent.length === 3);
}

finish();
