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

    // "Show me" arranges the practice windows and nobody's own.
    let calls = [];
    world.activate = async (ws) => { calls.push(['activate', ws]); };
    world.setLayout = async (ws, mode) => { calls.push([ws, mode]); };
    const show = async (active, windows) => {
        calls = [];
        world.state = { ...world.state, active, windows: windows.map(([workspace, sample]) => ({ workspace, sample })) };
        await world.show(['layout', 'tiled']);
        return JSON.stringify(calls);
    };
    check(await show(1, [[0, false], [1, true], [1, true]]) === '[[1,"tiled"]]', 'the practice workspace is showing');
    check(await show(0, [[0, false], [1, true], [1, true]]) === '[[1,"tiled"],["activate",1]]', 'it arranges them, then goes there: the switch can renumber');
    check(await show(0, [[0, false], [0, true], [1, true]]) === '[[1,"tiled"],["activate",1]]', 'a practice window among others does not count');
    let refused = false;
    try { await show(0, [[0, false], [0, true]]); } catch { refused = true; }
    check(refused && !calls.length, 'without such a workspace nothing moves');

    // Everybody who asks for the windows waits for the read that is under way.
    let reads = 0;
    const { readWindows } = world;
    let finish = null;
    world.readWindows = () => { reads++; return new Promise((r) => { finish = r; }); };
    const first = world.windows();
    check(world.windows() === first && reads === 1 && world.again, 'one read for both, and once more after it');
    finish();
    await first;
    world.reading = null;
    world.readWindows = readWindows;
    await world.windows();
    check(world.reading === null, 'without a Core the read ends too');
    // A room that is left while it starts stays left.
    const starting = world.start();
    world.stop();
    check(await starting === false && !world.running && !world.subs.length, 'nothing runs after stop()');
    print('Tour settings tests passed.');
}
if (GLib.getenv('FIXTURE')) await run();
else if (!runIsolated(GLib.filename_from_uri(import.meta.url)[0])) imports.system.exit(1);
