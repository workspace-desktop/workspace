// Headless checks for the shared search field look (search-field.js, no gi imports).
// Run: node desktop/workspace-theme/tests/search-field.test.js
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

import { SEARCH_FIELD_DEFAULTS, searchFieldCss, searchFieldTokens } from '../search-field.js';

const json = JSON.parse(readFileSync(new URL('../search-field.json', import.meta.url), 'utf8'));

{
    // The file and the built-in defaults hold the same values. The Core's
    // Look::default() is checked against the same file in searchfield.rs.
    const t = searchFieldTokens(json);
    const plain = (v) => JSON.parse(JSON.stringify(v));
    for (const [k, v] of Object.entries(SEARCH_FIELD_DEFAULTS)) {
        if (k !== 'light') assert.deepEqual(t[k], plain(v), k);
        assert.deepEqual(json[k], plain(v), `search-field.json ${k}`);
    }
    // The light set: the shared sizes and the light colours.
    const l = searchFieldTokens(json, false);
    for (const [k, v] of Object.entries(SEARCH_FIELD_DEFAULTS.light)) assert.deepEqual(l[k], plain(v), `light ${k}`);
    assert.equal(l.height, SEARCH_FIELD_DEFAULTS.height);
    assert.deepEqual(Object.keys(json.light).sort(), Object.keys(SEARCH_FIELD_DEFAULTS.light).sort());
}
{
    // Light mode never takes the top-level (dark) colours; a broken light set
    // gives the light defaults.
    const t = searchFieldTokens({ height: 40, text: [1, 2, 3], light: { text: [9, 8, 7], fill: 'x' } }, false);
    assert.equal(t.height, 40);
    assert.deepEqual(t.text, [9, 8, 7]);
    assert.deepEqual(t.fill, [...SEARCH_FIELD_DEFAULTS.light.fill]);
    assert.deepEqual(searchFieldTokens({ text: [1, 2, 3], light: 5 }, false).text, [...SEARCH_FIELD_DEFAULTS.light.text]);
    assert.deepEqual(searchFieldTokens(null, false).icon, [...SEARCH_FIELD_DEFAULTS.light.icon]);
    // The light CSS carries the light colours.
    const css = searchFieldCss(searchFieldTokens(json, false));
    assert.match(css, /background: rgba\(255, 255, 255, 0\.7\); color: rgba\(28, 30, 34, 1\);/);
    assert.match(css, /placeholder \{ color: rgba\(84, 88, 96, 1\); opacity: 1; \}/);
}
{
    // A missing file or broken values give the defaults, never a throw.
    for (const raw of [undefined, null, 7, 'x', [], {}]) {
        assert.equal(searchFieldTokens(raw).height, SEARCH_FIELD_DEFAULTS.height);
    }
    const t = searchFieldTokens({ height: -1, radius: 'big', fill: [300, 0, 0], text: [1, 2], icon: [1, 2, 3, 2] });
    assert.equal(t.height, 36);
    assert.equal(t.radius, 18);
    assert.deepEqual(t.fill, [...SEARCH_FIELD_DEFAULTS.fill]);
    assert.deepEqual(t.text, [...SEARCH_FIELD_DEFAULTS.text]);
    assert.deepEqual(t.icon, [...SEARCH_FIELD_DEFAULTS.icon]);
    // A border wider than half the field is clamped, as the Core does.
    assert.equal(searchFieldTokens({ height: 10, borderWidth: 9 }).borderWidth, 5);
    // The result is a copy: editing it leaves the defaults alone.
    searchFieldTokens(null).fill[0] = 0;
    assert.equal(SEARCH_FIELD_DEFAULTS.fill[0], 255);
}
{
    const css = searchFieldCss(json, 'grid-search');
    // The box is the field's height: min-height plus the two border lines.
    assert.match(css, /entry\.grid-search \{ min-height: 34px; padding: 0 11px;/);
    assert.match(css, /border: 1px solid rgba\(255, 255, 255, 0\.08\); border-radius: 18px;/);
    assert.match(css, /background: rgba\(255, 255, 255, 0\.1\); color: rgba\(230, 232, 238, 1\);/);
    assert.match(css, /font-size: 15px; font-weight: 400; border-spacing: 8px;/);
    // No stock focus outline; the accent ring only with a query, 2px from the edge.
    assert.match(css, /:focus-within \{ outline: none; box-shadow: none;/);
    assert.match(css, /\.has-query, entry\.grid-search\.has-query:focus-within \{ border-color: @workspace_accent;/);
    assert.match(css, /box-shadow: inset 0 0 0 1px @workspace_accent;/);
    assert.match(css, /> image \{ color: rgba\(170, 176, 187, 1\); -gtk-icon-size: 16px;/);
    assert.match(css, /placeholder \{ color: rgba\(154, 160, 171, 1\); opacity: 1; \}/);
    // A ring no wider than the border needs no inset shadow.
    assert.match(searchFieldCss({ ...json, ringWidth: 1 }), /border-color: @workspace_accent;\n {2}box-shadow: none; \}/);
    // Braces balance, so one broken rule cannot swallow the next.
    assert.equal((css.match(/\{/g) || []).length, (css.match(/\}/g) || []).length);
}

console.log('search-field: all checks passed');
