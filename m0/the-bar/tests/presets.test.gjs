// The shipped presets (config/presets/*.json) load through the bar's own config
// rules, place only extensions that ship with the shell, and keep their text
// free of dashes and other desktops' brand names. Also covers the pure helpers
// the newer presets lean on: dock magnification, start-menu search order, and
// the pill indicator.
// Run: gjs -m m0/the-bar/tests/presets.test.gjs

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { resolveBar } from '../config.js';
import { INDICATOR_STYLES, normalizeIndicators } from '../indicators.js';
import { magnifiedPixelSize, magnifyPlan, MAGNIFY_SCALE } from '../magnify.js';
import { headingOf, rankMatches } from '../extensions/app-menu@theshell/extension.js';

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
check('presets are shipped', names.length >= 8);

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
for (const side of [20, 42, 64, 90]) {
    check(`magnify: a ${side}px square holds the grown icon`, magnifiedPixelSize(side) * MAGNIFY_SCALE <= side || magnifiedPixelSize(side) === 16);
}

// Start-menu search order: prefix, then word prefix, then substring.
const apps = ['Text Editor', 'Firefox', 'Files', 'Console', 'GNOME Terminal']
    .map((name) => ({ name, lower: `${name} ${name === 'Console' ? 'terminal emulator' : ''}`.toLowerCase() }));
check('search: prefix first', rankMatches(apps, 'fi').map((a) => a.name).join() === 'Firefox,Files');
check('search: word prefix before description match',
    rankMatches(apps, 'term').map((a) => a.name).join() === 'GNOME Terminal,Console');
check('search: limit', rankMatches(apps, 'e', 2).length === 2);
check('search: empty query lists nothing', rankMatches(apps, '  ').length === 0);
check('headings: letters and #', headingOf('files') === 'F' && headingOf('7-Zip') === '#' && headingOf('Écran') === 'E');

check('indicators: pill is a style', INDICATOR_STYLES.includes('pill'));
check('indicators: pill survives normalizing', normalizeIndicators({ focused: 'pill', running: 'pill' }).running === 'pill');

if (failures) {
    print(`${failures} check(s) failed`);
    imports.system.exit(1);
}
print('all preset checks passed');
