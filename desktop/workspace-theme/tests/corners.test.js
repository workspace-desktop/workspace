// A button, row or tile keeps its corners in every state. Choosing one, pressing it
// or pointing at it may change its colors, never `border-radius`, so a rounded box
// cannot turn into a pill. A radius therefore goes on a selector without a state.
// Run: node desktop/workspace-theme/tests/corners.test.js
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';

const DESKTOP = new URL('../../', import.meta.url);
// The states of GTK, and the classes the shell sets on the chosen one of a set.
const STATE = /:(?:checked|hover|active|selected|focus[a-z-]*|disabled)\b|\.(?:on|now|active|current|selected|chosen|open|shot-on)(?![\w-])/;

/** Selectors in `css` that set a corner radius and depend on a state. */
export function stateCorners(css, js = false) {
    const found = [];
    // In a script, a quote or a plus ends the piece of CSS. In CSS both can be in a selector.
    const rule = js ? /([^{};'"`+]+)\{([^{}]*)\}/g : /([^{};]+)\{([^{}]*)\}/g;
    for (const [, selectors, body] of css.replace(/\/\*[\s\S]*?\*\//g, '').matchAll(rule)) {
        if (!/border-(?:[a-z]+-[a-z]+-)?radius\s*:/.test(body)) continue;
        for (const s of selectors.split(/,(?![^(]*\))/)) if (STATE.test(s)) found.push(s.trim().replace(/\s+/g, ' '));
    }
    return found;
}

assert.deepEqual(stateCorners('a, b:checked { border-radius: 9px; }'), ['b:checked']);
assert.deepEqual(stateCorners('b:not(:checked) { color: red; border-top-left-radius: 1px }'), ['b:not(:checked)']);
assert.deepEqual(stateCorners('b:hover { color: red; } b { border-radius: 9px; } .qs-on { border-radius: 1px; }'), []);

assert.deepEqual(stateCorners('b:checked + label { border-radius: 9px; }'), ['b:checked + label']);
assert.deepEqual(stateCorners('b:checked[data-kind="x"] { border-radius: 9px; }'), ['b:checked[data-kind="x"]']);

const files = [];
(function walk(dir) {
    for (const e of readdirSync(dir, { withFileTypes: true })) {
        if (/^(tests|node_modules|target|docs|fleet-delete--.*|delete-me--.*)$/.test(e.name)) continue;
        if (e.isDirectory()) walk(new URL(`${e.name}/`, dir));
        else if (/\.(css|js)$|^presets?.*\.json$/.test(e.name) || /\/presets\/$/.test(dir.pathname)) files.push(new URL(e.name, dir));
    }
})(DESKTOP);
assert.ok(files.length > 100, 'the shell was searched');

const bad = [];
for (const file of files) {
    let text = readFileSync(file, 'utf8');
    if (!text.includes('radius')) continue;
    if (file.pathname.endsWith('.json')) text = JSON.parse(text).theme_css ?? '';
    for (const s of stateCorners(text, file.pathname.endsWith('.js'))) bad.push(`${file.pathname.slice(DESKTOP.pathname.length)}: ${s}`);
}
assert.deepEqual(bad, [], 'corners must not depend on a state: move border-radius to the plain selector');
console.log('corners: all passed');
