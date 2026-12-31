// Run: gjs -m workspace-bar/tests/first-apps.test.js
import GLib from 'gi://GLib';
import system from 'system';

import { FIRST_FAVORITES, FIRST_PINS, firstApps } from '../first-apps.js';

let failed = 0;
const same = (name, got, want) => {
    const ok = JSON.stringify(got) === JSON.stringify(want);
    if (!ok) failed++;
    print(`${ok ? 'ok' : 'FAIL'} - ${name}${ok ? '' : `: ${JSON.stringify(got)}`}`);
};
const on = (system) => (id) => system[id] ?? null;

const GNOME = { firefox: 'Firefox', 'org.gnome.Nautilus': 'Files', 'org.gnome.TextEditor': 'Text Editor',
    'org.gnome.Calculator': 'Calculator', 'org.gnome.Ptyxis': 'Terminal' };
const MINT = { firefox: 'Firefox', nemo: 'Files', 'org.x.editor': 'Text Editor', 'org.gnome.Calculator': 'Calculator',
    'org.x.velocitty': 'Terminal' };
const PLASMA = { 'org.mozilla.firefox': 'Firefox', 'org.kde.dolphin': 'Dolphin', 'org.kde.konsole': 'Konsole', 'org.kde.kate': 'Kate' };

const text = new TextDecoder().decode(GLib.file_get_contents(
    GLib.filename_from_uri(GLib.Uri.resolve_relative(import.meta.url, '../../config/presets/workspace.json', GLib.UriFlags.NONE))[0])[1]);
const PRESET = JSON.parse(text).config.bars.flatMap((b) => b.items).find((i) => i.settings?.defaults).settings.defaults;

same('Fedora: the terminal it has', firstApps(PRESET, on(GNOME)),
    ['firefox', 'org.gnome.Nautilus', 'org.gnome.TextEditor', 'org.gnome.Calculator', 'org.gnome.Ptyxis']);
same('Mint: its own file manager, editor and terminal', firstApps(PRESET, on(MINT)),
    ['firefox', 'nemo', 'org.x.editor', 'org.gnome.Calculator', 'org.x.velocitty']);
same('Plasma: its own apps', firstApps(PRESET, on(PLASMA)), ['org.mozilla.firefox', 'org.kde.dolphin', 'org.kde.kate', 'org.kde.konsole']);
same('Filespace goes before the file manager of the system', firstApps(PRESET, on({ ...MINT, filespace: 'Filespace' }))[1], 'filespace');
same('the first pins of a new dock', firstApps(FIRST_PINS, on({ ...GNOME, filespace: 'Filespace' })),
    ['firefox', 'filespace', 'org.gnome.TextEditor', 'org.gnome.Calculator', 'org.gnome.Ptyxis']);
same('a wanted app goes before the others of its kind', firstApps(['foot'], on({ foot: 'Foot', 'org.gnome.Console': 'Console' })), ['foot']);
same('one app under two ids', firstApps(['steam', 'com.valvesoftware.Steam'], on({ steam: 'Steam', 'com.valvesoftware.Steam': 'Steam' })), ['steam']);
same('a kind whose first app has the name of another one', firstApps(['x', 'foot', 'kitty'], on({ x: 'Foot', foot: 'Foot', kitty: 'Kitty' })), ['x', 'kitty']);
same('an id with .desktop, and what is no id', firstApps(['steam.desktop', 'steam', '../x', '', 7, null], on({ steam: 'Steam', '../x': 'X' })), ['steam']);
same('the favorites of a start menu on Mint', FIRST_FAVORITES.filter((id) => id in MINT),
    ['firefox', 'nemo', 'org.x.velocitty', 'org.x.editor', 'org.gnome.Calculator']);
same('nothing installed', firstApps(PRESET, on({})), []);

print(failed ? `${failed} failed` : 'all passed');
if (failed) system.exit(1);
