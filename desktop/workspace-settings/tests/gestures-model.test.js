// The Custom gestures page's model: what it reads from config.json, how it
// names gestures and actions, which ones clash with the shell's own swipes,
// and what a save or a delete writes back.
//
//   node desktop/workspace-settings/tests/gestures-model.test.js
import assert from 'node:assert/strict';

import {
    actionOf, builtinFor, commandText, conflictNote, describeAction, describeShape, findShape,
    makeEntry, parseRecorded, rawList, readList, removeEntry, saveEntry, validShape, MAX_GESTURES, SHELL_ACTIONS,
} from '../lib/gestures.js';

// Shapes: the finger counts and directions the compositor accepts.
assert.ok(validShape({ type: 'pinch', fingers: 5, direction: 'in' }));
assert.ok(validShape({ type: 'pinch', fingers: 2, direction: 'clockwise' }));
assert.ok(validShape({ type: 'swipe', fingers: 3, direction: 'up' }));
assert.ok(validShape({ type: 'hold', fingers: 3 }));
assert.ok(!validShape({ type: 'swipe', fingers: 2, direction: 'up' }), 'two fingers scroll');
assert.ok(!validShape({ type: 'hold', fingers: 2 }), 'a resting hand is no hold');
assert.ok(!validShape({ type: 'hold', fingers: 4, direction: 'up' }));
assert.ok(!validShape({ type: 'swipe', fingers: 5, direction: 'in' }));
assert.ok(!validShape({ type: 'pinch', fingers: 11, direction: 'in' }));
assert.ok(!validShape({ type: 'pinch', fingers: 4.5, direction: 'in' }));
assert.ok(!validShape({ type: 'wiggle', fingers: 4 }));
assert.ok(!validShape(null));

// Reading: bad entries are skipped, the first of two equal shapes counts, and
// every item keeps its place in the raw array.
const cfg = {
    gestures: {
        custom: [
            { type: 'pinch', fingers: 5, direction: 'in', action: 'app-grid' },
            'junk',
            { type: 'pinch', fingers: 5, direction: 'out', app: 'org.gnome.Nautilus.desktop' },
            { type: 'hold', fingers: 4, command: ['notify-send', 'hi there'] },
            { type: 'pinch', fingers: 5, direction: 'in', action: 'overview' },
            { type: 'swipe', fingers: 3, direction: 'up', action: 'launcher' },
            { type: 'swipe', fingers: 4, direction: 'left', action: 'screenshot', replace: true },
            { type: 'pinch', fingers: 5, direction: 'clockwise', action: 'lock' },
            { type: 'pinch', fingers: 5, direction: 'counterclockwise', app: '../bin/sh' },
            { type: 'pinch', fingers: 6, direction: 'in', action: 'overview', app: 'x.desktop' },
            { type: 'pinch', fingers: 6, direction: 'out', command: [] },
            { type: 'pinch', fingers: 7, direction: 'out', action: 'overview', replace: 'yes' },
        ],
    },
};
const list = readList(cfg);
assert.deepEqual(list.map((i) => i.index), [0, 2, 3, 5, 6]);
assert.deepEqual(list[0].action, { kind: 'shell', value: 'app-grid' });
assert.deepEqual(list[1].action, { kind: 'app', value: 'org.gnome.Nautilus.desktop' });
assert.deepEqual(list[2].shape, { type: 'hold', fingers: 4 });
assert.deepEqual(list[2].action, { kind: 'command', value: ['notify-send', 'hi there'] });
assert.equal(list[3].replace, false);
assert.equal(list[4].replace, true);
assert.deepEqual(readList({}), []);
assert.deepEqual(readList('corrupt'), []);
assert.deepEqual(readList({ gestures: { custom: {} } }), []);
assert.deepEqual(rawList({ gestures: { custom: 3 } }), []);

// Built-in shapes and the notes the page shows.
assert.equal(builtinFor({ type: 'swipe', fingers: 3, direction: 'left' }), 'workspaces');
assert.equal(builtinFor({ type: 'swipe', fingers: 4, direction: 'down' }), 'overview');
assert.equal(builtinFor({ type: 'swipe', fingers: 5, direction: 'down' }), null);
assert.equal(builtinFor({ type: 'pinch', fingers: 4, direction: 'in' }), null);
assert.equal(conflictNote({ type: 'swipe', fingers: 3, direction: 'up' }, false).level, 'inactive');
assert.equal(conflictNote({ type: 'swipe', fingers: 3, direction: 'up' }, true).level, 'replaces');
assert.equal(conflictNote({ type: 'pinch', fingers: 2, direction: 'in' }, false).level, 'apps');
assert.equal(conflictNote({ type: 'pinch', fingers: 5, direction: 'in' }, false), null);

// Words.
assert.equal(describeShape({ type: 'pinch', fingers: 5, direction: 'in' }), 'Five-finger pinch in');
assert.equal(describeShape({ type: 'swipe', fingers: 3, direction: 'left' }), 'Three-finger swipe left');
assert.equal(describeShape({ type: 'pinch', fingers: 4, direction: 'counterclockwise' }), 'Four-finger turn counterclockwise');
assert.equal(describeShape({ type: 'hold', fingers: 4 }), 'Four-finger hold');
assert.equal(describeAction({ kind: 'shell', value: 'app-grid' }), 'App grid');
assert.equal(describeAction({ kind: 'app', value: 'a.desktop' }, () => 'Files'), 'Open Files');
assert.equal(describeAction({ kind: 'app', value: 'a.desktop' }), 'Open a.desktop');
assert.equal(describeAction({ kind: 'command', value: ['notify-send', 'hi there', "it's"] }),
    "Run notify-send 'hi there' 'it'\\''s'");
assert.equal(commandText(['foot', '-e', 'htop']), 'foot -e htop');
assert.equal(new Set(SHELL_ACTIONS.map(([n]) => n)).size, SHELL_ACTIONS.length);

// Entries round-trip through readList.
const entry = makeEntry({ type: 'pinch', fingers: 5, direction: 'out' }, { kind: 'command', value: ['foot'] });
assert.deepEqual(entry, { type: 'pinch', fingers: 5, direction: 'out', command: ['foot'] });
assert.deepEqual(makeEntry({ type: 'hold', fingers: 3, direction: 'up' }, { kind: 'shell', value: 'overview' }, true),
    { type: 'hold', fingers: 3, action: 'overview', replace: true });
assert.deepEqual(actionOf({ action: 'overview', app: 'x' }), null);

// Saving: add at the end, edit in place, and a save of a shape bound
// elsewhere replaces that entry; unreadable entries stay.
const raw = rawList(cfg);
const added = saveEntry(raw, makeEntry({ type: 'swipe', fingers: 5, direction: 'up' }, { kind: 'shell', value: 'overview' }), -1);
assert.equal(added.length, raw.length + 1);
assert.deepEqual(added.at(-1).direction, 'up');
assert.equal(raw.length, 12, 'the input is not changed');
const edited = saveEntry(raw, makeEntry({ type: 'pinch', fingers: 5, direction: 'in' }, { kind: 'shell', value: 'launcher' }), 0);
assert.equal(edited[0].action, 'launcher');
// The second "5-finger pinch in" (index 4, shadowed) goes: the saved one replaces it.
assert.equal(edited.length, raw.length - 1);
assert.ok(edited.includes('junk'));
// A new entry for a bound shape replaces the old one, wherever it was.
const moved = saveEntry(raw, makeEntry({ type: 'hold', fingers: 4 }, { kind: 'shell', value: 'overview' }), -1);
assert.equal(moved.filter((e) => e?.type === 'hold').length, 1);
assert.equal(moved.at(-1).action, 'overview');
assert.deepEqual(saveEntry(undefined, entry, -1), [entry]);
// The compositor reads the first 64 entries: a full list takes no new one,
// but its entries can still be edited, and replacing a bound shape still fits.
const full = Array.from({ length: MAX_GESTURES }, (_, i) =>
    makeEntry({ type: 'hold', fingers: 3 + (i % 8) }, { kind: 'command', value: [`c${i}`] }));
assert.equal(saveEntry(full, makeEntry({ type: 'swipe', fingers: 5, direction: 'up' }, { kind: 'shell', value: 'overview' }), -1), null);
assert.equal(saveEntry(full, makeEntry({ type: 'swipe', fingers: 5, direction: 'up' }, { kind: 'shell', value: 'overview' }), 63).length, MAX_GESTURES);
assert.ok(saveEntry(full, makeEntry({ type: 'hold', fingers: 3 }, { kind: 'shell', value: 'overview' }), -1));
// Removing.
assert.equal(removeEntry(raw, 2).length, raw.length - 1);
assert.equal(removeEntry(raw, 99).length, raw.length);
assert.deepEqual(removeEntry(null, 0), []);

// findShape skips the entry being edited.
assert.equal(findShape(list, { type: 'pinch', fingers: 5, direction: 'in' })?.index, 0);
assert.equal(findShape(list, { type: 'pinch', fingers: 5, direction: 'in' }, 0), null);

// What RecordGesture returns.
assert.deepEqual(parseRecorded('{"type":"pinch","fingers":5,"direction":"in"}'),
    { type: 'pinch', fingers: 5, direction: 'in' });
assert.deepEqual(parseRecorded('{"type":"hold","fingers":3}'), { type: 'hold', fingers: 3 });
assert.equal(parseRecorded(''), null);
assert.equal(parseRecorded('{"type":"hold","fingers":1}'), null);
assert.equal(parseRecorded('not json'), null);
assert.equal(parseRecorded(null), null);

console.log('gestures-model: ok');
