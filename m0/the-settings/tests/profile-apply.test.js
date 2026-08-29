// Headless check of the document applyProfile writes (pages/profiles.js
// arrangementToApply): what a profile carries wins whole, what it does not carry
// stays the user's, the personal keys are never taken from a profile, and a
// wallpaper the user chose survives.
//
//   gjs -m the-settings/tests/profile-apply.test.js
import System from 'system';
import { arrangementToApply } from '../pages/profiles.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

const current = {
    version: 1,
    bars: [{ id: 'garden-top' }, { id: 'garden-dash' }],
    wallpaper: { default: '/home/me/pic.png', mode: 'cover', theme: 'dark' },
    shell: { accent: '#ed5b00' },
    layout: { workspacesOnlyOnPrimary: true, maximize: 'workspace' },
    input: { mouse: { speed: 0.4 } },
    desktop: { icons: true },
};
// A shipped preset: bars + how the wallpaper is shown, nothing else.
const preset = { version: 1, bars: [{ id: 'asthma-top' }], wallpaper: { mode: 'fill', theme: 'light' } };
const presetBefore = JSON.stringify(preset);
const out = arrangementToApply(current, preset, 'Asthma');
check('preset bars replace the current bars', JSON.stringify(out.bars) === JSON.stringify(preset.bars));
check('accent survives a preset that carries no shell', out.shell?.accent === '#ed5b00');
check('layout survives', out.layout?.workspacesOnlyOnPrimary === true && out.layout?.maximize === 'workspace');
check('desktop survives', out.desktop?.icons === true);
check('input stays personal', out.input?.mouse?.speed === 0.4);
check('user-owned wallpaper image kept', out.wallpaper?.default === '/home/me/pic.png');
check('preset decides how the picture is shown', out.wallpaper?.mode === 'fill' && out.wallpaper?.theme === 'light');
check('the preset object is not mutated', JSON.stringify(preset) === presetBefore);
check('current is not mutated', current.bars.length === 2 && current.wallpaper.mode === 'cover');

// A saved profile that DOES carry a key owns it whole.
const profile = {
    ...preset,
    shell: { accent: '#3584e4' },
    layout: { maximize: 'plain' },
    input: { mouse: { speed: 0.9 } },
};
const out2 = arrangementToApply(current, profile, 'Work');
check('carried shell wins', out2.shell.accent === '#3584e4');
check('carried layout wins whole, no deep merge',
    out2.layout.maximize === 'plain' && out2.layout.workspacesOnlyOnPrimary === undefined);
check('input is never taken from a profile', out2.input.mouse.speed === 0.4);

// Nothing current: the profile stands alone.
const out3 = arrangementToApply({}, preset, 'Asthma');
check('empty current: the preset applies as-is', out3.wallpaper.mode === 'fill' && out3.shell === undefined);

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all profile-apply checks passed');
