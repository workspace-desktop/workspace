// Headless check of the document applyProfile writes (pages/profiles.js
// arrangementToApply): what a profile carries wins whole, what it does not carry
// stays the user's, the personal keys are never taken from a profile, and the
// wallpaper follows ownership — picture by owner, the rest by mention.
//
//   gjs -m workspace-settings/tests/profile-apply.test.js
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';
import { arrangementToApply } from '../../workspace-theme/profile-layout.js';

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
    notifications: { sounds: false, apps: { 'name:Mail': { lockScreen: false } } },
};
// A shipped preset: bars + how the wallpaper is shown, nothing else.
const preset = { version: 1, bars: [{ id: 'asthma-top' }], wallpaper: { mode: 'fill', theme: 'light' } };
const presetBefore = JSON.stringify(preset);
const currentBefore = JSON.stringify(current);

const out = arrangementToApply(current, preset, 'Asthma');
check('preset bars replace the current bars', JSON.stringify(out.bars) === JSON.stringify(preset.bars));
check('accent survives a preset that carries no shell', out.shell?.accent === '#ed5b00');
check('layout survives', out.layout?.workspacesOnlyOnPrimary === true && out.layout?.maximize === 'workspace');
check('notification preferences survive a preset', out.notifications?.sounds === false);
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
    notifications: { sounds: true, apps: { 'name:Mail': { lockScreen: true } } },
};
const out2 = arrangementToApply(current, profile, 'Work');
check('carried shell wins', out2.shell.accent === '#3584e4');
check('carried layout wins whole, no deep merge',
    out2.layout.maximize === 'plain' && out2.layout.workspacesOnlyOnPrimary === undefined);
check('input is never taken from a profile', out2.input.mouse.speed === 0.4);
check('notification rules are never taken from a profile',
    out2.notifications.sounds === false && out2.notifications.apps['name:Mail'].lockScreen === false);

// The screenshots folder is the person's, like input.
const withShots = { ...clone(current), screenshots: { folder: '/home/me/Shots' } };
const out2s = arrangementToApply(withShots, { ...clone(preset), screenshots: { folder: '/home/them/x' } }, 'Work');
check('screenshots are never taken from a profile', out2s.screenshots.folder === '/home/me/Shots');

// Fewer days delete what Voice remembers, and undoing the profile does not bring it back.
const withMemory = { ...clone(current), voiceMemory: { enabled: false, days: 365 } };
const other = { ...clone(preset), voiceMemory: { enabled: true, days: 7 } };
check('the Voice memory is never taken from a profile',
    JSON.stringify(arrangementToApply(withMemory, other, 'Work').voiceMemory) === '{"enabled":false,"days":365}');
check('a profile cannot turn on the Voice memory settings',
    arrangementToApply(clone(current), other, 'Work').voiceMemory === undefined);

const loud = { ...clone(preset), voiceAnswers: 'everything' };
check('a profile cannot make Voice answer everybody',
    arrangementToApply(clone(current), loud, 'Work').voiceAnswers === undefined);
check('and cannot take that choice away',
    arrangementToApply({ ...clone(current), voiceAnswers: 'everything' }, clone(preset), 'Work').voiceAnswers === 'everything');

const bold = { ...clone(preset), agent: { live: { enabled: true, realScreen: 'use' } } };
check('a profile cannot let Voice into the apps here',
    arrangementToApply(clone(current), bold, 'Work').agent === undefined);
const careful = { ...clone(current), agent: { live: { enabled: true, realScreen: 'see', never: ['shop.example'] } } };
check('what Voice may do here stays as it is',
    JSON.stringify(arrangementToApply(careful, bold, 'Work').agent) === JSON.stringify(careful.agent));

// Whether AI agents may open hidden screens is this machine's choice.
const outAgents = arrangementToApply(clone(current),
    { ...clone(preset), agentWorkspaces: { enabled: true, count: 8 } }, 'Work');
check('a profile cannot switch on AI workspaces', outAgents.agentWorkspaces === undefined);
const ownAgents = { ...clone(current), agentWorkspaces: { enabled: true, count: 3 } };
const outOwn = arrangementToApply(ownAgents, { ...clone(preset), agentWorkspaces: { enabled: false } }, 'Work');
check('a profile cannot change the AI workspaces settings',
    outOwn.agentWorkspaces.enabled === true && outOwn.agentWorkspaces.count === 3);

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
    const readPreset = (name) => {
        const path = GLib.build_filenamev([here, '..', '..', 'config', 'presets', name + '.json']);
        return JSON.parse(new TextDecoder().decode(GLib.file_get_contents(path)[1]));
    };
    const ws = readPreset('workspace');
    const applied = arrangementToApply(current, ws.config, ws.name);
    const ws2 = readPreset('workspace-2');
    const united = readPreset('united');
    const expected = clone(ws);
    // workspace.json is "Workspace Classic" now, and workspace-2.json is the
    // default "Workspace" with the Workspace theme.
    expected.name = 'Workspace';
    expected.description = ws2.description;
    expected.theme_css = ws2.theme_css;
    const dock = expected.config.bars.find(b => b.edge === 'left');
    // Workspace has a short dock that steps aside, and the Dash at its end.
    Object.assign(dock.items.find(item => item.slot === 'end' && item.uuid === 'app-grid@workspace'),
        { uuid: 'dash@workspace', settings: { separator: true } });
    Object.assign(dock, { mode: 'dock', align: 'center', radius: 12, margin: { left: 6 },
        exclusive: 'respect', reveal: 'dodge' });
    const sorted = v => Array.isArray(v) ? v.map(sorted) : v && typeof v === 'object'
        ? Object.fromEntries(Object.keys(v).sort().map(k => [k, sorted(v[k])])) : v;
    check('Workspace only changes the name, the description, the theme and the dock of Workspace Classic',
        JSON.stringify(sorted(expected)) === JSON.stringify(sorted(ws2)) && ws.description !== ws2.description
        && ws.name === 'Workspace Classic' && ws2.theme_css.startsWith('/* Workspace.'));
    // A new user starts with the Workspace preset: config.default.json carries its
    // layout, bars and wallpaper.
    const fallback = JSON.parse(new TextDecoder().decode(GLib.file_get_contents(
        GLib.build_filenamev([here, '..', '..', 'config', 'config.default.json']))[1]));
    check('the default config is the Workspace preset',
        ['layout', 'bars', 'wallpaper'].every(key => JSON.stringify(sorted(fallback[key])) === JSON.stringify(sorted(ws2.config[key]))));
    const apply = (c, p) => arrangementToApply(c, p.config, p.name);
    check('Workspace sets a horizontal strip and keeps unrelated workspace rules',
        applied.layout.workspaceStrip === 'top' && applied.layout.workspacesOnlyOnPrimary
        && applied.layout.maximize === 'workspace');
    for (const other of [united, readPreset('deskbar')]) {
        check(other.name + ' follows its bar after both Workspace presets',
            apply(apply(applied, ws2), other).layout.workspaceStrip === undefined);
    }
    for (const workspaceStrip of ['left', 'right', 'top', 'auto']) {
        const original = { layout: { ...current.layout, workspaceStrip } };
        const first = apply(original, ws);
        const second = apply(first, ws2);
        const back = apply(second, ws);
        const other = apply(back, united);
        check('Workspace round trip restores ' + workspaceStrip,
            first.layout.workspaceStrip === 'top' && second.layout.workspaceStrip === 'top'
            && back.layout.workspaceStrip === 'top' && other.layout.workspaceStrip === workspaceStrip
            && !('workspaceStripFromProfile' in other.layout) && apply(other, ws).layout.workspaceStrip === 'top');
    }
    const manual = clone(applied);
    manual.layout.workspaceStrip = 'right';
    check('a hand edit overrides a stale profile marker', apply(manual, united).layout.workspaceStrip === 'right');
    const ownRules = { name: 'Own rules', config: { layout: { maximize: 'fill' } } };
    check('a saved layout without a strip clears a hand-picked one',
        apply(manual, ownRules).layout.workspaceStrip === undefined);
    const fromRight = apply({ layout: { ...current.layout, workspaceStrip: 'right' } }, ws);
    check('a saved layout without a strip restores the one a profile replaced',
        apply(fromRight, ownRules).layout.workspaceStrip === 'right');
    const saved = clone(applied);
    saved.layout.workspaceStripFromProfile.previous = 'right';
    check('a saved profile cannot import a previous strip from another account',
        apply(arrangementToApply(current, saved, 'Copy'), united).layout.workspaceStrip === undefined);
    check('workspace preset applies two bars', Array.isArray(applied.bars) && applied.bars.length === 2);
    check('workspace preset keeps user accent, input, and wallpaper',
        applied.shell?.accent === '#ed5b00'
        && applied.input?.mouse?.speed === 0.4
        && applied.wallpaper?.default === '/home/me/pic.png'
        && applied.wallpaper?.desktop?.icons === true);
}

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all profile-apply checks passed');
