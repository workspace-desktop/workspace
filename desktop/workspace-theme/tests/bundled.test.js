// An unedited copy of a bundled theme is recognised, an edited one never is.
// Run: node desktop/workspace-theme/tests/bundled.test.js
import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readFileSync, readdirSync } from 'node:fs';

import { BUNDLED, bundledThemeFile } from '../bundled.js';

const config = new URL('../../config/', import.meta.url);
const sha256 = (text) => createHash('sha256').update(text).digest('hex');

const shipped = ['theme.example.css', ...readdirSync(new URL('themes/', config)).map((f) => `themes/${f}`)];
assert.deepEqual(Object.keys(BUNDLED).sort(), shipped.sort(), 'every bundled theme has a list');
for (const file of shipped) {
    const text = readFileSync(new URL(file, config), 'utf8');
    assert.equal(bundledThemeFile(text, sha256), file,
        `${file} changed: add '${sha256(text)}' to the end of its list in bundled.js and keep the others`);
    assert.equal(bundledThemeFile(`${text}/* mine */\n`, sha256), null, `an edited ${file} stays as it is`);
}
const all = Object.values(BUNDLED).flat();
assert.equal(new Set(all).size, all.length, 'no version belongs to two themes');
for (const sum of all) assert.match(sum, /^[0-9a-f]{64}$/);
// The Workspace preset carries the theme as it ships, so applying the preset
// gives the same theme.css as picking the theme.
const preset = JSON.parse(readFileSync(new URL('presets/workspace-2.json', config), 'utf8'));
assert.ok(preset.theme_css === readFileSync(new URL('themes/workspace.css', config), 'utf8'),
    'presets/workspace-2.json theme_css must equal themes/workspace.css');
// So does Experience with Meadow. Olive and Silver differ from Meadow in the palette only.
const theme = (name) => readFileSync(new URL(`themes/${name}.css`, config), 'utf8');
const experience = JSON.parse(readFileSync(new URL('presets/experience.json', config), 'utf8'));
assert.ok(experience.theme_css === theme('meadow'), 'presets/experience.json theme_css must equal themes/meadow.css');
const rules = (name) => theme(name).slice(theme(name).indexOf('\n}\n'));
for (const name of ['olive', 'silver']) assert.ok(rules(name) === rules('meadow'), `${name}.css has the rules of meadow.css`);
assert.equal(bundledThemeFile('', sha256), null);
assert.equal(bundledThemeFile('window { color: red; }', sha256), null);

console.log('bundled: all passed');
