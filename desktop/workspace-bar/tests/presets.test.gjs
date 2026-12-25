// The shipped presets (config/presets/*.json) load through the bar's own config
// rules, place only extensions that ship with the shell, and keep their text
// free of dashes and other desktops' brand names. Also covers the pure helpers
// the newer presets lean on: dock magnification, start-menu search order, and
// the pill indicator.
// Run: gjs -m desktop/workspace-bar/tests/presets.test.gjs

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { resolveBar } from '../config.js';
import { resolveHomes } from '../homes.js';
import { deriveSurface } from '../surface.js';
import { INDICATOR_STYLES, normalizeIndicators, validIndicators } from '../indicators.js';
import { dockIconSize, magnifyCss, magnifyFit, magnifyPlan, MAGNIFY_SCALE, MAX_LIFT } from '../magnify.js';
import { buttonLabel, folderList, groupByHeading, headingOf, rankMatches } from '../extensions/app-menu@workspace/extension.js';
import { searchFields } from '../../workspace-launcher/app-search.js';

let failures = 0;
function check(name, ok) {
    if (ok) print(`ok   ${name}`);
    else {
        failures++;
        print(`FAIL ${name}`);
    }
}

const here = GLib.path_get_dirname(Gio.File.new_for_uri(import.meta.url).get_path());
const barDir = GLib.path_get_dirname(here);
const presetDir = GLib.build_filenamev([barDir, '..', 'config', 'presets']);
const extDir = GLib.build_filenamev([barDir, 'extensions']);

const read = (path) => new TextDecoder().decode(GLib.file_get_contents(path)[1]);

const names = [];
const en = Gio.File.new_for_path(presetDir).enumerate_children('standard::name', Gio.FileQueryInfoFlags.NONE, null);
for (let info = en.next_file(null); info; info = en.next_file(null)) {
    if (info.get_name().endsWith('.json')) names.push(info.get_name());
}
en.close(null);
names.sort();
check('presets are shipped', names.length >= 9);

const BRANDS = /microsoft|apple|mac ?os|windows ?(10|11)/i;
for (const file of names) {
    const p = JSON.parse(read(GLib.build_filenamev([presetDir, file])));
    check(`${file}: has a name, description and config`,
        typeof p.name === 'string' && typeof p.description === 'string' && typeof p.config === 'object');
    check(`${file}: config version 1`, p.config.version === 1);
    const text = `${p.name}\n${p.description}\n${p.theme_css ?? ''}`;
    check(`${file}: no em or en dashes`, !/[\u2013\u2014]/.test(text));
    check(`${file}: no brand names`, !BRANDS.test(`${p.name}\n${p.description}`));
    const bars = Array.isArray(p.config.bars) ? p.config.bars : [];
    check(`${file}: has bars`, bars.length > 0);
    for (const rb of bars) {
        check(`${file}: bar ${rb.id} resolves`, resolveBar(rb) !== null);
        for (const item of rb.items ?? []) {
            if (item.type === 'spacer') continue;
            const meta = GLib.build_filenamev([extDir, item.uuid, 'metadata.json']);
            check(`${file}: ${item.uuid} ships with the shell`, GLib.file_test(meta, GLib.FileTest.EXISTS));
        }
    }
}

// Magnification: the hovered icon and its two neighbours only, and the grown
// icon still fits the button square it sits in.
check('magnify: nothing hovered, nothing grows', magnifyPlan(4, -1).every((c) => c === null));
check('magnify: hovered and neighbours', JSON.stringify(magnifyPlan(5, 2))
    === JSON.stringify([null, 'dock-mag-2', 'dock-mag-1', 'dock-mag-2', null]));
check('magnify: first icon has one neighbour', JSON.stringify(magnifyPlan(3, 0))
    === JSON.stringify(['dock-mag-1', 'dock-mag-2', null]));
// Every side from a 24 px bar (20 px buttons) up: the grown, lifted icon stays
// inside the square, or magnification is off and the icon is the plain size.
let fitsAll = true;
for (let side = 14; side <= 120; side++) {
    const fit = magnifyFit(side);
    if (fit) {
        const ok = fit.size >= 16 && fit.lift >= 0 && fit.lift <= MAX_LIFT
            && (MAGNIFY_SCALE * fit.size) / 2 + fit.lift <= side / 2
            && dockIconSize(side, true) === fit.size;
        if (!ok) { fitsAll = false; print(`  side ${side}: ${JSON.stringify(fit)}`); }
    } else if (dockIconSize(side, true) !== dockIconSize(side, false)) {
        fitsAll = false;
    }
}
check('magnify: the grown icon fits every side, or magnify is off', fitsAll);
check('magnify: a 24px bar (20px square) does not magnify', magnifyFit(20) === null);
check('magnify: a thin square grows without the full lift', magnifyFit(24)?.lift < MAX_LIFT);
check('magnify: a 48px bar gets the full lift', magnifyFit(42)?.lift === MAX_LIFT);
check('magnify: CSS has a rule for every lift', [0, 1, 2, 3, 4].every((n) => magnifyCss().includes(`.dock-lift-${n} image.dock-mag-1`)));

// Start-menu search order: the shell's app search (workspace-launcher/app-search.js).
const apps = ['Text Editor', 'Firefox', 'Files', 'Console', 'GNOME Terminal']
    .map((name) => ({ name, search: searchFields({ name, comment: name === 'Console' ? 'terminal emulator' : '' }) }));
check('search: name prefixes, by name', rankMatches(apps, 'fi').map((a) => a.name).join() === 'Files,Firefox');
check('search: word prefix before description match',
    rankMatches(apps, 'term').map((a) => a.name).join() === 'GNOME Terminal,Console');
check('search: limit', rankMatches(apps, 'e', 2).length === 2);
check('search: empty query lists nothing', rankMatches(apps, '  ').length === 0);
check('label: one short line', buttonLabel(' Start\n') === 'Start' && buttonLabel('a\nb') === 'a b'
    && buttonLabel('\u{1F600}'.repeat(20)) === '\u{1F600}'.repeat(16));
check('label: nothing without text', [undefined, null, 5, {}, '', ' \t'].every((raw) => buttonLabel(raw) === ''));
const dirs = { DOCUMENTS: '/home/me/Papers', PICTURES: '/home/me', MUSIC: '/home/me/Media', DOWNLOAD: '/home/me/Media' };
check('folders: home first, each path once, none that is off',
    folderList('/home/me', (name) => dirs[name]).map((f) => f.path).join() === '/home/me,/home/me/Papers,/home/me/Media');
check('folders: only home without user directories', folderList('/home/me', () => null).length === 1);
check('headings: letters and #', headingOf('files') === 'F' && headingOf('7-Zip') === '#' && headingOf('Écran') === 'E');
check('headings: a letter that uppercases to two files under #', headingOf('ßeta') === '#');
check('headings: one section per letter, in list order', JSON.stringify(
    groupByHeading(['7-Zip', 'Alfa', 'Zulu', 'Ångström', 'Écran'].map((name) => ({ name })))
        .map((r) => r.letter ?? r.app.name))
    === JSON.stringify(['#', '7-Zip', 'A', 'Alfa', 'Ångström', 'E', 'Écran', 'Z', 'Zulu']));

check('indicators: pill is a style', INDICATOR_STYLES.includes('pill'));
check('indicators: pill survives normalizing', normalizeIndicators({ focused: 'pill', running: 'pill' }).running === 'pill');
check('indicators: only valid values count', JSON.stringify(validIndicators({ position: 'middle', running: 'dashes', x: 1 }))
    === '{"running":"dashes"}' && normalizeIndicators('garbage').position === 'bottom');

const deskbarPreset = JSON.parse(read(GLib.build_filenamev([presetDir, 'deskbar.json'])));
const deskbarBar = resolveBar(deskbarPreset.config.bars[0]);
const deskbarSurface = deskbarBar ? deriveSurface(deskbarBar) : null;
check('deskbar: reserves a full-height vertical right column',
    deskbarSurface !== null
    && deskbarSurface.orientation === 'vertical'
    && deskbarSurface.anchors.top === true
    && deskbarSurface.anchors.right === true
    && deskbarSurface.anchors.bottom === true
    && deskbarSurface.anchors.left === false
    && deskbarSurface.exclusiveZone === 'auto-natural');

// Workspace Classic preset (workspace.json): floating top bar + primary-only
// left dock, both reserving space so windows and bars keep clear of one another.
// The default "Workspace" preset is workspace-2.json.
{
    check('workspace: workspace-2.json is the default Workspace preset',
        JSON.parse(read(GLib.build_filenamev([presetDir, 'workspace-2.json']))).name === 'Workspace');
    const ws = JSON.parse(read(GLib.build_filenamev([presetDir, 'workspace.json'])));
    check('workspace: name is Workspace Classic', ws.name === 'Workspace Classic');
    const resolved = ws.config.bars.map(resolveBar);
    const top = resolved.find((b) => b && b.edge === 'top');
    const dock = resolved.find((b) => b && b.edge === 'left');
    check('workspace: has floating top bar and left dock', Boolean(top && dock));
    check('workspace: top bar is floating, slightly thicker, and reserves space',
        top?.mode === 'floating' && top?.size > 32 && top?.margin?.top > 0
        && top?.radius > 0 && top?.exclusive === 'auto'
        && deriveSurface(top).exclusiveZone === 'auto-natural');
    check('workspace: left dock is primary-only, full-height, and reserves space',
        dock?.output === 'primary' && dock?.length === 'fill'
        && dock?.exclusive === 'auto' && deriveSurface(dock).exclusiveZone === 'auto-natural');
    const dockItems = dock?.items ?? [];
    check('workspace: left dock places pinned-dock and taskbar at start, app-grid at end',
        dockItems.some((i) => i.uuid === 'pinned-dock@workspace' && i.slot === 'start')
        && dockItems.some((i) => i.uuid === 'taskbar@workspace' && i.slot === 'start')
        && dockItems.some((i) => i.uuid === 'app-grid@workspace' && i.slot === 'end'));
    const twoScreens = [
        { connector: 'DP-1', width: 2560, height: 1440 },
        { connector: 'DP-2', width: 1920, height: 1080 },
    ];
    const homes = resolveHomes(resolved, twoScreens, 'DP-1');
    check('workspace: both bars stay on the primary screen in a two-screen setup',
        homes.length === 2 && homes.every((h) => h.connector === 'DP-1' && h.orphanOf === null));
}

if (failures) {
    print(`${failures} check(s) failed`);
    imports.system.exit(1);
}
print('all preset checks passed');
