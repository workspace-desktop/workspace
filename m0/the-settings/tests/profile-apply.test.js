// Headless check of the document applyProfile writes (pages/profiles.js
// arrangementToApply): what a profile carries wins whole, what it does not carry
// stays the user's, the personal keys are never taken from a profile, and the
// wallpaper follows ownership — picture by owner, the rest by mention.
//
//   gjs -m the-settings/tests/profile-apply.test.js
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';
import { arrangementToApply } from '../pages/profiles.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}
const clone = (o) => JSON.parse(JSON.stringify(o));

// The real shape: desktop icons live under `wallpaper.desktop` (Appearance writes
// them there), not at the top level.
const current = {
    version: 1,
    bars: [{ id: 'garden-top' }, { id: 'garden-dash' }],
    wallpaper: {
        default: '/home/me/pic.png', mode: 'cover', theme: 'dark',
        desktop: { icons: true, stacks: true },
    },
    shell: { accent: '#ed5b00' },
    layout: { workspacesOnlyOnPrimary: true, maximize: 'workspace' },
    input: { mouse: { speed: 0.4 } },
    notifications: { dnd: true },
};
// A shipped preset: bars + how the wallpaper is shown, nothing else.
const preset = { version: 1, bars: [{ id: 'asthma-top' }], wallpaper: { mode: 'fill', theme: 'light' } };
const presetBefore = JSON.stringify(preset);
const currentBefore = JSON.stringify(current);

const out = arrangementToApply(current, preset, 'Asthma');
check('preset bars replace the current bars', JSON.stringify(out.bars) === JSON.stringify(preset.bars));
check('accent survives a preset that carries no shell', out.shell?.accent === '#ed5b00');
check('layout survives', out.layout?.workspacesOnlyOnPrimary === true && out.layout?.maximize === 'workspace');
check('any other top-level setting survives', out.notifications?.dnd === true);
check('input stays personal', out.input?.mouse?.speed === 0.4);
check('user-owned wallpaper image kept', out.wallpaper?.default === '/home/me/pic.png');
check('preset decides how the picture is shown', out.wallpaper?.mode === 'fill' && out.wallpaper?.theme === 'light');
check('desktop icons under wallpaper survive a preset', out.wallpaper?.desktop?.icons === true && out.wallpaper?.desktop?.stacks === true);
check('no ownership stamp on a user-owned picture', out.wallpaper?.from_profile === undefined);
check('the preset object is not mutated', JSON.stringify(preset) === presetBefore);
check('current is not mutated', JSON.stringify(current) === currentBefore);

// A saved profile that DOES carry a key owns it whole.
const profile = {
    ...clone(preset),
    shell: { accent: '#3584e4' },
    layout: { maximize: 'plain' },
    input: { mouse: { speed: 0.9 } },
};
const out2 = arrangementToApply(current, profile, 'Work');
check('carried shell wins', out2.shell.accent === '#3584e4');
check('carried layout wins whole, no deep merge',
    out2.layout.maximize === 'plain' && out2.layout.workspacesOnlyOnPrimary === undefined);
check('input is never taken from a profile', out2.input.mouse.speed === 0.4);

// A preset that sets one `shell` key (Plan 9: transparency 0) keeps the accent.
const opaque = { ...clone(preset), shell: { transparency: 0 } };
const out2b = arrangementToApply(current, opaque, 'Plan 9');
check('a preset shell key applies', out2b.shell.transparency === 0);
check('the accent survives a preset shell key', out2b.shell.accent === '#ed5b00');
check('the preset shell object is not mutated', JSON.stringify(opaque.shell) === '{"transparency":0}');
// After Plan 9, a preset with no `shell` gives the user's own transparency back.
const withOwn = { ...clone(current), shell: { accent: '#ed5b00', transparency: 0.4 } };
const afterPlan9 = arrangementToApply(withOwn, opaque, 'Plan 9');
const afterNext = arrangementToApply(afterPlan9, preset, 'Asthma');
check('the next preset restores the user transparency', afterNext.shell.transparency === 0.4
    && afterNext.shell.transparencyFromProfile === undefined && afterNext.shell.accent === '#ed5b00');
const ownZero = { ...clone(current), shell: { accent: '#ed5b00', transparency: 0 } };
check("a user's own 0 survives a preset", arrangementToApply(ownZero, preset, 'Asthma').shell.transparency === 0);

// A profile with no `wallpaper` at all: a user-owned picture survives, with how it
// was shown and the icon settings.
const noWp = { version: 1, bars: [] };
const out3 = arrangementToApply(current, noWp, 'Bare');
check('no wallpaper in the profile: user picture kept', out3.wallpaper?.default === '/home/me/pic.png');
check('no wallpaper in the profile: mode/theme/desktop carried',
    out3.wallpaper?.mode === 'cover' && out3.wallpaper?.theme === 'dark' && out3.wallpaper?.desktop?.icons === true);
check('no wallpaper in the profile: not stamped', out3.wallpaper?.from_profile === undefined);

// The current picture was installed by a profile: the next profile may replace it —
// with its own picture (stamped), or with nothing (the daemon's default), and never
// by inheriting the old one under a new name.
const owned = clone(current);
owned.wallpaper.from_profile = 'Asthma';
const out4 = arrangementToApply(owned, preset, 'Garden');
check('profile-owned picture: a preset without one drops it', out4.wallpaper.default === undefined);
check('profile-owned picture: no stale stamp', out4.wallpaper.from_profile === undefined);
check('profile-owned picture: desktop settings still carried', out4.wallpaper.desktop?.icons === true);
const out5 = arrangementToApply(owned, noWp, 'Bare');
check('profile-owned picture + profile without wallpaper: not inherited', out5.wallpaper?.default === undefined);
check('profile-owned picture + profile without wallpaper: not re-stamped', out5.wallpaper?.from_profile === undefined);
const withPic = { ...clone(preset), wallpaper: { mode: 'fill', theme: 'light', default: '/usr/share/pic2.png' } };
const out6 = arrangementToApply(owned, withPic, 'Garden');
check('profile-owned picture: a profile with its own replaces it, stamped',
    out6.wallpaper.default === '/usr/share/pic2.png' && out6.wallpaper.from_profile === 'Garden');
const out7 = arrangementToApply(current, withPic, 'Garden');
check('user-owned picture beats a profile picture', out7.wallpaper.default === '/home/me/pic.png' && out7.wallpaper.from_profile === undefined);

// Nothing current: the profile stands alone.
const out8 = arrangementToApply({}, preset, 'Asthma');
check('empty current: the preset applies as-is', out8.wallpaper.mode === 'fill' && out8.shell === undefined);
check('empty current, no wallpaper anywhere: none invented', arrangementToApply({}, noWp, 'Bare').wallpaper === undefined);

// Applying the shipped Workspace preset keeps user settings intact.
{
    const here = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
    const wsPath = GLib.build_filenamev([here, '..', '..', 'config', 'presets', 'workspace.json']);
    const [, bytes] = GLib.file_get_contents(wsPath);
    const ws = JSON.parse(new TextDecoder().decode(bytes));
    const applied = arrangementToApply(current, ws.config, ws.name);
    check('workspace preset applies two bars', Array.isArray(applied.bars) && applied.bars.length === 2);
    check('workspace preset keeps user accent, input, and wallpaper',
        applied.shell?.accent === '#ed5b00'
        && applied.input?.mouse?.speed === 0.4
        && applied.wallpaper?.default === '/home/me/pic.png'
        && applied.wallpaper?.desktop?.icons === true);
}

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all profile-apply checks passed');
