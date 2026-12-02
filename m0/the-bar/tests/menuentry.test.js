// Headless checks for the menu entry fields (menuentry.js, no gi imports).
// Run: node m0/the-bar/tests/menuentry.test.js
import assert from 'node:assert/strict';

import { normalizeEntry } from '../menuentry.js';

assert.deepEqual(normalizeEntry({ label: 'Pin Files', activate() {} }), { label: 'Pin Files', value: null });
assert.deepEqual(normalizeEntry({ label: 'Indicators', value: 'Bottom' }), { label: 'Indicators', value: 'Bottom' });
// An on/off entry shows its state where a value would go.
assert.deepEqual(normalizeEntry({ label: 'Reverse order', checked: false }), { label: 'Reverse order', value: 'Off' });
assert.deepEqual(normalizeEntry({ label: 'Group windows', checked: true }), { label: 'Group windows', value: 'On' });
// An explicit value wins over checked.
assert.deepEqual(normalizeEntry({ label: 'x', value: 'Dots', checked: true }), { label: 'x', value: 'Dots' });
// Wrong types from extension code are dropped, never shown or thrown on.
assert.deepEqual(normalizeEntry({ label: 42, value: 7, checked: 'yes' }), { label: '', value: null });
assert.deepEqual(normalizeEntry({ label: 'x', value: '' }), { label: 'x', value: null });
assert.deepEqual(normalizeEntry(null), { label: '', value: null });
assert.deepEqual(normalizeEntry(undefined), { label: '', value: null });

console.log('menuentry: ok');
