// node --test desktop/workspace-setup/tests/answers.test.js
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import test from 'node:test';
import { composeAnswers, layoutPicture, runnersOn, setRunners } from '../answers.js';
import { workspaceModes } from '../../workspace-theme/profile-layout.js';

const read = (path) => JSON.parse(readFileSync(new URL(`../../config/${path}`, import.meta.url), 'utf8'));
const preset = (id) => read(`presets/${id}.json`);
const normal = read('config.default.json');
const compose = (baseline, id, choice = {}) => composeAnswers(baseline, id && preset(id), choice,
    Object.fromEntries(Object.keys(choice).map((key) => [key, true])));

test('no answer changes nothing', () => assert.deepEqual(compose(normal, null), normal));

test('a layout keeps what belongs to the person', () => {
    const own = {
        ...structuredClone(normal), labs: { voice: true }, agent: { default: 'claude', localOnly: true },
        input: { mouse: { speed: 0.4 } }, usage: { enabled: true }, shell: { accent: '#ed5b00' },
        wallpaper: { mode: 'cover', theme: 'dark', default: '/home/alex/pic.png' },
    };
    const before = structuredClone(own);
    const out = compose(own, 'garden');
    assert.deepEqual(out.bars, preset('garden').config.bars);
    for (const key of ['labs', 'agent', 'input', 'usage', 'voice', 'shell']) assert.deepEqual(out[key], own[key], key);
    assert.equal(out.wallpaper.default, '/home/alex/pic.png');
    const rio = compose({ ...own, layout: { gap: 12 } }, 'river');
    assert.deepEqual(rio.layout, { gap: 12, newWorkspaces: 'rio' });
    const back = compose(rio, 'garden');
    assert.deepEqual(back.layout, { gap: 12 }, 'the next layout takes nothing over');
    assert.deepEqual(workspaceModes(() => ['rio', 'mixed'], preset('garden').config, rio, back), ['chill', null], 'nor do the open workspaces');
    assert.deepEqual(own, before, 'the baseline stays as it was');
});

test('answers go on top of the layout', () => {
    const out = compose(normal, 'garden', {
        theme: 'dark', accent: '#9141ac', wallpaper: { light: '/w.jpg', dark: '/w.jpg' }, onlyPrimary: true, magicCursor: true, agentWorkspaces: true, gamepad: true, runners: true,
    });
    assert.equal(out.wallpaper.theme, 'auto');
    assert.deepEqual(out.wallpaper.default, { light: '/w.jpg', dark: '/w.jpg' });
    assert.equal(out.shell.accent, '#9141ac');
    // The very color a theme brought, but picked: it is the person's own.
    const own = compose({ shell: { accent: '#386bd4', accentFromTheme: { value: '#386bd4', previous: '#ed5b00' } } }, null, { accent: '#386bd4' });
    assert.deepEqual(own.shell, { accent: '#386bd4' });
    assert.equal(out.layout.workspacesOnlyOnPrimary, true);
    assert.equal(out.agent.magicCursor.enabled, true);
    assert.equal(out.agentWorkspaces.enabled, true);
    assert.equal(out.labs.agentWorkspaces, true);
    assert.deepEqual(out.gamepad, { enabled: true });
    assert.equal(runnersOn(out), true);
});

test('a broken or missing config gets a new one', () => {
    for (const baseline of [null, [], 'x']) assert.equal(compose(baseline, null, { accent: '#9141ac' }).shell.accent, '#9141ac');
    assert.equal(compose({ wallpaper: 'x', shell: 3 }, null, { theme: 'dark', accent: '#9141ac' }).shell.accent, '#9141ac');
});

test('no picture', () => {
    const none = compose(normal, null, { wallpaper: { light: null, dark: null } }).wallpaper;
    assert.equal(none.source, 'image');
    assert.equal('default' in none, false);
});

test('a wallpaper fixed to one mode follows the style again', () => {
    const fixed = { ...normal, wallpaper: { theme: 'light', default: '/a.jpg' } };
    assert.equal(compose(fixed, null, { accent: '#9141ac' }).wallpaper.theme, 'light');
    assert.equal(compose(fixed, null, { theme: 'dark' }).wallpaper.theme, 'auto');
    assert.equal(compose(fixed, null, { wallpaper: { light: '/a.jpg', dark: '/b.jpg' } }).wallpaper.theme, 'auto');
    assert.equal(compose({ version: 1 }, null, { theme: 'dark' }).wallpaper, undefined);
});

test('the runner button goes beside the quick settings, once, and comes off', () => {
    const cfg = structuredClone(preset('garden').config);
    setRunners(cfg, true);
    setRunners(cfg, true);
    const end = cfg.bars[0].items.filter((i) => i.slot === 'end').sort((a, b) => a.order - b.order).map((i) => i.uuid);
    assert.equal(end.filter((id) => id === 'github-runners@workspace').length, 1);
    assert.equal(end.indexOf('github-runners@workspace') + 1, end.indexOf('system-control@workspace'));
    assert.ok(cfg.bars[0].items.every((i) => Number.isInteger(i.order)));
    setRunners(cfg, false);
    assert.equal(runnersOn(cfg), false);
    setRunners({}, true);
    // A bar that is switched off shows nothing, so the button also goes on one that is on.
    const off = { bars: [{ enabled: false, items: [{ uuid: 'github-runners@workspace', slot: 'end' }] }, { items: [] }] };
    assert.equal(runnersOn(off), false);
    setRunners(off, true);
    assert.equal(runnersOn(off), true);
    assert.equal(off.bars[1].items.length, 1);
    setRunners(off, false);
    assert.deepEqual(off.bars.map((b) => b.items.length), [0, 0]);
});

test('every layout has a picture inside its box', () => {
    for (const file of readdirSync(new URL('../../config/presets', import.meta.url))) {
        const rects = layoutPicture(read(`presets/${file}`).config, 190, 107);
        assert.ok(rects.some((r) => r.kind === 'bar'), file);
        for (const r of rects) {
            assert.ok(r.w > 0 && r.h > 0 && r.x >= 0 && r.y >= 0 && r.x + r.w <= 190.01 && r.y + r.h <= 107.01, `${file} ${JSON.stringify(r)}`);
        }
    }
    assert.ok(layoutPicture(null, 190, 107).every((r) => r.kind === 'window'));
});
