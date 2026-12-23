import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import test from 'node:test';
import { bindings, canonical, change, checkShortcutLevel, conflicts, reset } from '../lib/shortcuts.js';

const defaults = JSON.parse(readFileSync(new URL('../lib/shortcuts.json', import.meta.url)));
const full = 'Super+Ctrl+F';

test('default keys are unique and off bindings never conflict', () => {
    const rows = bindings(defaults, {});
    for (const r of rows) assert.deepEqual(conflicts(rows, r.id, r.key), []);
    assert.deepEqual(conflicts(rows, null, 'none'), []);
    assert.equal(canonical('control + win + f'), canonical(full));
});

test('replace disables a built-in and preserves the command argv across a save', () => {
    const cfg = { untouched: true };
    const item = { name: 'Report', key: 'Ctrl+Super+f', command: ['echo', '$HOME; exit'] };
    const clash = conflicts(bindings(defaults, cfg), null, item.key);
    assert.deepEqual(clash.map(r => r.id), ['fullScreen']);
    const next = JSON.parse(JSON.stringify(change(cfg, null, item, clash)));
    assert.deepEqual(next, { untouched: true, fullScreen: '', custom: [item] });
    assert.deepEqual(conflicts(bindings(defaults, next), 0, full), []);
    assert.deepEqual(cfg, { untouched: true });
});

test('replacing a custom key keeps its action and reset only disables conflicts', () => {
    const app = { name: 'Files', key: 'Alt+F', app: 'files.desktop' };
    const cfg = { custom: [app], fullScreen: 'none' };
    const action = { name: 'Tiling', key: 'Alt+F', action: 'tiling' };
    const next = change(cfg, null, action, conflicts(bindings(defaults, cfg), null, action.key));
    assert.deepEqual(next.custom[0], { ...app, key: '' });
    const saved = reset(defaults, change(next, 0, { ...app, key: full }));
    assert.deepEqual(saved, { custom: [{ ...app, key: '' }, action] });
    assert.deepEqual(change(saved, 0, null).custom, [action]);
});

test('the recorder refuses AltGr and Shift+AltGr instead of saving the base key', () => {
    assert.throws(() => checkShortcutLevel(0, true), /Release AltGr/);
    for (const level of [0, 1]) assert.doesNotThrow(() => checkShortcutLevel(level));
    for (const level of [2, 3]) assert.throws(() => checkShortcutLevel(level), /Release AltGr/);
});
