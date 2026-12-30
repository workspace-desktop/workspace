// Headless check of the document applyProfile writes (pages/profiles.js
// arrangementToApply): what a saved profile carries wins whole, what a profile that
// ships with the desktop carries lasts until the next one, what neither carries
// stays the user's, the personal keys are never taken from a profile, and the
// wallpaper follows ownership — picture by owner, the rest by mention.
//
//   gjs -m workspace-settings/tests/profile-apply.test.js
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import System from 'system';
import { arrangementToApply, workspaceModes } from '../../workspace-theme/profile-layout.js';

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

// A preset that sets one `shell` key (River: transparency 0) keeps the accent.
const opaque = { ...clone(preset), shell: { transparency: 0 } };
const out2b = arrangementToApply(current, opaque, 'River');
check('a preset shell key applies', out2b.shell.transparency === 0);
check('the accent survives a preset shell key', out2b.shell.accent === '#ed5b00');
check('the preset shell object is not mutated', JSON.stringify(opaque.shell) === '{"transparency":0}');
// After River, a preset with no `shell` gives the user's own transparency back.
const withOwn = { ...clone(current), shell: { accent: '#ed5b00', transparency: 0.4 } };
const afterRiver = arrangementToApply(withOwn, opaque, 'River');
const afterNext = arrangementToApply(afterRiver, preset, 'Asthma');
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
// `from_package` says that Settings put `default` there, so it goes where the pictures go.
const packed = { ...clone(preset), wallpaper: { default: '/p.jpg', from_package: '/p.jpg' } };
check('the marker of a package leaves with its pictures',
    arrangementToApply(current, packed, 'Mine').wallpaper.from_package === undefined
    && arrangementToApply(packed, withPic, 'Garden').wallpaper.from_package === '/p.jpg');

// "No picture" in Settings leaves `source` alone. It is the user's choice like a picture.
const none = { ...clone(current), wallpaper: { mode: 'cover', theme: 'auto', source: 'image' } };
for (const [what, profile] of [['a preset', preset], ['a profile with a picture', withPic], ['a profile without wallpaper', noWp]]) {
    const wp = arrangementToApply(none, profile, 'Garden').wallpaper;
    check(`the desktop without a picture survives ${what}`,
        wp.source === 'image' && wp.default === undefined && wp.from_profile === undefined);
}
const noneSaved = arrangementToApply({}, none, 'Mine').wallpaper;
check('a profile can bring the desktop without a picture', noneSaved.source === 'image' && noneSaved.from_profile === 'Mine');
check('and the next one takes it away', arrangementToApply({ wallpaper: noneSaved }, preset, 'Asthma').wallpaper.source === undefined);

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
    expected.recommended = true;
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
    check('Workspace only changes the name, the description, the mark, the theme and the dock of Workspace Classic',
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

// A profile that ships with the desktop goes over the user's layout, hot corners and desktop
// icons, and the next one gives back what it changed there.
{
    const here = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
    const folder = GLib.build_filenamev([here, '..', '..', 'config', 'presets']);
    const shipped = {};
    const files = Gio.File.new_for_path(folder).enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
    for (const info of files) {
        const path = GLib.build_filenamev([folder, info.get_name()]);
        shipped[info.get_name().replace('.json', '')] = JSON.parse(new TextDecoder().decode(GLib.file_get_contents(path)[1]));
    }
    const apply = (config, id) => arrangementToApply(config, shipped[id].config, shipped[id].name, { shipped: true });
    const text = (v) => JSON.stringify(v, (_key, x) => (x && typeof x === 'object' && !Array.isArray(x)
        ? Object.fromEntries(Object.entries(x).sort(([a], [b]) => (a < b ? -1 : 1))) : x));
    const own = {
        ...clone(current),
        layout: { newWorkspaces: 'mixed', workspacesOnlyOnPrimary: true, gap: 12, workspaceStrip: 'right' },
        hotCorner: { screens: { 'DP-1': { 'top-left': 'overview' } } },
    };
    own.wallpaper.desktop = { icons: false, stacks: true };
    const before = text(own);

    const river = apply(own, 'river');
    check('River sets its mode and keeps the other layout keys', text(river.layout)
        === text({ ...own.layout, newWorkspaces: 'rio' }) && text(river.hotCorner) === text(own.hotCorner));
    const experience = apply(river, 'experience');
    check('Experience sets how windows open and turns the hot corners off', text(experience.layout)
        === text({ ...own.layout, ...shipped.experience.config.layout }) && text(experience.hotCorner) === '{"action":"off"}');
    check('Experience shows the files on the desktop and keeps the stacks',
        text(experience.wallpaper.desktop) === '{"icons":true,"stacks":true}');
    check('Experience brings the accent of its theme', experience.shell.accent === '#386bd4'
        && experience.shell.accentFromTheme.previous === own.shell.accent);
    check('the next profile gives the accent back',
        text(apply(experience, 'garden').shell) === text(apply(own, 'garden').shell));
    const themeless = (config, shell) => arrangementToApply(config, { bars: [], ...(shell ? { shell } : {}) }, 'Bars', { keepsTheme: true }).shell;
    check('a profile without a theme keeps the accent of the one in place',
        text([themeless(experience).accent, themeless(experience).accentFromTheme])
        === text([experience.shell.accent, experience.shell.accentFromTheme]));
    check('unless it has an accent', themeless(experience, { accent: '#3a944a' }).accent === '#3a944a'
        && !('accentFromTheme' in themeless(experience, { accent: '#3a944a' })));
    check('and does not bring the accent of a theme it does not have',
        text(themeless(own, experience.shell).accent) === text(own.shell.accent)
        && !('accentFromTheme' in themeless(own, experience.shell)));
    // Saved while the theme's color was in its CSS only (#71): nothing in it says that an accent is meant.
    check('a profile saved before themes set the accent leaves the user\'s', text(arrangementToApply(experience, { bars: [] }, 'Old').shell.accent)
        === text(own.shell.accent));
    const pickedSince = { ...clone(experience), shell: { ...experience.shell, accent: '#3a944a' } };
    check('an accent picked since stays', apply(pickedSince, 'garden').shell.accent === '#3a944a');
    const after = apply(experience, 'garden');
    check('the next profile gives the layout, the hot corners and the desktop icons back',
        text(after.layout) === text(own.layout) && text(after.hotCorner) === text(own.hotCorner)
        && text(after.wallpaper.desktop) === text(own.wallpaper.desktop) && !('fromProfile' in after));
    check('the user config is not mutated', text(own) === before);
    // Whatever was on in between, the result is that of the profile alone.
    const ids = Object.keys(shipped);
    const wrong = ids.flatMap((a) => ids.filter((b) => text(apply(apply(own, a), b)) !== text(apply(own, b))).map((b) => `${a} then ${b}`));
    check(`a profile leaves nothing behind for the next one (${wrong.join(', ')})`, ids.length > 9 && !wrong.length);

    const bare = apply(apply({ version: 1 }, 'experience'), 'garden');
    check('a user without those settings has none afterwards',
        ['layout', 'hotCorner'].every((key) => !(key in bare)) && !('desktop' in bare.wallpaper));

    const changed = clone(experience);
    changed.layout.maximize = 'ownWorkspace';
    changed.hotCorner.screens = { 'DP-2': { 'top-right': 'app-grid' } };
    const kept = apply(changed, 'garden');
    check('a value changed while the profile was on stays', kept.layout.maximize === 'ownWorkspace'
        && kept.layout.newWorkspaces === 'mixed' && text(kept.hotCorner) === text(changed.hotCorner));

    const work = arrangementToApply(experience, { ...clone(preset), layout: { gap: 4 } }, 'Work');
    check('a saved profile replaces the layout and gives the hot corners back', text(work.hotCorner) === text(own.hotCorner)
        && work.layout.gap === 4 && !('newWorkspaces' in work.layout) && !('fromProfile' in work));
    const copy = arrangementToApply(own, clone(experience), 'Copy');
    check('a saved copy of a shipped profile is the arrangement itself, without its record', !('fromProfile' in copy)
        && copy.layout.newWorkspaces === 'floating' && text(apply(copy, 'garden').hotCorner) === '{"action":"off"}');

    // The open workspaces. `asked` counts how often the Core is asked for their modes.
    let asked = 0;
    const modes = (id, from, ...open) => {
        const read = () => { asked++; return open; };
        return JSON.stringify(workspaceModes(read, shipped[id].config, from, apply(from, id)));
    };
    check('a profile with a mode switches every open workspace that is in another one',
        modes('river', own, 'mixed', 'rio', 'tiled') === '["rio",null,"rio"]' && asked === 1);
    check('the next one switches those back that are still in that mode',
        modes('garden', river, 'rio', 'tiled', 'mixed') === '["mixed",null,null]' && asked === 2);
    check('and to Chill for a user who never chose one',
        modes('garden', apply({ version: 1 }, 'river'), 'rio') === '["chill"]' && asked === 3);
    const picked = { ...river, layout: { ...river.layout, newWorkspaces: 'tiled' } };
    check('also when the user picked another one for new workspaces since then',
        modes('garden', picked, 'rio', 'mixed', 'tiled') === '["tiled",null,null]' && asked === 4);
    check('without a change of mode nobody asks the Core', modes('garden', own, 'rio') === '[]' && asked === 4);
}

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all profile-apply checks passed');
