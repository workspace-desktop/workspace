// The shell's own style sheets name the accent (@theshell_accent) instead of a
// literal blue, so `shell.accent` and a theme's --theshell-accent reach them.
// Run: node m0/the-theme/tests/accent-sources.test.js
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const m0 = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const FILES = [
    'the-bar/bar.js',
    'the-bar/extensions/taskbar@theshell/extension.js',
    'the-bar/extensions/pinned-dock@theshell/extension.js',
    'the-settings/style.css',
    'the-grid/grid.js',
    'tools/workspace-monitor/style.css',
];
// GNOME's blue and its hover shade, the older blues the bar and grid used, and
// the orange Workspace Monitor had hardcoded.
const LITERAL = /#3584e4|#4a90e[89]|rgba?\(\s*80,\s*110,\s*255|rgba?\(\s*120,\s*140,\s*255|#ed5b00/i;
for (const f of FILES) {
    const lines = readFileSync(join(m0, f), 'utf8').split('\n');
    lines.forEach((line, i) => assert.doesNotMatch(line, LITERAL, `${f}:${i + 1}`));
}
console.log('accent-sources: all checks passed');
