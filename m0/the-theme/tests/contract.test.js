// Headless checks for the theme contract (contract.js, no gi imports).
// Run: node m0/the-theme/tests/contract.test.js
import assert from 'node:assert/strict';
import { readFileSync, readdirSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import { POPOVER_CLASSES, TOKENS, propertyAllowed, translateTheme } from '../contract.js';

const squash = (s) => s.replace(/\s+/g, ' ').trim();
const messages = (text) => translateTheme(text).warnings.map((w) => w.message);

{
    // tokens: set in :root, read with var()
    const { css, warnings } = translateTheme(':root { --theshell-surface-tint: #2e3440; }\n.bar-surface { background: var(--theshell-surface-bg); }');
    assert.equal(squash(css), '@define-color theshell_surface_tint #2e3440; .bar-surface { background: @theshell_surface_bg; }');
    assert.deepEqual(warnings, []);
}
{
    // several tokens in one :root, one built from another
    const { css, warnings } = translateTheme(':root {\n  --theshell-panel-tint: #111;\n  --theshell-panel-bg: alpha(var(--theshell-panel-tint), 0.5);\n}');
    assert.equal(squash(css), '@define-color theshell_panel_tint #111; @define-color theshell_panel_bg alpha(@theshell_panel_tint, 0.5);');
    assert.deepEqual(warnings, []);
}
{
    // comments and strings keep their text, a string with an escaped quote too
    const { css } = translateTheme(String.raw`.x { /* var(--theshell-accent) */ color: var(--theshell-accent); --a: "\" var(--theshell-accent)"; }`);
    assert.match(css, /color: @theshell_accent;/);
    assert.ok(css.includes(String.raw`"\" var(--theshell-accent)"`), css);
    assert.ok(!css.includes('/*') || css.includes('/* var(--theshell-accent) */'), css);
}
{
    // a theme's own custom properties stay in :root for the toolkit
    const { css, warnings } = translateTheme(':root { --my-glow: #f00; --theshell-accent: #0f0; }');
    assert.equal(squash(css), '@define-color theshell_accent #0f0; :root { --my-glow: #f00; }');
    assert.deepEqual(warnings, []);
    assert.match(messages(':root { --theshell-nope: #fff; }')[0], /not a documented token/);
    assert.match(messages(':root { color: red; }')[0], /may only set custom properties/);
}
{
    // a token built from the theme's own custom property gets its value written in
    const { css, warnings } = translateTheme(':root { --red: #f00; --deep: shade(var(--red), 0.5); }\n:root { --theshell-surface-tint: var(--deep); --theshell-panel-tint: var(--theshell-surface-tint); }');
    assert.match(squash(css), /@define-color theshell_surface_tint shade\(#f00, 0\.5\);/);
    assert.match(squash(css), /@define-color theshell_panel_tint @theshell_surface_tint;/);
    assert.deepEqual(warnings, []);
    assert.match(messages(':root { --theshell-accent: var(--nowhere); }')[0], /cannot be built from "--nowhere"/);
    assert.match(messages(':root { --a: var(--a); --theshell-accent: var(--a); }')[0], /cannot be built from "--a"/);
    // one that names itself often would double, triple and so on with every level
    const many = `:root { --a: ${'var(--a) '.repeat(60)}; --theshell-accent: var(--a); }`;
    assert.match(messages(many)[0], /cannot be built from "--a"/);
    assert.ok(translateTheme(many).css.length < 10000);
    // a long name is read once, not once from each of its letters
    const start = performance.now();
    translateTheme(`.a { color: ${'x'.repeat(100000)}; }`);
    assert.ok(performance.now() - start < 1000);
}
{
    // rules inside @media are translated too; a token cannot be set there
    const { css, warnings } = translateTheme('@media (prefers-color-scheme: dark) {\n  .theshell-menu { color: var(--theshell-panel-fg); }\n  .x:not(.theshell-menu) { color: red; }\n}\n.y { color: blue; }');
    assert.equal(squash(css), '@media (prefers-color-scheme: dark) { .theshell-menu > contents { color: @theshell_panel_fg; } .x:not(.theshell-menu) { color: red; } } .y { color: blue; }');
    assert.deepEqual(warnings.map((w) => w.message), ['"@media" is outside the theme contract.']);
    assert.match(messages('@media (x) { :root { --theshell-accent: red; } }').join('\n'), /cannot be set inside a conditional block/);
    // a class named only inside :not() does not make the rule a popover rule
    assert.equal(squash(translateTheme('.toast:not(.theshell-menu) { color: red; }').css), '.toast:not(.theshell-menu) { color: red; }');
}
{
    // every token has a named color
    for (const token of TOKENS) {
        const name = token.replace(/-/g, '_');
        assert.equal(squash(translateTheme(`.x { color: var(--${token}); }`).css), `.x { color: @${name}; }`);
    }
}
{
    // a popover class styles the popover body
    for (const cls of POPOVER_CLASSES) {
        const { css, warnings } = translateTheme(`.${cls} { border-radius: 0; }`);
        assert.equal(squash(css), `.${cls} > contents { border-radius: 0; }`);
        assert.deepEqual(warnings, []);
    }
    // a newline or a tab separates compounds as a space does
    assert.equal(translateTheme('.theshell-menu\nbutton { color: red; }').css, '.theshell-menu\nbutton { color: red; }');
    assert.equal(translateTheme('.theshell-menu\tbutton { color: red; }').css, '.theshell-menu\tbutton { color: red; }');
    assert.deepEqual(messages('.theshell-menu\n  popover { color: red; }').length, 1);
    // only as the subject of the selector, and in each selector of a list
    assert.equal(squash(translateTheme('.theshell-menu button:hover { color: red; }').css), '.theshell-menu button:hover { color: red; }');
    assert.equal(
        squash(translateTheme('.theshell-menu, .bar-surface, .quick-settings { color: red; }').css),
        '.theshell-menu > contents, .bar-surface, .quick-settings > contents { color: red; }',
    );
}
{
    // a theme written before the contract loads unchanged, with warnings
    const old =
        '@define-color theshell_surface_tint #20242e;\n' +
        '.bar-surface { background: linear-gradient(to bottom, @theshell_surface_bg, shade(@theshell_surface_bg, 0.7)); }\n' +
        '.theshell-menu > contents { background: @theshell_panel_bg; }\n' +
        'popover.background arrow { -gtk-icon-size: 4px; color: lighter(@theme_bg_color); }\n' +
        'window:backdrop #thing[x] { caret-color: red; }\n';
    const { css, warnings } = translateTheme(old);
    assert.equal(css, old);
    const text = warnings.map((w) => w.message).join('\n');
    assert.match(text, /@define-color theshell_surface_tint" is the old way/);
    assert.match(text, /"@theshell_surface_bg" is the old way/);
    assert.match(text, /names the GTK node "contents"/);
    assert.match(text, /GTK node name "popover"/);
    assert.match(text, /GTK node name "arrow"/);
    assert.match(text, /"-gtk-icon-size" is a GTK-only property/);
    assert.match(text, /"lighter\(\)" is outside/);
    assert.match(text, /"@theme_bg_color" is a GTK named color/);
    assert.match(text, /":backdrop"/);
    assert.match(text, /id or attribute selector/);
    assert.match(text, /"caret-color" is outside/);
    // each message once, with the line it first appeared on
    assert.equal(new Set(warnings.map((w) => w.message)).size, warnings.length);
    assert.equal(warnings.find((w) => /GTK node "contents"/.test(w.message)).line, 3);
}
{
    // comments, strings and odd input never throw and never lose text
    const tricky = '/* a { b } */\n.x { font-family: "a;b{c}"; color: red }\n.y:not(.z) { color: blue; }\n';
    assert.equal(translateTheme(tricky).css, tricky);
    assert.deepEqual(translateTheme(tricky).warnings, []);
    for (const broken of ['', '.x {', '}', '.x { color: red; } }', '@media (x) { .a { color: red; } }', '/* open', '.a "open { }', 'junk;', null, 7]) {
        const { css } = translateTheme(broken);
        assert.equal(css, typeof broken === 'string' ? broken : '');
    }
    assert.match(messages('@import url("x.css");')[0], /"@import" is outside/);
    assert.match(messages('.x { color: var(--theshell-accent, red); }')[0], /has a fallback/);
}
{
    // translated rules keep their line numbers
    const src = ':root {\n  --theshell-surface-tint: #111;\n  --theshell-panel-tint: #222;\n}\n.bad { color: lighter(red); }';
    const { css, warnings } = translateTheme(src);
    assert.equal(css.split('\n').length, src.split('\n').length);
    assert.equal(css.split('\n')[4], '.bad { color: lighter(red); }');
    assert.equal(warnings[0].line, 5);
}
{
    // at most 20 warnings
    const many = Array.from({ length: 40 }, (_, i) => `.x { prop-${i}: 1; }`).join('\n');
    assert.equal(translateTheme(many).warnings.length, 20);
}
{
    assert.ok(propertyAllowed('border-top-color') && propertyAllowed('padding-left') && propertyAllowed('--mine'));
    assert.ok(!propertyAllowed('-gtk-icon-size') && !propertyAllowed('border-spacing'));
}
{
    const adaptive = ':root { --theshell-panel-tint: light-dark(#ffffff, #101010); }';
    assert.equal(translateTheme(adaptive).css, '@define-color theshell_panel_tint #ffffff;');
    assert.equal(translateTheme(adaptive, true).css, '@define-color theshell_panel_tint #101010;');
    const clear = '.x { background: light-dark(#ffffff80, #10101000); }';
    assert.equal(translateTheme(clear).css, '.x { background: #ffffff80; }');
    assert.equal(translateTheme(clear, true).css, '.x { background: #10101000; }');
    assert.deepEqual(messages(':root { --theshell-arrow-bg: var(--theshell-panel-glass); }'), []);
    const literal = '/* light-dark(#123456, #ffffff) */ .x { font-family: "light-dark(#333333, #eeeeee)"; }';
    assert.equal(translateTheme(literal, true).css, literal);
    assert.deepEqual(messages('.qs-pill:active { transform: translateY(1px); }'), []);
    assert.equal(translateTheme('switch .switch-thumb { color: red; }').css, 'switch slider { color: red; }');
    assert.equal(translateTheme('.switch-thumb { color: red; }').css, '.switch-thumb { color: red; }');
    const scale = '.quick-settings scale .scale-track, .settings-card scale .scale-fill, scale .scale-thumb { color: red; }';
    assert.equal(translateTheme(scale).css,
        '.quick-settings scale trough, .settings-card scale trough > highlight, scale trough > slider { color: red; }');
    assert.deepEqual(messages(scale), []);
    assert.equal(translateTheme('.scale-fill { color: red; }').css, '.scale-fill { color: red; }');
    for (const [from, to] of [
        ['switch:checked .switch-thumb', 'switch:checked slider'],
        ['.x switch > .switch-thumb:hover', '.x switch > slider:hover'],
        ['scale .scale-thumb:hover', 'scale trough > slider:hover'],
        ['scale:not(:disabled) > .scale-fill', 'scale:not(:disabled) > trough > highlight'],
        ['switch .scale-thumb', 'switch .scale-thumb'],
        ['.toast:not(.theshell-menu:not(:hover))', '.toast:not(.theshell-menu:not(:hover))'],
    ]) assert.equal(translateTheme(`${from} { color: red; }`).css, `${to} { color: red; }`);
    // Comments may stand anywhere in a selector and in var(), and stay where they are.
    for (const [from, to] of [
        ['scale /* handle */ .scale-thumb', 'scale /* handle */ trough > slider'],
        ['scale /* a */ > /* b */ .scale-fill /* c */', 'scale /* a */ > /* b */ trough > highlight /* c */'],
        ['switch/* .switch-thumb */:checked\n.switch-thumb/* d */:hover', 'switch/* .switch-thumb */:checked\nslider/* d */:hover'],
        ['/* " */ scale .scale-track/**/', '/* " */ scale trough/**/'],
        ['label+scale .scale-thumb', 'label+scale trough > slider'],
        ['.theshell-menu/* e */:hover', '.theshell-menu/* e */:hover > contents'],
    ]) {
        const { css, warnings } = translateTheme(`.a, ${from} { color: red; }`);
        assert.equal(css, `.a, ${to} { color: red; }`);
        assert.deepEqual(warnings, []);
    }
    const tint = (value) => translateTheme(`.x { color: ${value}; }\n.y { color: blue; }`).css;
    assert.equal(tint('var( /* a */ --theshell-accent /* b */ )'), '.x { color: @theshell_accent; }\n.y { color: blue; }');
    assert.equal(tint('VAR(--theshell-accent)'), '.x { color: @theshell_accent; }\n.y { color: blue; }');
    assert.equal(tint('var(\n--theshell-accent\n)'), '.x { color: @theshell_accent\n\n; }\n.y { color: blue; }');
    // An escaped line break continues a string, and an escaped quote starts none.
    for (const brk of ['\n', '\r\n']) {
        const font = `.x { font-family: "Some \\${brk}Font; } var(--theshell-text)"; }\n`;
        const { css, warnings } = translateTheme(`${font}:root { --theshell-accent: #123456; }\n.y { color: var(--theshell-accent); }`);
        assert.equal(css, `${font}@define-color theshell_accent #123456;\n.y { color: @theshell_accent; }`);
        assert.deepEqual(warnings, []);
    }
    assert.equal(translateTheme('.a\\"b { color: red; } scale .scale-track { color: red; }').css, '.a\\"b { color: red; } scale trough { color: red; }');
    // The time grows with the length of a damaged file, not with its square.
    const start = Date.now();
    for (const [head, row, tail] of [
        ['.x { color: var(', '/**/', '; }'], ['.x { color: red; ', '/* ', ''], ['.x { color: ', '\\"', '; }'],
        ['.x', ':not(', `${')'.repeat(200000)} { color: red; }`], ['.x', ':a', ' { color: red; }'],
    ]) translateTheme(head + row.repeat(200000) + tail);
    assert.ok(Date.now() - start < 8000, `took ${Date.now() - start} ms`);
    const quoted = '.x { font-family: "var(--theshell-accent)"; }';
    assert.equal(translateTheme(quoted).css, quoted);
}
{
    // the shipped themes stay inside the contract
    const config = join(dirname(fileURLToPath(import.meta.url)), '..', '..', 'config');
    const files = [join(config, 'theme.example.css'), ...readdirSync(join(config, 'themes')).map((f) => join(config, 'themes', f))];
    assert.ok(files.length >= 7);
    for (const file of files) for (const dark of [false, true]) {
        const { css, warnings } = translateTheme(readFileSync(file, 'utf8'), dark);
        assert.doesNotMatch(css, /light-dark\(/, file);
        assert.deepEqual(warnings, [], file);
        assert.ok(!css.includes('var(--theshell-') && !css.includes(':root'), file);
    }
}
{
    // so does the theme CSS the shipped presets carry
    const presets = join(dirname(fileURLToPath(import.meta.url)), '..', '..', 'config', 'presets');
    let checked = 0;
    for (const name of readdirSync(presets).filter((f) => f.endsWith('.json'))) {
        const css = JSON.parse(readFileSync(join(presets, name), 'utf8')).theme_css;
        if (typeof css !== 'string') continue;
        assert.deepEqual(translateTheme(css).warnings, [], name);
        checked++;
    }
    assert.ok(checked >= 4);
}
console.log('contract.test.js: ok');
