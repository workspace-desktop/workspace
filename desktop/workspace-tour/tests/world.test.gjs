// The tour notes a setting before it changes it. Without a note nothing changes.
//
//   dbus-run-session -- gjs -m desktop/workspace-tour/tests/world.test.gjs
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { fixtureFolder, link, read, runIsolated, write } from '../../workspace-settings/tests/ai-fixture.js';
import { changedNotes, unnoted } from '../state.js';

function check(value, why) { if (!value) throw Error(why); }
async function run() {
    const config = GLib.getenv('WORKSPACE_CONFIG');
    const theme = GLib.build_filenamev([GLib.get_user_config_dir(), 'workspace', 'theme.css']);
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

    // A theme with an accent of its own sets it, and the person's color comes back.
    const themeFile = (name) => read(GLib.build_filenamev([GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]), '..', '..', 'config', 'themes', `${name}.css`]));
    const shell = () => JSON.stringify(JSON.parse(read(config)).shell);
    const [meadow, garden] = [themeFile('meadow'), themeFile('garden')];
    const blue = '{"other":1,"accent":"#386bd4","accentFromTheme":{"value":"#386bd4","previous":"#222222"}}';
    heard.length = 0;
    check(await world.change('theme', meadow) && shell() === blue, `Meadow brings its accent, ${shell()}`);
    check(JSON.stringify(heard.map(([key, value]) => [key, value])) === JSON.stringify([['theme', meadow], ['accent', '["#386bd4","#222222"]']])
        && heard[1][2] === '#222222' && heard[1][3] === '/* after */', 'both are noted before anything changes');
    const noted1 = [world.value('accent'), world.value('theme')];
    check(await world.change('theme', garden) && shell() === '{"other":1,"accent":"#222222"}', 'the next theme gives the color back');
    // Undoing the lesson: each note on its own, in either order.
    check(await world.change('accent', noted1[0], { back: true }) !== false && await world.change('theme', noted1[1], { back: true })
        && shell() === blue && read(theme) === meadow, 'the accent of the theme comes back as such');
    check(await world.change('accent', '#333333') !== false && shell() === '{"other":1,"accent":"#333333"}', 'a pick replaces it');
    await world.change('theme', garden);
    check(await world.change('theme', meadow, { back: true }) && shell() === '{"other":1,"accent":"#333333"}', 'putting the theme back leaves a picked accent');
    answer = 'accent';
    world.note = (key) => key !== answer;
    await world.change('theme', garden, { back: true });
    check(await world.change('theme', meadow) === false && read(theme) === garden && shell() === '{"other":1,"accent":"#333333"}', 'no note of the accent, no theme');
    world.note = () => true;
    await world.change('accent', null);
    check(await world.change('theme', meadow) && await world.change('theme', garden) && shell() === '{"other":1}', 'no accent of one\'s own comes back as none');
    // Another program picks a color right after the note.
    world.note = (key) => { if (key === 'accent') write(config, '{"shell":{"other":1,"accent":"#444444"}}'); return true; };
    check(await world.change('theme', meadow) === false && read(theme) === garden && shell() === '{"other":1,"accent":"#444444"}', 'a color picked in the meantime stays');
    world.note = () => true;
    // The theme cannot be written: a folder sits where its new text goes.
    const inTheWay = Gio.File.new_for_path(`${theme}.tour-next`);
    inTheWay.make_directory(null);
    let failed = false;
    try { await world.change('theme', meadow); } catch (e) { failed = true; }
    inTheWay.delete(null);
    check(failed && read(theme) === garden && shell() === '{"other":1,"accent":"#444444"}', 'without the theme there is no new accent');
    // Older tours saved just the color and left the theme record in place.
    const interrupted = JSON.stringify({ shell: { ...JSON.parse(blue), accent: '#55aa55' } });
    write(config, interrupted);
    inTheWay.make_directory(null);
    try { await world.change('theme', meadow); } catch { /* the destination is blocked */ }
    inTheWay.delete(null);
    check(JSON.stringify(JSON.parse(read(config)).shell.accentFromTheme) === JSON.stringify(JSON.parse(blue).accentFromTheme)
        && accent() === '#55aa55', 'a failed theme write preserves the record needed by the earlier tour');
    check(await world.change('theme', meadow, { back: true }), 'put the original theme back first');
    check(await world.change('accent', '#386bd4', { back: true }) && shell() === blue, 'a plain undo note restores the theme record');
    check(await world.change('theme', garden) && accent() === '#222222', 'leaving Meadow restores the user color after recovery');
    // Both recovery attempts failed. A discarded preview must still restore
    // the saved theme record, even if the tour quits during the preview.
    const legacy = { accent: { was: '#386bd4', now: '#55aa55' } };
    for (const change of [['theme', garden], ['theme', meadow], ['accent', '#333333']]) {
        write(config, interrupted);
        await world.change('theme', meadow, { back: true });
        const retry = world.notes(legacy, ['accent', 'theme']);
        check(retry.accent.was === '["#386bd4","#222222"]' && legacy.accent.was === '#386bd4',
            'upgrade the pending note before the next change');
        let saved;
        world.note = (key, value) => {
            retry[key].next = value;
            saved = JSON.stringify(retry);
            return true;
        };
        check(await world.change(...change, { accentUndo: retry.accent }), 'try a new look after failed recovery');
        world.note = () => true;
        const restored = JSON.parse(saved);
        check(await world.change('accent', restored.accent.was, { back: true }) && shell() === blue,
            'discarding the preview restores the complete original theme record');
        check(await world.change('theme', garden) && accent() === '#222222', 'leave the restored theme with the original user color');
    }
    write(config, interrupted);
    check(await world.change('accent', '#386bd4') && await world.change('theme', garden)
        && shell() === '{"other":1,"accent":"#386bd4"}', 'picking the same blue by hand clears the stale record');
    world.note = () => { throw Error('a damaged note must not be recorded'); };
    for (const bad of [42, '[', '[]', '[false,null]', '["#112233",{}]', '["#112233",""]'])
        check(await world.change('accent', bad, { back: true }) === false && accent() === '#386bd4', 'ignore a damaged undo note');
    world.note = () => true;
    // The last lesson could not restore red after trying green. Keep Meadow in the next one.
    const red = '#dd0000';
    const green = '#008800';
    const keys = ['accent', 'theme'];
    const left = { accent: { was: red, now: green } };
    await world.change('accent', green);
    const undo = world.notes(left, keys);
    world.note = (key, value) => { undo[key].next = value; return true; };
    check(await world.change('theme', meadow, { accentUndo: undo.accent }), 'try Meadow after a failed undo');
    for (const k of changedNotes(undo, 'theme', green, world.value('accent'))) delete undo[k].left;
    check(unnoted(undo, keys) === null, 'keeping Meadow retires the earlier note');
    world.note = () => true;
    check(await world.change('theme', garden) && accent() === red, 'leaving the kept theme restores red, not the earlier preview');
    await world.change('theme', meadow);
    const preview = world.value('accent');
    const previous = world.notes({ accent: { was: red, now: preview } }, keys);
    world.note = (key, value) => { previous[key].next = value; return true; };
    check(await world.change('theme', meadow, { accentUndo: previous.accent })
        && changedNotes(previous, 'theme', preview, world.value('accent')).includes('accent'), 'keep the same theme after failed undo');
    world.note = () => true;
    check(await world.change('theme', 42, { back: true }) === false && read(theme) === meadow, 'ignore a damaged theme note');
    await world.change('accent', green);
    const pending = world.notes(left, keys).accent;
    await world.change('accent', '#abcdef');
    check(await world.change('theme', meadow, { accentUndo: pending }) && await world.change('theme', garden)
        && accent() === '#abcdef', 'a new choice supersedes the earlier undo');
    await world.change('accent', null);

    // A linked theme.css stays a link, with the mode of its file. Links that lead nowhere stay as well.
    const dotfile = `${GLib.get_home_dir()}/dotfiles/theme.css`;
    const isLink = (path) => GLib.file_test(path, GLib.FileTest.IS_SYMLINK);
    write(dotfile, garden, 0o600);
    link(theme, dotfile);
    const mode = () => Gio.File.new_for_path(dotfile).query_info('unix::mode', 0, null).get_attribute_uint32('unix::mode') & 0o777;
    check(await world.change('theme', meadow) && isLink(theme) && read(dotfile) === meadow && mode() === 0o600, 'the theme goes through the link');
    check(await world.change('theme', garden) && read(dotfile) === garden, 'and back');
    link(theme, theme);
    failed = false;
    try { await world.change('theme', meadow); } catch (e) { failed = true; }
    check(failed && isLink(theme) && !accent(), 'a loop gets neither the theme nor its accent');
    write(theme, garden);

    // "Show me" arranges the practice windows and nobody's own.
    let calls = [];
    world.activate = async (ws) => { calls.push(['activate', ws]); };
    world.setLayout = async (ws, mode) => { calls.push([ws, mode]); };
    let room = true;
    const noted = [];
    world.noteLayout = (ws, mode) => { noted.push([ws, mode, calls.length]); return room; };
    const show = async (active, windows) => {
        calls = [];
        world.state = { ...world.state, active, windows: windows.map(([workspace, sample]) => ({ workspace, sample })) };
        await world.show(['layout', 'tiled']);
        return JSON.stringify(calls);
    };
    check(await show(1, [[0, false], [1, true], [1, true]]) === '[[1,"tiled"]]', 'the practice workspace is showing');
    check(await show(0, [[0, false], [1, true], [1, true]]) === '[[1,"tiled"],["activate",1]]', 'it arranges them, then goes there: the switch can renumber');
    check(await show(0, [[0, false], [0, true], [1, true]]) === '[[1,"tiled"],["activate",1]]', 'a practice window among others does not count');
    world.practice = () => 2;
    check(await show(1, [[1, true], [2, true]]) === '[[2,"tiled"],["activate",2]]', 'the workspace of the note comes before one a window was moved to');
    world.practice = () => 0;
    check(await show(1, [[0, false], [1, true]]) === '[[1,"tiled"]]', 'a new number');
    noted.length = 0;
    world.practice = () => 1;
    let kept = false;
    try { await show(1, [[1, true], [1, false], [2, true]]); } catch { kept = true; }
    check(kept && !calls.length && !noted.length, 'somebody else\'s window joined: the note stays with that workspace');
    world.practice = null;
    let refused = false;
    try { await show(0, [[0, false], [0, true]]); } catch { refused = true; }
    check(refused && !calls.length, 'without such a workspace nothing moves');
    check(JSON.stringify(noted) === '[]', 'and nothing is noted');
    await show(1, [[1, true]]);
    check(JSON.stringify(noted) === '[[1,"tiled",0]]', 'the note comes before the layout');
    room = refused = false;
    try { await show(1, [[1, true]]); } catch { refused = true; }
    check(refused && !calls.length, 'no note, no layout');

    // The note of a layout goes only when the layout is back.
    const { workspaces } = world;
    let asked = 0;
    const answers = (f) => { asked = 0; world.workspaces = async () => { const mode = f(asked++); return mode && { layouts: ['floating', mode], windows: [] }; }; };
    answers((i) => (i < 3 ? 'floating' : 'tiled'));
    check(await world.arranged(1, 'tiled') && asked === 4, 'it waits until the layout is there');
    answers(() => null);
    check(!await world.arranged(1, 'tiled') && asked === 1, 'no answer ends the wait');
    answers(() => 'floating');
    check(!await world.arranged(1, 'tiled') && asked === 21, 'a layout that does not come ends it too');
    world.workspaces = workspaces;

    // A letter that arrives after its room closed, also behind the next room's letter.
    const replies = [];
    const closed = [];
    const real = Gio.DBus.session.call;
    Gio.DBus.session.call = (...a) => {
        if (a[3] === 'Notify') replies.push(a.at(-1));
        else closed.push(a[4].deepUnpack()[0]);
    };
    const reply = (at, id) => replies[at]({ call_finish: () => { if (!id) throw Error('no answer'); return new GLib.Variant('(u)', [id]); } }, null);
    world.sendLetter('one', '', 'Open');
    world.stop();
    world.sendLetter('two', '', 'Open');
    reply(1, 22);
    reply(0, 11);
    check(world.letterId === 22 && `${closed}` === '11', 'only the late letter closes');
    world.stop();
    check(world.letterId === 0 && `${closed}` === '11,22', 'leaving closes the other');
    world.sendLetter('three', '', 'Open');
    world.stop();
    world.sendLetter('four', '', 'Open');
    reply(3, 44);
    reply(2, 0);
    check(world.letterId === 44, 'a late error leaves the new letter');
    world.letterId = 0;
    Gio.DBus.session.call = real;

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
if (fixtureFolder()) await run();
else if (!runIsolated(GLib.filename_from_uri(import.meta.url)[0])) imports.system.exit(1);
