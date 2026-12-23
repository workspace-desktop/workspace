// The words and choices of the /tmp card. Run with node --test tests/tmp-folder.test.js
import test from 'node:test';
import assert from 'node:assert/strict';
import { AGES, ageIndex, choices, moveText, placeDetail, selected, shares } from '../lib/tmp-folder.js';

const size = (n) => `${n} B`;
const status = (o = {}) => ({ now: { kind: 'system' }, next: { kind: 'system' }, by: 'system', restart: false, space: { total: 100, free: 40 },
    drives: [{ path: '/mnt/scratch', problem: null }, { path: '/mnt/share', problem: 'others can change it' }], clean: 10, ...o });
const picked = (s) => { const list = choices(s); return list[selected(s, list)]; };

test('only drives that can hold it are offered', () => {
    assert.deepEqual(choices(status()).map((c) => c.id), ['system', 'memory', 'drive:/mnt/scratch']);
});

test('a folder that fstab put on a drive counts as that drive', () => {
    const place = { kind: 'drive', path: '/mnt/scratch/tmp' };
    const s = status({ now: place, next: place, by: 'fstab' });
    assert.equal(picked(s).id, 'drive:/mnt/scratch');
    assert.equal(placeDetail(s, size), 'In /mnt/scratch/tmp now, with 40 B free. A line in /etc/fstab sets this.');
});

test('a place nobody can choose here still shows, and choosing it does nothing', () => {
    const s = status({ next: { kind: 'drive', path: '/mnt/scratch2/tmp' }, by: 'fstab' });
    assert.deepEqual([picked(s).id, picked(s).label, picked(s).args], ['own', 'In /mnt/scratch2/tmp', null]);
    assert.equal(picked(status({ next: { kind: 'other', path: null } })).label, 'Somewhere else');
    assert.equal(picked(status({ next: { kind: 'memory', percent: null } })).id, 'memory');
});

test('memory says what it costs', () => {
    assert.match(placeDetail(status({ now: { kind: 'memory' } }), size), /at most 100 B. A restart deletes everything/);
    assert.match(moveText(choices(status())[1]), /takes memory away.*after a restart/);
    assert.match(moveText(choices(status())[2]), /\/mnt\/scratch\/workspace-tmp/);
    assert.deepEqual([shares(50), shares(null), shares(40)], [[25, 50, 75], [25, 50, 75], [25, 40, 50, 75]]);
});

test('the days from the rule', () => {
    assert.deepEqual([AGES[ageIndex(10)][1], AGES[ageIndex(0)][1], ageIndex(5), ageIndex(null)], ['After 10 days', 'Never', -1, -1]);
});
