import { test } from 'node:test';
import assert from 'node:assert/strict';
import { pathTip, wrapTip } from '../tooltip.js';

const longest = (text) => Math.max(...text.split(/[\s​]/).map((w) => Array.from(w).length));
const shown = (text) => text.replaceAll('​', '');

test('short words stay as they are', () => {
    assert.equal(wrapTip('Night light is off. Click to turn on.'), 'Night light is off. Click to turn on.');
    assert.equal(wrapTip(null), '');
});

test('a long path can wrap and still reads the same', () => {
    const path = '/home/someone/Pictures/a-folder-without-any-space/' + 'x'.repeat(95) + '.webp';
    assert.equal(shown(wrapTip(path)), path);
    assert.ok(longest(wrapTip(path)) <= 30);
    assert.ok(wrapTip(path).includes('/​'), 'it wraps after a slash first');
});

test('characters outside the basic plane stay whole', () => {
    const name = '🌄'.repeat(40);
    assert.equal(shown(wrapTip(name)), name);
    assert.ok(!/[\ud800-\udbff]​/.test(wrapTip(name)));
});

test('a file shows its name, then its folder', () => {
    assert.equal(shown(pathTip('/home/me/Pictures/lake.webp', '/home/me')), 'lake.webp\n~/Pictures');
    assert.equal(shown(pathTip('/home/me/lake.webp', '/home/me')), 'lake.webp\n~');
    assert.equal(shown(pathTip('/home/meadow/lake.webp', '/home/me')), 'lake.webp\n/home/meadow');
    assert.equal(shown(pathTip('/lake.webp')), 'lake.webp\n/');
    assert.equal(shown(pathTip('lake.webp')), 'lake.webp');
});
