// Headless checks for the menu entry fields (menuentry.js, no gi imports).
// Run: node desktop/workspace-bar/tests/menuentry.test.js
import assert from 'node:assert/strict';

import { entryNow, normalizeEntry, snapshotEntries, MAX_CHOICES, MAX_ENTRIES } from '../menuentry.js';

const noop = () => {};

// --- snapshotEntries: what an extension's contextMenu() result becomes ---------------
{
    const [e] = snapshotEntries([{ label: 'Pin Files', activate: noop }]);
    assert.deepEqual({ ...e, activate: undefined },
        { label: 'Pin Files', id: null, value: null, checked: null, choices: null, activate: undefined });
    assert.equal(typeof e.activate, 'function');
}
// Plain methods keep their `this` after the copy.
{
    const src = { label: 'x', n: 0, activate() { this.n++; } };
    snapshotEntries([src])[0].activate();
    assert.equal(src.n, 1);
}
// Display fields keep only the right types.
{
    const [e] = snapshotEntries([{ label: 'Reverse', checked: true, value: 7, id: 3, activate: noop }]);
    assert.equal(e.checked, true);
    assert.equal(e.value, null);
    assert.equal(e.id, null);
}
// An entry needs a string label and an activate or usable choices.
assert.equal(snapshotEntries([{ label: 1, activate: noop }, { label: 'no action' }, null, 'x']).length, 0);
// Choices: invalid ones dropped, at most MAX_CHOICES looked at, `selected` only if true.
{
    const [e] = snapshotEntries([{ label: 'Style', choices: [
        { label: 'Dots', selected: true, activate: noop },
        { label: 'No action' },
        { label: 'Solid', selected: 'yes', activate: noop },
    ] }]);
    assert.deepEqual(e.choices.map((c) => [c.label, c.selected]), [['Dots', true], ['Solid', false]]);
}
// A huge array is not walked: only the first MAX_ENTRIES / MAX_CHOICES are read.
{
    let reads = 0;
    const many = Array.from({ length: 100000 }, (_, i) => ({ get label() { reads++; return `${i}`; }, activate: noop }));
    assert.equal(snapshotEntries(many).length, MAX_ENTRIES);
    assert.equal(reads, MAX_ENTRIES);
    reads = 0;
    const [e] = snapshotEntries([{ label: 'x', choices: many }]);
    assert.equal(e.choices.length, MAX_CHOICES);
    assert.equal(reads, MAX_CHOICES);
}
// Each field is read once: a getter that changes on a second read cannot slip an
// invalid label into the copy.
{
    let n = 0;
    const tricky = { get label() { return n++ === 0 ? 'First' : 42; }, activate: noop };
    const [e] = snapshotEntries([{ label: 'x', choices: [tricky, { label: 'Second', activate: noop }] }]);
    assert.deepEqual(e.choices.map((c) => c.label), ['First', 'Second']);
    assert.equal(normalizeEntry(e).choices[1].label, 'Second', 'indices line up with the copy');
}
// A throwing getter costs only its own entry.
{
    const bad = { get label() { throw new Error('boom'); }, activate: noop };
    assert.deepEqual(snapshotEntries([bad, { label: 'ok', activate: noop }]).map((x) => x.label), ['ok']);
}

// --- normalizeEntry: what a row shows --------------------------------------------
const plain = { value: null, checked: null, choices: null };
assert.deepEqual(normalizeEntry({ label: 'Indicators', value: 'Bottom' }), { ...plain, label: 'Indicators', value: 'Bottom' });
assert.deepEqual(normalizeEntry({ label: 'x', value: '' }), { label: 'x', ...plain });
assert.deepEqual(normalizeEntry({ label: 42, value: 7, checked: 'yes' }), { label: '', ...plain });
assert.deepEqual(normalizeEntry(null), { label: '', ...plain });
assert.deepEqual(normalizeEntry({ label: 'x', choices: [] }), { label: 'x', ...plain });

// The entry a click means after the menu's contents changed underneath it.
{
    const menu = (...rows) => snapshotEntries(rows.map(([id, label, checked]) => ({ id, label, checked, activate: () => {} })));
    const shown = menu(['pause:a', 'Pause'], ['next:a', 'Next track'], ['pin:a', 'Pin A'], [null, 'Mute', true]);
    const now = menu(['play:b', 'Play'], ['pin:a', 'Pin A'], [null, 'Mute', true]);
    assert.equal(entryNow(now, shown[2], 2), now[1], 'an entry with an id is found where it is now');
    assert.equal(entryNow(now, shown[0], 0), null, 'another entry at its place is not taken for it');
    assert.equal(entryNow(shown, shown[3], 3), shown[3]);
    assert.equal(entryNow(now, shown[3], 3), null, 'one without an id has only its place');
    assert.equal(entryNow(menu(['x', 'Mute', true]), shown[3], 0), null);
    assert.equal(entryNow(menu([null, 'Mute', false]), shown[3], 0), null, 'what it showed no longer holds');
}

console.log('menuentry: ok');
