// node desktop/workspace-tour/tests/tour.test.js
//
// The parts of the tour that decide something: the colours, the saved state, the
// key names and every lesson, driven with made up desktops.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';

import { ROOM, ROOMS, SHOTS, agentLine } from '../copy.js';
import { Runner, lesson } from '../lessons.js';
import { contrast, palette } from '../palette.js';
import { aimed, barItems, changedNotes, keyLabel, layoutOwed, markViewed, nextRoom, noted, overviewCorner, owed, parseState, unnoted, viewed } from '../state.js';

const KEYS = {
    overview: 'Tap Super', appGrid: 'Double-tap Super', launcher: 'Super + Space', switch: 'Alt + Tab', fullScreen: 'Super + Ctrl + F',
    screenshot: 'Print Screen', magicCursor: 'Super + Shift + A', tiled: 'Super + T', floating: 'Super + G',
    snapLeft: 'Super + Left', snapRight: 'Super + Right', workspaceNext: 'Super + Page Down', workspacePrev: 'Super + Page Up',
};
const env = (o = {}) => ({
    key: (id) => (o.keys === null ? null : KEYS[id] ?? null), corner: 'corner' in o ? o.corner : 'top left', hasBar: o.hasBar ?? (() => true),
    cfg: o.cfg ?? { agent: { magicCursor: { enabled: true } }, voice: { enabled: true, key: 'F8', source: 'local' } },
});
const w = (title, o = {}) => ({ id: title.length, title, sample: true, focused: false, workspace: 0, states: [], geometry: { x: 0, y: 0, width: 400, height: 300 }, ...o });
const desk = (o = {}) => ({
    overview: 0, active: 0, count: 2, layouts: ['floating', 'floating'], panels: [], nightLight: { enabled: false },
    accent: '#3584e4', theme: '', dark: false, config: {}, lastSample: null, windows: [w('Notes'), w('Postcard'), w('Music')], ...o,
});
const run = (id, states, e = env()) => {
    const def = lesson(id, e);
    let ended = null;
    const r = new Runner(def.steps, states[0], () => {}, (how) => { ended = how; });
    for (const s of states.slice(1)) {
        if (r.step?.settle && !r.armed) r.arm(r.state);
        if (typeof s === 'string') r.flag(s); else r.update(s);
    }
    return { at: r.at, ended, def };
};

test('the second colour stands against every accent, and text reads on it', () => {
    const { accents } = JSON.parse(readFileSync(new URL('../../config/palette.json', import.meta.url), 'utf8'));
    for (const { hex, name } of [...accents, { hex: '#ed5b00', name: 'orange' }, { hex: '#000000', name: 'black' }, { hex: '#ffffff', name: 'white' }]) {
        for (const dark of [false, true]) {
            const p = palette(hex, dark);
            const at = `${name} ${dark ? 'dark' : 'light'}`;
            assert.ok(contrast(p.ink, p.paper) >= 7, `${at}: ink`);
            assert.ok(contrast(p.soft, p.paper) >= 4.5, `${at}: soft`);
            assert.ok(contrast(p.accText, p.paper) >= 4.5, `${at}: accent text ${contrast(p.accText, p.paper)}`);
            assert.ok(contrast(p.popInk, p.pop) >= 4.5, `${at}: main button ${contrast(p.popInk, p.pop)}`);
            assert.ok(contrast(p.btnInk, p.btn) >= 7, `${at}: button`);
            assert.ok(contrast(p.accInk, p.acc) >= 3, `${at}: chat and calendar in the film`);
        }
    }
    assert.notEqual(palette('#ed5b00', false).pop, '#ed5b00');
    assert.equal(palette('#3584e4', false).pop, '#ed5b00');
    assert.equal(palette('nonsense', false).acc, '#3584e4');
    assert.equal(palette(' #FFFFFF ', false).accInk, palette('#ffffff', false).accInk);
});

test('a saved state survives broken, older and newer files', () => {
    for (const bad of [null, '', '{', '[]', '7', 'null', '{"done":"x","undo":[1],"muted":"yes"}']) {
        const s = parseState(bad);
        assert.deepEqual([s.done, s.muted, s.opened, s.soldOn, s.undo, s.version], [[], false, false, null, null, 1], String(bad));
    }
    const newer = parseState('{"version":9,"done":["overview","overview","pool",4],"extra":1}');
    assert.deepEqual([newer.version, newer.done, newer.extra], [9, ['overview', 'pool'], 1]);
    assert.deepEqual([...viewed(newer)], ['overview']);
    const more = markViewed(newer, 'keys');
    assert.deepEqual(more.done, ['overview', 'pool', 'keys']);
    assert.equal(markViewed(more, 'keys'), more);
});

test('only a whole note of what to put back counts', () => {
    const undo = (v) => parseState(JSON.stringify({ undo: v })).undo;
    assert.deepEqual(undo({ accent: null, theme: 'x', scheme: { was: 'default', now: 'prefer-dark' } }), { scheme: { was: 'default', now: 'prefer-dark' } });
    assert.deepEqual(undo({ accent: { was: null, now: '#fff000' } }), { accent: { was: null, now: '#fff000' } });
    assert.deepEqual(undo({ accent: { was: null, now: null, next: '#fff000' } }), { accent: { was: null, now: null, next: '#fff000' } });
});

test('only a theme that sets its own accent takes over both notes', () => {
    const undo = { theme: { left: true }, accent: { left: true, next: 'blue' } };
    assert.deepEqual(changedNotes(undo, 'theme', 'red', 'blue'), ['theme', 'accent']);
    assert.deepEqual(changedNotes(undo, 'theme', 'red', 'red'), ['theme']);
    assert.deepEqual(changedNotes(undo, 'theme', 'red', 'green'), ['theme']);
    assert.deepEqual(changedNotes(undo, 'scheme', 'red', 'blue'), []);
    assert.deepEqual(changedNotes(undo, 'accent', 'red', 'blue'), ['accent']);
    assert.deepEqual(changedNotes(null, 'theme', 'red', 'blue'), []);
    assert.deepEqual(changedNotes({ theme: {}, accent: { left: false, next: 'blue' } }, 'theme', 'red', 'blue'), []);
});

test('what an earlier lesson could not put back stays noted', () => {
    const values = { accent: '#222222', theme: 'preview', scheme: 'default' };
    const value = (k) => values[k];
    const left = { theme: { was: 'mine', now: 'preview' }, accent: { was: '#111111', now: '#222222' } };
    // Another lesson: its own setting comes to the notes.
    assert.deepEqual(noted(left, ['scheme'], value), { ...left, scheme: { was: 'default', now: 'default' } });
    // The same setting again: the value from before the first lesson counts.
    assert.deepEqual(noted(left, ['accent'], value).accent, { was: '#111111', now: '#222222', left: true });
    // The person chose another one since. That is what goes back then.
    values.accent = '#333333';
    assert.deepEqual(noted(left, ['accent'], value).accent, { was: '#333333', now: '#333333' });
    assert.deepEqual(noted(null, ['accent'], value), { accent: { was: '#333333', now: '#333333' } });
    // Keeping the changes of one lesson leaves the other notes.
    assert.deepEqual(unnoted(left, ['accent']), { theme: left.theme });
    assert.equal(unnoted(left, ['accent', 'theme']), null);
    assert.equal(unnoted(null, ['accent']), null);
    // Also when that lesson has the setting and did not touch it.
    const both = noted({ theme: left.theme }, ['theme', 'accent'], value);
    assert.deepEqual(unnoted(both, ['theme', 'accent']), { theme: { ...left.theme, left: true } });
});

test('the practice workspace gets its layout back', () => {
    const place = (v) => parseState(JSON.stringify({ place: v })).place;
    for (const bad of [null, 3, [], { ws: 1 }, { ws: '1', was: 'tiled' }]) assert.equal(place(bad), null);
    const p = place({ ws: 1, was: 'tiled', now: 'tiled', next: 'floating' });
    const mine = [{ workspace: 0 }];
    const practice = [...mine, { workspace: 1, sample: true }, { workspace: 1 }];
    for (const live of [true, false]) {
        assert.equal(layoutOwed(p, ['chill', 'floating'], practice, live), true, 'with practice windows');
        assert.equal(layoutOwed(p, ['chill', 'floating'], mine, live), true, 'after they closed');
        assert.equal(layoutOwed(p, ['chill', 'tiled'], mine, live), live, 'nothing changed, or not yet');
        assert.equal(layoutOwed(p, ['chill', 'floating'], [{ workspace: 1 }], live), false, 'somebody else is there');
        assert.equal(layoutOwed(p, ['chill'], mine, live), false, 'it is gone');
    }
    // The person chose another layout during the lesson, or after a crash.
    assert.equal(layoutOwed(p, ['chill', 'rows'], mine, true), true);
    assert.equal(layoutOwed(p, ['chill', 'rows'], mine, false), false);
    // "Show me" changes it later, and the tour dies before it hears that it happened.
    const plain = place({ ws: 1, was: 'chill', now: 'chill' });
    const next = place(aimed(plain, 1, ['tiled', 'chill'], 'tiled'));
    assert.equal(layoutOwed(plain, ['tiled', 'tiled'], mine, false), false, 'without a note it looks like a choice');
    assert.equal(layoutOwed(next, ['tiled', 'tiled'], mine, false), true, 'with the note it goes back');
    assert.equal(layoutOwed(next, ['tiled', 'chill'], mine, false), false, 'the change did not happen');
    // It leaves before the Core has done it.
    assert.equal(layoutOwed(next, ['tiled', 'chill'], mine, true), true, 'still on its way');
    assert.equal(layoutOwed(place(aimed(next, 1, ['tiled', 'tiled'], 'chill')), ['tiled', 'chill'], mine, true), false, 'on its way back');
    // A minimised window does not make the workspace somebody's.
    const hidden = [{ workspace: 1, states: ['minimized'] }];
    assert.equal(layoutOwed(next, ['tiled', 'tiled'], hidden, false), true, 'only a minimised window');
    assert.equal(layoutOwed(next, ['tiled', 'tiled'], [...hidden, { workspace: 1, states: [] }], false), false);
    // The practice windows moved up a number, and the note goes with them.
    assert.deepEqual(aimed({ ws: 2, was: 'chill', now: 'tiled', next: 'floating' }, 1, ['floating', 'tiled'], 'floating'),
        { ws: 1, was: 'chill', now: 'tiled', next: 'floating' });
});

test('a lesson looks at its own windows', () => {
    const at = (active, layouts, windows = [w('Notes', { workspace: 1 }), w('Postcard', { workspace: 1 })]) => ({ active, layouts, windows, overview: 0, panels: [] });
    const tile = lesson('tiling', env()).steps[0];
    const c = { start: at(0, ['tiled', 'floating']), flags: new Set() };
    assert.equal(tile.done(at(0, ['tiled', 'floating']), c), false, 'the tiled workspace is somebody else\'s');
    assert.equal(tile.done(at(0, ['floating', 'tiled']), c), true);
    // The first window was moved to workspace 2, and Show me arranged the practice workspace.
    const moved = { ...at(1, ['floating', 'tiled', 'floating'], [w('Notes', { workspace: 2 }), w('Postcard', { workspace: 1 })]), practice: 1 };
    assert.equal(tile.done(moved, c), true);
    assert.equal(tile.done({ ...moved, practice: 0 }, c), false, 'a number without practice windows says nothing');
    const settings = { app_id: 'org.workspacedesktop.Settings', workspace: 0, states: [], geometry: { x: 0, y: 0, width: 9, height: 9 } };
    for (const id of ['snapshots', 'scratch']) {
        const [step] = lesson(id, env()).steps;
        const before = { start: at(0, [], [settings]), flags: new Set() };
        assert.equal(step.done(at(0, [], [settings]), before), false, `${id}: Settings was open already`);
        before.flags.add('settings');
        assert.equal(step.done(at(0, [], [settings]), before), true, `${id}: the card opened the page`);
        assert.equal(step.done(at(0, [], []), before), false, `${id}: no window yet`);
        assert.equal(step.done(at(0, [], [settings]), { start: at(0, [], []), flags: new Set() }), true, `${id}: opened by hand`);
    }
});

test('every room leads to a page that Settings has', () => {
    const source = readFileSync(new URL('../../workspace-settings/pages/index.js', import.meta.url), 'utf8');
    const has = (page) => source.includes(`'${page}'`);
    assert.ok(has('keyboard') && !has('shortcuts'));
    const bare = env({ keys: null, corner: null, hasBar: () => false, cfg: {} });
    for (const id of ROOMS) {
        assert.ok(has(ROOM[id].settings), `${id}: ${ROOM[id].settings}`);
        for (const def of [lesson(id, env()), lesson(id, bare)]) {
            for (const page of [def.page, ...def.steps.filter((s) => s.show?.[0] === 'settings').map((s) => s.show[1])])
                if (page) assert.ok(has(page), `${id}: ${page}`);
        }
    }
});

test('the next room is the next unviewed one, and none after the last', () => {
    assert.equal(nextRoom(parseState(null), null), ROOMS[0]);
    assert.equal(nextRoom(parseState(JSON.stringify({ done: ['apps'] })), 'overview'), 'spaces');
    assert.equal(nextRoom(parseState(JSON.stringify({ done: ROOMS.slice(1) })), ROOMS.at(-1)), ROOMS[0]);
    assert.equal(nextRoom(parseState(JSON.stringify({ done: ROOMS })), 'keys'), null);
});

test('the voice lesson names everybody who gets the words', () => {
    const tip = (voice, agent) => lesson('voice', env({ cfg: { voice: { enabled: true, ...voice }, agent } })).tip;
    const claude = { live: { enabled: true }, claude: { screenTasks: true } };
    assert.match(tip({}), /comes from it too\.$/);
    assert.match(tip({ source: 'local', baseUrl: 'http://127.0.0.1:11434/v1' }), /comes from it too\.$/);
    for (const other of [{ source: 'local', baseUrl: 'https://example.org/v1' }, { source: 'local', baseUrl: 'http://127.0.0.1.example.org' }, { source: 'other' }])
        assert.match(tip(other, {}), /goes to the server in the Voice settings\.$/);
    for (const [source, name] of [['local', 'comes from it too'], ['chatgpt', 'ChatGPT account'], ['claude', 'your API key']]) {
        assert.match(tip({ source }, claude), new RegExp(`${name}.*needs the screen or a web search, Claude at Anthropic gets it with pictures`));
        for (const no of [{ ...claude, live: {} }, { ...claude, localOnly: true }, { ...claude, claude: { screenTasks: 'true' } }])
            assert.doesNotMatch(tip({ source }, no), /pictures/);
    }
});

test('key names', () => {
    assert.equal(keyLabel('super+ctrl+f'), 'Super + Ctrl + F');
    assert.equal(keyLabel('Print'), 'Print Screen');
    assert.equal(keyLabel('Alt+Above_Tab'), 'Alt + the key above Tab');
    for (const none of [null, undefined, '', ' ', 'none', 4]) assert.equal(keyLabel(none), null);
});

test('the corner that opens the overview follows the setting', () => {
    assert.equal(overviewCorner({}, 'DP-1'), 'top left');
    assert.equal(overviewCorner({ hotCorner: { corner: 'bottom-right' } }, 'DP-1'), 'bottom right');
    assert.equal(overviewCorner({ hotCorner: { action: 'none' } }, 'DP-1'), null);
    assert.equal(overviewCorner({ hotCorner: { screens: { 'DP-1': { 'top-right': 'overview' } } } }, 'DP-1'), 'top right');
    assert.equal(overviewCorner({ hotCorner: { screens: { 'DP-1': { 'top-left': 'lock' } } } }, 'DP-1'), null);
});

test('items count only on bars that are on', () => {
    const items = barItems({ bars: [{ items: [{ uuid: 'a' }, null] }, { enabled: false, items: [{ uuid: 'b' }] }, 5] });
    assert.deepEqual([items.has('a'), items.has('b')], [true, false]);
    assert.equal(barItems({ bars: 'x' }).size, 0);
});

test('every room has words, steps or a reason, with and without shortcuts', () => {
    const bare = env({ keys: null, corner: null, hasBar: () => false, cfg: {} });
    for (const id of ROOMS) {
        for (const k of ['name', 'plain', 'pitch', 'sold', 'settings']) assert.ok(ROOM[id][k], `${id}.${k}`);
        for (const e of [env(), bare]) {
            const def = lesson(id, e);
            assert.ok(def.off ? def.page : def.steps.length, id);
            for (const s of def.steps) {
                assert.ok(s.text && typeof s.done === 'function', id);
                assert.ok(s.show || s.demo || s.how, `${id}: ${s.text} has no way to show it`);
                assert.doesNotMatch(`${s.text} ${s.how ?? ''}`, /undefined|null|\[object/, id);
            }
        }
    }
    const words = JSON.stringify([ROOM, SHOTS, Array.from({ length: 16 }, (_, i) => [agentLine(i, 15, true), agentLine(i, 15, false)]),
        ROOMS.map((id) => [env(), bare].map((e) => lesson(id, e)))]);
    assert.doesNotMatch(words, /[–—‘’“”]|helper/i);
});

test('a lesson shows the person\'s own keys', () => {
    const own = { ...env(), key: (id) => (id === 'launcher' ? 'Super + K' : null) };
    assert.equal(lesson('apps', own).steps[0].how, 'Super + K');
    assert.match(lesson('overview', own).steps[0].how, /^Push the pointer into the top left corner$/);
    assert.equal(lesson('voice', env({ cfg: { voice: { enabled: true, key: 'F9' } } })).steps[0].how, 'F9');
});

test('rooms about something switched off say so', () => {
    const e = env({ cfg: { layout: { edgeSnap: false } } });
    for (const [id, page] of [['voice', 'labs'], ['magic', 'magic-cursor'], ['snap', 'multitasking']]) {
        const def = lesson(id, e);
        assert.ok(def.off, id);
        assert.equal(def.page, page);
    }
});

test('overview: open, pick the postcard, app grid', () => {
    const picked = desk({ windows: [w('Notes'), w('Postcard', { focused: true })] });
    assert.equal(run('overview', [desk(), desk({ overview: 1 }), picked, desk({ overview: 2 })]).ended?.length, 3);
    assert.equal(run('overview', [desk(), desk({ overview: 1 }), desk()]).at, 1);
});

test('workspaces: with a workspace of its own, and without', () => {
    const own = env({ cfg: { layout: { maximize: 'auto' } } });
    const full = w('Music', { workspace: 1, states: ['maximized'] });
    const steps = [desk(), desk({ active: 1, windows: [w('Notes'), full] }), desk({ windows: [w('Notes'), full] }), desk()];
    assert.ok(run('spaces', steps, own).ended);
    const moved = [w('Notes'), w('Music', { workspace: 1 })];
    assert.ok(run('spaces', [desk(), desk({ windows: moved }), desk({ active: 1, windows: moved }), desk({ windows: moved })]).ended);
});

test('snapping ticks for the sample windows only', () => {
    const snapped = (title, o) => w(title, { states: ['snapped'], ...o });
    assert.equal(run('snap', [desk(), desk({ windows: [snapped('Notes', { sample: false }), w('Postcard')] })]).at, 0);
    assert.ok(run('snap', [desk(), desk({ windows: [snapped('Notes'), w('Postcard')] }), desk({ windows: [snapped('Notes'), snapped('Postcard')] })]).ended);
});

test('tiling: both windows have to give way', () => {
    const tiled = { layouts: ['tiled', 'floating'] };
    const wide = (n) => ({ geometry: { x: 0, y: 0, width: n, height: 300 } });
    const start = desk({ ...tiled, windows: [w('Notes', wide(400)), w('Postcard', wide(400))] });
    const one = desk({ ...tiled, windows: [w('Notes', wide(480)), w('Postcard', wide(400))] });
    const both = desk({ ...tiled, windows: [w('Notes', wide(480)), w('Postcard', wide(320))] });
    assert.equal(run('tiling', [desk(), start, one]).at, 1);
    assert.ok(run('tiling', [desk(), start, one, both, desk()]).ended);
});

test('letterbox: a menu that was already open does not count', () => {
    const open = desk({ panels: ['bar-menu'] });
    assert.equal(run('notify', [open, 'letter-opened', open]).at, 1);
    assert.ok(run('notify', [open, 'letter-opened', open, desk(), open]).ended);
});

test('screenshots, search, night light, looks, edit mode and Magic Cursor', () => {
    const p = (...panels) => desk({ panels });
    assert.ok(run('capture', [desk(), p('screenshot'), desk(), 'shot-saved']).ended);
    assert.equal(lesson('capture', env({ cfg: { screenshots: { saveToFolder: false } } })).steps.length, 1);
    // Settings can be open from before, when the search opens over it.
    const settings = { windows: [w('Settings', { sample: false, app_id: 'org.workspacedesktop.Settings' })] };
    assert.equal(run('apps', [desk(settings), { ...p('launcher'), ...settings }]).at, 1);
    assert.ok(run('apps', [desk(settings), { ...p('launcher'), ...settings }, desk(settings)]).ended);
    assert.ok(run('apps', [desk(), p('launcher'), desk(settings)]).ended);
    assert.equal(run('apps', [desk(), p('launcher'), desk({ ...settings, active: 1 })]).at, 1);
    assert.ok(run('quick', [desk(), p('bar-menu'), desk({ nightLight: { enabled: true } })]).ended);
    assert.ok(run('look', [desk(), desk({ accent: '#e62d42' }), desk({ accent: '#e62d42', dark: true }), desk({ accent: '#e62d42', dark: true, theme: 'x' })]).ended);
    assert.ok(run('bars', [desk(), p('edit-bars'), desk()]).ended);
    assert.ok(run('magic', [desk(), p('magic'), desk()]).ended);
});

test('skipping every step ends the lesson and says so', () => {
    for (const id of ROOMS) {
        const def = lesson(id, env());
        let ended = null;
        const r = new Runner(def.steps, desk(), () => {}, (how) => { ended = how; });
        for (let i = 0; i < 9; i++) r.skip();
        assert.deepEqual(ended, def.steps.map(() => 'skipped'), id);
        r.update(desk({ overview: 1 }));
        assert.equal(r.at, def.steps.length);
    }
});

test('after a crash the tour undoes its own change and no newer choice', () => {
    // It ended right after the change, before it saw it arrive.
    const early = { was: 'red', now: 'red', next: 'blue' };
    assert.equal(owed(early, 'blue', false), true);
    assert.equal(owed(early, 'red', false), false);
    assert.equal(owed(early, 'green', false), false);
    // It saw the change arrive.
    const seen = { was: null, now: 'blue' };
    assert.equal(owed(seen, 'blue', false), true);
    assert.equal(owed(seen, undefined, false), false);
    assert.equal(owed(seen, 'green', false), false);
    // At the end of a lesson everything goes back.
    assert.equal(owed(seen, 'green', true), true);
    assert.equal(owed(seen, null, true), false);
});
