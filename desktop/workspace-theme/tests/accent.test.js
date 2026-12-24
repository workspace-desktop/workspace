// Headless checks for the text color on the accent (accent.js, no gi imports).
// Run: node desktop/workspace-theme/tests/accent.test.js
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

import { ACCENT_WIDGET_CSS, accentDefinitionsCss, accentForeground } from '../accent.js';

// The Settings swatches that are dark enough for white text.
for (const hex of ['#3584e4', '#2190a4', '#e62d42', '#9141ac', '#3a944a', '#6f8396']) {
    assert.equal(accentForeground(hex), '#ffffff', hex);
}
// Pale ones get black.
for (const hex of ['#f5c211', '#c8e6c9', '#ffffff', '#33d17a']) {
    assert.equal(accentForeground(hex), '#000000', hex);
}
// Anything that is not #rrggbb falls back to white.
for (const bad of [undefined, null, '', '#fff', 'blue', '#12345g', 42]) {
    assert.equal(accentForeground(bad), '#ffffff', String(bad));
}

// The named colors: the accent and its text color, and nothing but a valid hex
// reaches the CSS.
{
    const css = accentDefinitionsCss('#e66100');
    assert.match(css, /@define-color workspace_accent #e66100;/);
    assert.match(css, /@define-color workspace_accent_fg #ffffff;/);
    assert.match(accentDefinitionsCss('#f6d32d'), /@define-color workspace_accent_fg #000000;/);
    for (const bad of ['red; } * { color: red', '#fff', null]) {
        assert.match(accentDefinitionsCss(bad), /@define-color workspace_accent #3584e4;/, String(bad));
    }
}

// A small label needs 4.5:1 even when a white icon would pass at 3:1.
const { accents } = JSON.parse(readFileSync(new URL('../../config/palette.json', import.meta.url)));
for (const hex of [...accents.map(a => a.hex), '#000000', '#ffffff', '#767676', '#777777']) {
    const [r, g, b] = hex.slice(1).match(/../g).map(pair => parseInt(pair, 16) / 255)
        .map(n => n <= 0.04045 ? n / 12.92 : ((n + 0.055) / 1.055) ** 2.4);
    const l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    const text = accentDefinitionsCss(hex).match(/@define-color workspace_accent_text (#[a-f0-9]+);/)[1];
    const contrast = text === '#ffffff' ? 1.05 / (l + 0.05) : (l + 0.05) / 0.05;
    assert.ok(contrast >= 4.5, hex);
}

// The widget rules: GTK's built-in theme paints suggested-action buttons,
// checks and radios with a blue background-image, so every fill must use the
// `background` shorthand, which clears the image. background-color alone left
// workspace-prompt's Confirm button blue.
{
    const rules = ACCENT_WIDGET_CSS.split('\n');
    const fills = rules.filter((r) => /@workspace_accent[;)\s]/.test(r) && /background/.test(r));
    assert.ok(fills.length >= 5);
    for (const r of rules) assert.doesNotMatch(r, /background-color/, r);
    for (const sel of ['switch:checked', 'check:checked', 'radio:checked', 'button.suggested-action',
        'scale > trough > highlight', 'progressbar > trough > progress', 'row:selected']) {
        assert.ok(rules.some((r) => r.includes(sel) && /background: @workspace_accent/.test(r)), sel);
    }
    // Text on an accent fill uses the accent's text color.
    for (const r of rules.filter((x) => /background: @workspace_accent;/.test(x))) {
        if (!/scale|progressbar/.test(r)) assert.match(r, /color: @workspace_accent_fg/, r);
    }
    // Destructive buttons stay the theme's red.
    assert.doesNotMatch(ACCENT_WIDGET_CSS, /destructive/);
    // No literal color: everything follows the named colors, so a theme that
    // sets --workspace-accent changes every rule.
    assert.doesNotMatch(ACCENT_WIDGET_CSS, /#[0-9a-fA-F]{3,6}\b/);
}

console.log('accent: all checks passed');
