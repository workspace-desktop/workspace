import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { fixtureFolder, read, runIsolated, script, sleep, write } from '../../workspace-settings/tests/ai-fixture.js';
import { answer, findProject, findThreads, repository } from '../threads.js';

function check(value, why) { if (!value) throw Error(why); }
const thread = (title, folder, updated) => ({ title, path: '/p/' + folder, root: '/p/' + folder, updated,
    id: title, projectId: folder, route: 'env/' + title.replace(/\W/g, '') });
const all = [
    thread('Polish media controls and shell UI', 'Workspace', 5),
    thread('Find Existing Launch Trailer', 'Workspace', 4),
    thread('Replace GTK With Rust UI', 'Workspace', 3),
    thread('Login page', 'horizon-launcher', 9),
    thread('Trailer music', 'Workspace-Trailer', 2),
];
const paths = ['/p/Workspace', '/p/Workspace-Trailer', '/p/horizon-launcher', '/p/t3code', '/p/empty'];

async function run() {
    for (const [said, want] of [['workspace', 'Workspace'], ['work space', 'Workspace'], ['t3 code', 't3code'],
        ['workspace trailer', 'Workspace-Trailer'], ['worspace', 'Workspace']])
        check(findProject(said, paths) === '/p/' + want, said);
    check(!findProject('kitchen', paths) && !findProject('', paths), 'no such project');
    for (const [said, want] of [['launch trailer', 'Find Existing Launch Trailer'], ['the gtk', 'Replace GTK With Rust UI'],
        ['media control', 'Polish media controls and shell UI'], ['horizon login', 'Login page'], ['trailer', 'Find Existing Launch Trailer']])
        check(findThreads(said, all)[0]?.title === want, `${said}: ${findThreads(said, all)[0]?.title}`);
    check(!findThreads('shopping list', all).length && !findThreads('the', all).length, 'nothing close');

    const asked = [];
    const found = { cached: () => all.slice(), paths: () => paths, repo: p => p === '/p/Workspace' ? 'SilasVogt/Workspace' : null,
        fresh: async list => { asked.push(...list); return list.map(p => p === '/p/empty' ? [] : all.filter(t => t.path === p)); } };
    const ask = (want, name, message) => answer({ want, name, message }, found);
    let r = await ask('open', 'workspace');
    check(r.link === 't3code://threads/env/PolishmediacontrolsandshellUI' && r.say === 'Opened "Polish media controls and shell UI".', r.say);
    check(asked.join() === '/p/Workspace', 'the newest thread of a project comes from T3 Code');
    r = await ask('open', 'launch trailer');
    check(asked.length === 1 && r.link.endsWith('FindExistingLaunchTrailer'), 'a known title needs no lookup');
    r = await ask('open', 'trailer');
    check(r.say.endsWith('Another thread has that name.'), r.say);
    check((await ask('open', '')).link.endsWith('Loginpage'), 'the newest of all');
    r = await answer({ want: 'open' }, { ...found, cached: () => [] });
    check(r.say === 'Opened "Login page".', 'the newest of all with an empty cache: ' + r.say);
    for (const name of ['', 'workspace', 'launch trailer']) {
        r = await answer({ want: 'open', name }, { ...found, fresh: async list => list.map(() => []) });
        check(name === 'launch trailer' ? r.link : !r.link, 'no old thread of a project that answered: ' + name + r.say);
    }
    r = await ask('tell', 'gtk', 'Fix & test "it"?');
    check(r.link === 't3code://threads/env/ReplaceGTKWithRustUI?prompt=Fix%20%26%20test%20%22it%22%3F' && r.say.includes('Press Enter'), r.link);
    r = await ask('open', 'shopping list');
    check(!r.link && r.say === 'I found no T3 Code thread called "shopping list".', r.say);
    check((await ask('new', 'workspace', 'Hi')).link === 't3code://new?prompt=Hi&repo=SilasVogt%2FWorkspace', 'project of a new thread');
    check((await ask('new', '', '')).link === 't3code://new', 'empty draft');
    check((await ask('new', 'horizon launcher', '')).say === 'Here is a new thread. Pick horizon-launcher as its project.', 'no repository');
    check((await ask('new', 'kitchen', '')).say.includes('no project called "kitchen"'), 'unknown project');
    const down = { ...found, fresh: async list => list.map(() => null) };
    check((await answer({ want: 'open', name: 'workspace' }, down)).link.includes('Polish'), 'T3 Code is away, so the last list counts');
    for (const name of ['', 'shopping list']) {
        r = await answer({ want: 'open', name }, { ...down, cached: () => [] });
        check(!r.link && r.say.startsWith("I couldn't reach T3 Code."), 'no answer is not an empty list: ' + r.say);
    }
    for (const [config, want] of [['[remote "origin"]\n\turl = git@github.com:a/b.git\n', 'a/b'],
        ['[remote "origin"]\n url = https://github.com/a/b.c\n', 'a/b.c'], ['[remote "up"]\n url = https://github.com/x/y\n', null],
        ['[remote "origin"]\n url = https://evil.example/a/b\n', null]]) check(repository(config) === want, config);

    // The whole way, with a made-up T3 Code.
    const home = GLib.get_home_dir(), path = home + '/Projects/Demo';
    GLib.mkdir_with_parents(path + '/.git', 0o700);
    write(GLib.getenv('WORKSPACE_CONFIG'), JSON.stringify({ agent: { localOnly: false } }));
    script(home + '/.t3/bin/t3', `echo '${JSON.stringify([{ projectId: 'p', threadId: 'abc', title: 'First', status: 'completed',
        link: 't3code://threads/env/abc', updatedAt: new Date().toISOString(), waitingForInput: false }])}'`);
    script(home + '/app', 'echo "$*" >> "$HOME/links"');
    write(home + '/.local/share/applications/t3.desktop', `[Desktop Entry]\nType=Application\nName=T3 Code\nExec=${home}/app %U\nMimeType=x-scheme-handler/t3code;\n`);
    write(home + '/.config/mimeapps.list', '[Default Applications]\nx-scheme-handler/t3code=t3.desktop\n');
    const program = Gio.File.new_for_uri(import.meta.url).get_parent().get_parent().get_child('run-thread.sh').get_path();
    const open = async request => {
        const launcher = new Gio.SubprocessLauncher({ flags: Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE });
        launcher.setenv('CORE_WAYLAND_DISPLAY', 'wayland-nonexistent', true);
        const child = launcher.spawnv([program]);
        const out = await new Promise((resolve, reject) => child.communicate_utf8_async(JSON.stringify(request), null, (c, res) => {
            try { resolve(c.communicate_utf8_finish(res)[1]); } catch (e) { reject(e); }
        }));
        return JSON.parse(out.trim().split('\n').at(-1));
    };
    r = await open({ want: 'tell', name: 'demo', message: 'Run the tests' });
    check(r.opened && r.say === 'Your message is in "First". Press Enter to send it.', JSON.stringify(r));
    for (let i = 0; i < 100 && !read(home + '/links'); i++) await sleep(10);
    check(read(home + '/links') === 't3code://threads/env/abc?prompt=Run%20the%20tests\n', read(home + '/links'));
    write(home + '/.config/mimeapps.list', '');
    GLib.unlink(home + '/.local/share/applications/t3.desktop');
    r = await open({ want: 'open', name: 'demo' });
    check(!r.opened && r.say === 'No app on this computer opens T3 Code links.', JSON.stringify(r));
    write(GLib.getenv('WORKSPACE_CONFIG'), JSON.stringify({ agent: { localOnly: true } }));
    r = await open({ want: 'open', name: 'demo' });
    check(!r.opened && read(home + '/links').split('\n').length === 2, 'local only opens nothing');
    print('Threads are found by project and title, and only opened.');
}

if (fixtureFolder()) await run();
else if (!runIsolated(GLib.filename_from_uri(import.meta.url)[0])) imports.system.exit(1);
