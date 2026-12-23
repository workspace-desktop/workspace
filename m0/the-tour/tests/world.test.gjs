// The tour notes a setting before it changes it. Without a note nothing changes.
//
//   dbus-run-session -- gjs -m m0/the-tour/tests/world.test.gjs
import GLib from 'gi://GLib';
import { read, runIsolated, write } from '../../the-settings/tests/ai-fixture.js';

function check(value, why) { if (!value) throw Error(why); }
async function run() {
    const config = GLib.getenv('THESHELL_CONFIG');
    const theme = GLib.build_filenamev([GLib.get_user_config_dir(), 'theshell', 'theme.css']);
    const accent = () => JSON.parse(read(config)).shell?.accent;
    write(config, JSON.stringify({ shell: { accent: '#111111', other: 1 } }));
    write(theme, '/* before */');
    const { World } = await import('../world.js');
    const world = new World(() => {}, () => {});
    const heard = [];
    let answer = false;
    world.note = (key, value) => { heard.push([key, value, accent(), read(theme)]); return answer; };
    check(await world.change('accent', '#222222') === false, 'no note, no change');
    check(await world.change('theme', '/* after */') === false, 'no note, no theme');
    check(accent() === '#111111' && read(theme) === '/* before */', 'both are as they were');
    answer = true;
    check(await world.change('accent', '#222222') !== false && accent() === '#222222', 'the accent changes');
    check(await world.change('theme', '/* after */') && read(theme) === '/* after */', 'the theme changes');
    check(JSON.stringify(heard.slice(2)) === JSON.stringify([['accent', '#222222', '#111111', '/* before */'],
        ['theme', '/* after */', '#222222', '/* before */']]), 'the note comes before the change');
    check(JSON.parse(read(config)).shell.other === 1, 'other keys stay');
    print('Tour settings tests passed.');
}
if (GLib.getenv('FIXTURE')) await run();
else if (!runIsolated(GLib.filename_from_uri(import.meta.url)[0])) imports.system.exit(1);
