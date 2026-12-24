// Which Labs features show, and what their switches write.
// Run: node --test desktop/workspace-settings/tests/labs.test.js
import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { LAB_IDS, labOn, remembers, setLab } from '../lib/labs.js';

const shown = (doc, placed) => LAB_IDS.filter((id) => labOn(doc, id, placed));

test('the same cases as in the Core', () => {
    for (const { doc, on } of JSON.parse(readFileSync(new URL('./labs-cases.json', import.meta.url))))
        assert.deepEqual(shown(doc), on, JSON.stringify(doc));
    for (const doc of [null, undefined, 'corrupt']) assert.deepEqual(shown(doc), []);
    assert.deepEqual(shown({}, true), ['widgets']);
});

test('a switch turns one feature on and off and keeps its settings', () => {
    const doc = { agentWorkspaces: { count: 3 }, shell: { accent: 'red' } };
    for (const id of LAB_IDS) setLab(doc, id, true);
    assert.deepEqual(shown(doc), LAB_IDS);
    assert.deepEqual(doc.agentWorkspaces, { count: 3, enabled: true });
    assert.equal(doc.voice, undefined, 'Voice needs a model first');
    doc.voice = { enabled: true, model: 'one' };
    for (const id of LAB_IDS) setLab(doc, id, false);
    assert.deepEqual(shown(doc), []);
    assert.deepEqual(doc.voice, { enabled: false, model: 'one' });
    assert.equal(doc.agentWorkspaces.count, 3);
    assert.deepEqual(doc.shell, { accent: 'red' });
});

test('somebody who used Voice before keeps its memory', () => {
    const before = { voice: { enabled: true } };
    assert.ok(remembers(before));
    setLab(before, 'widgets', true);
    assert.ok(remembers(before) && labOn(before, 'voiceMemory'));
    const odd = { voice: { enabled: true }, labs: [] };
    setLab(odd, 'widgets', true);
    assert.ok(remembers(odd) && labOn(odd, 'voiceMemory'));
    const off = { voice: { enabled: true }, voiceMemory: { enabled: false } };
    setLab(off, 'widgets', true);
    assert.equal(off.voiceMemory.enabled, false);
    const fresh = {};
    setLab(fresh, 'voice', true);
    fresh.voice = { enabled: true };
    assert.ok(!remembers(fresh) && !labOn(fresh, 'voiceMemory'));
});
