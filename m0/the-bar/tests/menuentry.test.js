// Headless checks for the menu entry fields (menuentry.js, no gi imports).
// Run: node m0/the-bar/tests/menuentry.test.js
import assert from 'node:assert/strict';

import { normalizeEntry, MAX_CHOICES } from '../menuentry.js';

const plain = { value: null, checked: null, choices: null };
assert.deepEqual(normalizeEntry({ label: 'Pin Files', activate() {} }), { label: 'Pin Files', ...plain });
assert.deepEqual(normalizeEntry({ label: 'Indicators', value: 'Bottom' }), { ...plain, label: 'Indicators', value: 'Bottom' });
assert.deepEqual(normalizeEntry({ label: 'Reverse order', checked: false }), { ...plain, label: 'Reverse order', checked: false });
assert.deepEqual(
    normalizeEntry({ label: 'Style', choices: [{ label: 'Dots', selected: true }, { label: 'Solid' }, { label: 3 }, null] }),
    { ...plain, label: 'Style', choices: [{ label: 'Dots', selected: true }, { label: 'Solid', selected: false }] });
// Long lists are cut, and a list with nothing usable counts as no list.
assert.equal(normalizeEntry({ label: 'x', choices: Array.from({ length: 40 }, (_, i) => ({ label: `${i}` })) }).choices.length, MAX_CHOICES);
assert.equal(normalizeEntry({ label: 'x', choices: [{ label: 1 }] }).choices, null);
assert.equal(normalizeEntry({ label: 'x', choices: 'abc' }).choices, null);
// `selected` counts only when it is exactly true.
assert.equal(normalizeEntry({ label: 'x', choices: [{ label: 'a', selected: 'yes' }] }).choices[0].selected, false);
// Wrong types from extension code are dropped, never shown or thrown on.
assert.deepEqual(normalizeEntry({ label: 42, value: 7, checked: 'yes' }), { label: '', ...plain });
assert.deepEqual(normalizeEntry({ label: 'x', value: '' }), { label: 'x', ...plain });
assert.deepEqual(normalizeEntry(null), { label: '', ...plain });
assert.deepEqual(normalizeEntry(undefined), { label: '', ...plain });

console.log('menuentry: ok');
