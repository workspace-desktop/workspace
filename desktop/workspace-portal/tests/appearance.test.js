// Headless checks for what workspace-portal hands apps about the shell's look
// (appearance.js, no gi imports).
// Run: node desktop/workspace-portal/tests/appearance.test.js
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

import {
    DEFAULT_ACCENT, GNOME_ACCENTS, appStyleSwitches, appearanceNamespace, cursorSettings, gnomeWrites, namespaceWanted,
    nearestGnomeAccent, parseHex, portalColorScheme, portalRgb, shellAppearance, syncNeeded, unsetValue,
} from '../appearance.js';
import { shellForTheme } from '../../workspace-theme/accent.js';

const tree = join(dirname(fileURLToPath(import.meta.url)), '..', '..');

assert.deepEqual(cursorSettings('macOS-White', '32'), {
    'cursor-theme': ['s', 'macOS-White'], 'cursor-size': ['i', 32],
});
assert.deepEqual(cursorSettings(null, null), {});
assert.deepEqual(cursorSettings('../theme', '24px'), {});
assert.deepEqual(cursorSettings('..', '7'), {});
assert.deepEqual(cursorSettings('', '257'), {});
assert.deepEqual(cursorSettings('Adwaita', null), { 'cursor-theme': ['s', 'Adwaita'] });

// Every color the Settings palette offers is one of GNOME's accents, and maps to
// its own name exactly.
{
    const palette = JSON.parse(readFileSync(join(tree, 'config', 'palette.json'), 'utf8')).accents;
    assert.ok(palette.length >= 9);
    for (const { name, hex } of palette) {
        assert.equal(nearestGnomeAccent(hex), name.toLowerCase(), `${name} ${hex}`);
    }
    for (const [name, hex] of Object.entries(GNOME_ACCENTS)) assert.equal(nearestGnomeAccent(hex), name);
    // Case and spaces do not matter.
    assert.equal(nearestGnomeAccent('  #ED5B00 '), 'orange');
}

// Custom colors go to the named accent with the nearest hue; greys go to slate.
{
    const cases = {
        '#a0c4ff': 'blue', '#1a237e': 'blue', '#99c1f1': 'blue', '#62a0ea': 'blue',
        '#e66100': 'orange', '#8b4513': 'orange',
        '#f6d32d': 'yellow',
        '#33d17a': 'green', '#26a269': 'green',
        '#00ffff': 'teal',
        '#a51d2d': 'red',
        '#ff69b4': 'pink',
        '#c061cb': 'purple', '#613583': 'purple',
        '#808080': 'slate', '#ffffff': 'slate', '#000000': 'slate', '#dddddd': 'slate',
    };
    for (const [hex, name] of Object.entries(cases)) assert.equal(nearestGnomeAccent(hex), name, hex);
}

// Nothing but #rrggbb is a color.
for (const bad of [undefined, null, '', '#fff', 'blue', '#12345g', 42, '#3584e4; drop', ['#3584e4']]) {
    assert.equal(parseHex(bad), null, String(bad));
    assert.equal(nearestGnomeAccent(bad), null, String(bad));
}

// The portal's accent triple.
{
    assert.deepEqual(portalRgb('#ff0000'), [1, 0, 0]);
    assert.deepEqual(portalRgb('#000000'), [0, 0, 0]);
    const [r, g, b] = portalRgb('#ed5b00');
    assert.ok(Math.abs(r - 237 / 255) < 1e-9 && Math.abs(g - 91 / 255) < 1e-9 && b === 0);
    assert.deepEqual(portalRgb('not a color'), portalRgb(DEFAULT_ACCENT));
}

// What the config asks for: the sync is on unless it is exactly false, and the
// accent is always a valid color.
{
    assert.deepEqual(shellAppearance(null), { sync: true, accent: DEFAULT_ACCENT, chosen: false });
    assert.deepEqual(shellAppearance([]), { sync: true, accent: DEFAULT_ACCENT, chosen: false });
    assert.deepEqual(shellAppearance({ shell: 'x' }), { sync: true, accent: DEFAULT_ACCENT, chosen: false });
    assert.deepEqual(shellAppearance({ shell: { accent: '#ED5B00' } }), { sync: true, accent: '#ed5b00', chosen: true });
    assert.deepEqual(shellAppearance({ shell: { accent: 'red' } }), { sync: true, accent: DEFAULT_ACCENT, chosen: false });
    assert.equal(shellAppearance({ shell: { applyAppearanceToApps: false } }).sync, false);
    for (const notFalse of [true, 0, '', null, 'false', undefined]) {
        assert.equal(shellAppearance({ shell: { applyAppearanceToApps: notFalse } }).sync, true, String(notFalse));
    }
}

// GNOME settings writes: only a key that differs, only a key the schema has,
// nothing with the sync off.
{
    const keys = ['accent-color', 'color-scheme', 'font-name'];
    const orange = shellAppearance({ shell: { accent: '#ed5b00' } });
    assert.deepEqual(gnomeWrites(orange, { 'accent-color': 'blue' }, keys), [['accent-color', 'orange']]);
    assert.deepEqual(gnomeWrites(orange, { 'accent-color': 'blue' }, new Set(keys)), [['accent-color', 'orange']]);
    // Already in line: no write, so a second pass after our own write is a no-op
    // and the change signal it causes cannot start another write.
    assert.deepEqual(gnomeWrites(orange, { 'accent-color': 'orange' }, keys), []);
    // A custom color writes its nearest name.
    assert.deepEqual(
        gnomeWrites(shellAppearance({ shell: { accent: '#a0c4ff' } }), { 'accent-color': 'slate' }, keys),
        [['accent-color', 'blue']]);
    // GNOME before 47 has no accent-color key.
    assert.deepEqual(gnomeWrites(orange, {}, ['color-scheme']), []);
    assert.deepEqual(gnomeWrites(orange, {}, null), []);
    // The off switch.
    const off = shellAppearance({ shell: { accent: '#ed5b00', applyAppearanceToApps: false } });
    assert.deepEqual(gnomeWrites(off, { 'accent-color': 'blue' }, keys), []);
    assert.deepEqual(gnomeWrites(null, { 'accent-color': 'blue' }, keys), []);
    // The writes never touch the keys the Settings app owns in GNOME settings.
    for (const [k] of gnomeWrites(orange, { 'accent-color': 'red' }, keys)) {
        assert.ok(!['color-scheme', 'font-name'].includes(k), k);
    }
}

// When GNOME settings hear from the shell: at start once an accent is picked, and
// when the accent's GNOME name or the switch changes. Not for an unrelated config save, so a GNOME
// accent set by hand stays until the shell's own accent changes.
{
    const look = (accent, applyAppearanceToApps) => shellAppearance({ shell: { accent, applyAppearanceToApps } });
    assert.equal(syncNeeded(null, look('#ed5b00')), true);
    // Nobody chose an accent yet, so GNOME keeps its own. Going back to the
    // default from a chosen one is a change like any other.
    assert.equal(syncNeeded(null, look(undefined)), false);
    assert.equal(syncNeeded(null, shellAppearance(null)), false);
    assert.equal(syncNeeded(null, look('no color')), false);
    assert.equal(syncNeeded(look('#ed5b00'), look(undefined)), true);
    // Picked, but the switch is off: gnomeWrites writes nothing until it goes on.
    assert.equal(syncNeeded(null, look('#ed5b00', false)), true);
    assert.equal(syncNeeded(look('#ed5b00'), look('#ed5b00')), false);
    assert.equal(syncNeeded(look('#ed5b00'), look('#e66100')), false); // still orange
    assert.equal(syncNeeded(look('#ed5b00'), look('#9141ac')), true);
    assert.equal(syncNeeded(look('#ed5b00', false), look('#ed5b00')), true); // switched back on
    assert.equal(syncNeeded(look('#ed5b00'), look('#ed5b00', false)), true); // off: gnomeWrites then writes nothing
    assert.equal(syncNeeded(look('#ed5b00'), null), false);
    // A theme's accent goes to apps. Without a picked one, trying it leaves GNOME's key alone.
    const olive = (accent) => shellAppearance({ shell: shellForTheme(accent ? { accent } : {}, '#68783a') });
    assert.equal(olive().accent, '#68783a');
    assert.equal(syncNeeded(null, olive()), false);
    assert.equal(syncNeeded(look(undefined), olive()), false);
    assert.equal(syncNeeded(olive(), look(undefined)), false);
    assert.equal(syncNeeded(look('#ed5b00'), olive('#ed5b00')), true);
    assert.equal(syncNeeded(olive('#ed5b00'), look('#ed5b00')), true);
}

// The color scheme as the portal's number.
assert.equal(portalColorScheme('prefer-dark'), 1);
assert.equal(portalColorScheme('prefer-light'), 2);
assert.equal(portalColorScheme('default'), 0);
assert.equal(portalColorScheme(undefined), 1);

// org.freedesktop.appearance.
{
    const on = shellAppearance({ shell: { accent: '#ed5b00' } });
    const gnome = { colorScheme: 'default', accentColor: 'purple', highContrast: true, enableAnimations: false };
    const ns = appearanceNamespace(on, gnome);
    assert.deepEqual(ns['color-scheme'], ['u', 0]);
    assert.deepEqual(ns.contrast, ['u', 1]);
    assert.deepEqual(ns['reduced-motion'], ['u', 1]);
    // Sync on: the shell's exact color, not GNOME's purple.
    assert.deepEqual(ns['accent-color'], ['(ddd)', portalRgb('#ed5b00')]);

    // Sync off: GNOME settings speak for themselves.
    const off = shellAppearance({ shell: { accent: '#ed5b00', applyAppearanceToApps: false } });
    assert.deepEqual(appearanceNamespace(off, gnome)['accent-color'], ['(ddd)', portalRgb(GNOME_ACCENTS.purple)]);
    assert.equal(appearanceNamespace(off, { accentColor: 'chartreuse' })['accent-color'], undefined);
    assert.equal(appearanceNamespace(off, {})['accent-color'], undefined);

    // Defaults: dark, normal contrast, animations on.
    const bare = appearanceNamespace(on, {});
    assert.deepEqual(bare['color-scheme'], ['u', 1]);
    assert.deepEqual(bare.contrast, ['u', 0]);
    assert.deepEqual(bare['reduced-motion'], ['u', 0]);
}

// The styles for other apps are off unless the switch is exactly true.
for (const config of [null, {}, { shell: [] }, { shell: { styleGtkApps: 'yes', styleQtApps: 1 } }])
    assert.deepEqual(appStyleSwitches(config), { gtk: false, qt: false });
assert.deepEqual(appStyleSwitches({ shell: { styleQtApps: true } }), { gtk: false, qt: true });

// The accent's "unset" value is outside 0..1, as the portal spec reads it.
{
    const [sig, rgb] = unsetValue('org.freedesktop.appearance', 'accent-color');
    assert.equal(sig, '(ddd)');
    assert.ok(rgb.every((c) => c < 0 || c > 1));
    assert.equal(unsetValue('org.freedesktop.appearance', 'color-scheme'), null);
    assert.equal(unsetValue('org.gnome.desktop.interface', 'accent-color'), null);
}

// ReadAll namespace matching.
{
    const ns = 'org.freedesktop.appearance';
    assert.ok(namespaceWanted([], ns));
    assert.ok(namespaceWanted(undefined, ns));
    assert.ok(namespaceWanted([''], ns));
    assert.ok(namespaceWanted([ns], ns));
    assert.ok(namespaceWanted(['org.freedesktop'], ns));
    assert.ok(namespaceWanted(['org.freedesktop.*'], ns));
    assert.ok(namespaceWanted(['org.gnome.*'], 'org.gnome.desktop.interface'));
    assert.ok(namespaceWanted(['org.gnome.desktop.*'], 'org.gnome.desktop.wm.preferences'));
    assert.ok(!namespaceWanted(['org.gnome.*'], ns));
    assert.ok(!namespaceWanted(['org.freedesktop.appear'], ns));
    assert.ok(!namespaceWanted(['org.kde.kdeglobals.General'], ns));
    assert.ok(!namespaceWanted([42], ns));
}

console.log('appearance: all checks passed');
