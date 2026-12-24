// Headless checks for the text of the optional app styles (app-styles.js, no
// gi imports).
// Run: node desktop/workspace-theme/tests/app-styles.test.js
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';

import {
    appPalette, contrast, gtk3Css, gtkRow, libadwaitaCss, mixHex, qt6ctConf, qtColors, qtRow,
} from '../app-styles.js';

const theme = (name) => readFileSync(fileURLToPath(new URL(`../../config/themes/${name}.css`, import.meta.url)), 'utf8');

assert.equal(mixHex('#000000', '#ffffff', 0.5), '#808080');
assert.ok(Math.abs(contrast('#000000', '#ffffff') - 21) < 0.01);

// Every theme in both schemes with a light, a dark and a loud accent: the text
// an app draws must read on what it draws it on.
const themes = readdirSync(fileURLToPath(new URL('../../config/themes', import.meta.url))).map((f) => f.replace('.css', ''));
const middle = ['#777777', '#6a6a6a']; // too dark for dark text, too light for white
for (const name of [null, ...middle, ...themes]) {
    const themeCss = middle.includes(name) ? `:root { --workspace-panel-tint: ${name}; }` : name ? theme(name) : '';
    for (const dark of [false, true]) {
        for (const accent of ['#3584e4', '#ed5b00', '#f6d32d', '#1a1a1a']) {
            const p = appPalette({ themeCss, dark, accent });
            const where = `${name} ${dark ? 'dark' : 'light'} ${accent}`;
            for (const bg of ['bg', 'view', 'header', 'sidebar', 'card', 'popover', 'button'])
                assert.ok(contrast(p.fg, p[bg]) >= 4.5, `${where}: text on ${bg} is ${contrast(p.fg, p[bg])}`);
            assert.ok(contrast(p.accentFg, p.accent) >= 3, `${where}: text on the accent`);
            assert.ok(contrast(p.accentText, p.bg) >= 4.5, `${where}: accent text`);
            assert.ok(contrast(p.muted, p.bg) >= 4.5, `${where}: muted text`);
            assert.ok((contrast(p.bg, '#000000') < 4) === dark, `${where}: the background fits the scheme`);
        }
    }
}

// A broken theme file or accent gives the stock colors, never a broken file.
{
    const p = appPalette({ themeCss: '}}} nonsense {', dark: true, accent: 'url(x)' });
    assert.equal(p.accent, '#3584e4');
    assert.equal(p.bg, '#222226');
}

assert.equal(appPalette({ themeCss: ':root { --workspace-accent: #112233; }\n:root { --workspace-accent: #AABBCC; }' }).accent, '#aabbcc');
// One token can take the color of another, but not of itself.
assert.deepEqual(
    appPalette({ themeCss: ':root { --workspace-panel-tint: #123456; --workspace-accent: var(--workspace-panel-tint); }', dark: true }),
    appPalette({ themeCss: ':root { --workspace-panel-tint: #123456; --workspace-accent: #123456; }', dark: true }));
assert.equal(appPalette({ themeCss: ':root { --workspace-accent: var(--workspace-accent); }' }).accent, '#3584e4');

// libadwaita gets both schemes, and nothing that reaches a window without it.
{
    const light = appPalette({ themeCss: theme('workspace'), dark: false });
    const dark = appPalette({ themeCss: theme('workspace'), dark: true });
    const css = libadwaitaCss(light, dark);
    assert.match(css, /prefers-color-scheme: light/);
    assert.match(css, /prefers-color-scheme: dark/);
    for (const m of css.matchAll(/^([^@\n{}][^{\n]*)\{/gm)) {
        for (const selector of m[1].split(','))
            assert.match(selector.trim(), /^(:root|toolbarview\b.*)$/, `unscoped: ${selector}`);
    }
    for (const text of [css, gtk3Css(dark, 'x.css'), qtColors(dark)]) assert.doesNotMatch(text, /undefined|NaN|null/);
    assert.ok(gtk3Css(dark, 'file:///x.css').startsWith('@import url("file:///x.css");'));
}

// The Workspace theme is glass with small corners, also in a copy edited while
// it was still called Bouncepad.
{
    const now = appPalette({ themeCss: theme('workspace'), dark: true });
    const before = appPalette({ themeCss: theme('workspace').replace(/^\/\* Workspace\./, '/* Bouncepad.'), dark: true });
    assert.ok(now.glass && before.glass);
    assert.equal(now.radius, 9);
    assert.equal(before.radius, 9);
    assert.equal(appPalette({ themeCss: theme('garden'), dark: true }).glass, false);
}

// Qt reads 22 colors per state, in #aarrggbb.
for (const line of qtColors(appPalette({ dark: true })).split('\n').filter((l) => l.includes('='))) {
    const list = line.split('=')[1].split(', ');
    assert.equal(list.length, 22);
    for (const c of list) assert.match(c, /^#ff[0-9a-f]{6}$/);
}
assert.match(qt6ctConf('/a/b.conf'), /^color_scheme_path=\/a\/b\.conf$/m);

assert.equal(qt6ctConf('/c', { font: { family: 'A"\n[x],B', size: 11 }, icons: 'Papirus\nstyle=x' }),
    '[Appearance]\ncolor_scheme_path=/c\ncustom_palette=true\nicon_theme=Papirusstylex\nstandard_dialogs=default\nstyle=Fusion\n'
    + '\n[Fonts]\ngeneral="AxB,11"\n');
assert.ok(!qt6ctConf('/c', { font: { family: '""', size: 11 } }).includes('[Fonts]'));

// The rows: free, partly kept, and blocked with a reason.
const free = { gtk4: false, gtk3: '', qt: '' };
assert.equal(gtkRow(free).blocked, false);
assert.match(gtkRow(free).text, /may look wrong.*Flatpak/);
assert.equal(gtkRow({ ...free, gtk4: true }).blocked, false);
assert.match(gtkRow({ ...free, gtk4: true }).text, /gtk-4\.0\/gtk\.css stays/);
assert.match(gtkRow({ ...free, gtk3: 'settings' }).text, /gtk-3\.0\/settings\.ini stays/);
assert.equal(gtkRow({ ...free, gtk4: true, gtk3: 'settings' }).blocked, true);
assert.equal(gtkRow({ ...free, gtk3: 'folder' }).blocked, true);
assert.match(gtkRow(free, { highContrast: true }).text, /High contrast/);
assert.equal(qtRow(free).blocked, false);
for (const qt of ['missing', 'conf', 'env', 'kvantum']) assert.equal(qtRow({ ...free, qt }).blocked, true);

console.log('app-styles: ok');
