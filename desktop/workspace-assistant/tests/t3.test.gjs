import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { fixtureFolder, read, runIsolated, script, sleep, write } from '../../workspace-settings/tests/ai-fixture.js';
import { cachedThreads, freshThreads, t3Connection, listThreads } from '../t3.js';
import { folder, savePicture } from '../magic-store.js';

function check(value, why) { if (!value) throw Error(why); }
async function run() {
    const home = GLib.get_home_dir(), path = home + '/Projects/Workspace/Workspace';
    const children = ['Trailer', 'Second', 'Empty'].map(name => home + '/Projects/' + name);
    for (const p of children) GLib.mkdir_with_parents(p + '/.git', 0o700);
    GLib.mkdir_with_parents(path + '/.git', 0o700);
    Gio.File.new_for_path(path + '/.git').set_attribute_uint64('time::modified', Math.floor(Date.now()/1000) + 60, 0, null);
    GLib.setenv('PATH', '/usr/bin', true);
    const command = home + '/.t3/bin/t3';
    const calls = home + '/calls';
    const policy = localOnly => write(GLib.getenv('WORKSPACE_CONFIG'), JSON.stringify({ agent: { localOnly } }));
    policy(false);
    const fake = body => script(command, body);
    const connection = t3Connection();
    if (!GLib.find_program_in_path('t3')) {
        let missing;
        connection.listTargets(v => { missing = v.missing; });
        check(missing, 'missing command');
    }
    const item = { projectId: 'project', threadId: 'abc', title: '<b>Send</b>\u202e' + 'x'.repeat(5000), status: 'running',
        link: 'https://app.t3.codes/threads/env/abc', updatedAt: new Date().toISOString() };
    write(home + '/list', JSON.stringify([item, { ...item, readOnly: true }, { ...item, threadId: 'other' }]));
    write(home + '/parent', JSON.stringify([{ ...item, projectId: 'home', title: 'Home thread',
        threadId: 'xyz', link: 't3code://threads/env/xyz', waitingForInput: false, status: 'waiting' }]));
    const show = patch => write(home + '/show', JSON.stringify({ thread: { ...item, ...patch } }));
    const commandBody = `
case "$2" in
list)
  echo "$5" >> "$HOME/reads"
  case "$5" in
    "$HOME/Projects/Workspace/Workspace") cat "$HOME/list";;
    "$HOME/Projects/Empty") echo '[]';;
    "$HOME"*) cat "$HOME/parent";;
    *) echo "No T3 Code project matches '$5'. Pass a project id or a path inside a project." >&2; exit 1;;
  esac;;
show) test "$*" = "thread show --json --messages 0 abc" || exit 1; cat "$HOME/show";;
send|start)
  echo "$*" >> "$HOME/calls"
  cat > "$HOME/input"
  cat "$HOME/reply";;
*) exit 1;;
esac`;
    fake(commandBody);
    let list;
    connection.listTargets(v => { list = v; });
    for (let n = 0; n < 200 && list.loading; n++) await sleep(5);
    const [target] = list.threads;
    check(target.path === path && list.threads.length === 1 && target.busy, 'nested project, busy thread');
    check(target.title.length <= 160 && target.title.startsWith('<b>Send</b> ') && !target.title.includes('\u202e'), 'plain title');
    const second = t3Connection();
    let cached;
    second.listTargets(v => { cached = v; });
    check(cached.loading && cached.threads[0].route === target.route, 'cached before refresh');
    for (let n = 0; n < 200 && cached.loading; n++) await sleep(5);
    check(read(home + '/reads').trim().split('\n').length === 3, 'one warm lookup');
    await second.stop();
    connection.more(children);
    for (let n = 0; n < 200 && list.loading; n++) await sleep(5);
    const parent = list.threads.find(t => t.id === 'xyz');
    check(list.threads.length === 2 && parent.root === home && parent.busy && !parent.waiting, 'parent merged, background waiting');
    check(list.verified.size === 1 && list.verified.get(path) === 'project' &&
        children.every(p => list.loaded.has(p) && !list.verified.has(p)), 'only proven projects');
    const picture = { save_to_png_bytes: () => new GLib.Bytes([1, 2, 3]) };
    const draft = { target, message: 'Hello\n--option', picture, allowed: () => true };
    const send = (patch, signal = new Gio.Cancellable()) => connection.sendDraft({ ...draft, ...patch }, signal);
    for (const path of children)
        check((await send({ target: { kind: 'project', path, projectId: 'home' } })).state === 'failed' && !read(calls), 'reject parent alias');
    show({ title: 'Renamed', pendingRequestCount: 0 });
    const renamed = await send();
    check(renamed.state === 'changed' && renamed.target.title === 'Renamed' && renamed.target.root === path &&
        !read(calls), 'review the current title in the same project before sending');
    show({ title: 'Renamed', pendingRequestCount: 0, link: 't3code://threads/other/abc' });
    check((await send()).state === 'failed' && !read(calls), 'route changes still fail');
    show({ pendingQuestionRequestIds: ['one'] });
    check((await send()).state === 'changed' && !read(calls), 'warn before answering');
    write(home + '/reply', '{"threadId":"abc","delivery":"answered"}');
    check((await send({ answer: true })).delivery === 'answered', 'confirmed answer');
    const input = read(home + '/input');
    const file = input.split('computer: ')[1];
    check(input.startsWith('Hello\n--option\n') && file.startsWith(folder() + '/crop-') &&
        read(calls) === 'thread send --json abc -\n', 'message and file via stdin');
    const mode = path => Gio.File.new_for_path(path).query_info('unix::mode', 0, null).get_attribute_uint32('unix::mode') & 0o777;
    check(mode(file) === 0o600 && mode(folder()) === 0o700, 'private crop');
    Gio.File.new_for_path(file).set_attribute_uint64('time::modified', 1, 0, null);
    savePicture(picture);
    check(!read(file), 'age limit');
    for (let i = 0; i < 15; i++) savePicture(picture);
    const files = Gio.File.new_for_path(folder()).enumerate_children('standard::name', 0, null);
    let count = 0;
    for (let f; (f = files.next_file(null));) if (f.get_name().endsWith('.png')) count++;
    check(count === 12, 'count limit');
    show({ readOnly: true });
    check((await send()).state === 'failed', 'read only');
    show({});
    check((await send()).state === 'failed', 'missing question state');
    write(home + '/list', JSON.stringify([{ ...item, waitingForInput: true }]));
    check((await send()).state === 'changed', 'waiting state in list only');
    show({ pendingRequestCount: 0, status: 'waiting' });
    write(home + '/reply', '{"threadId":"abc","delivery":"queued"}');
    check((await send()).delivery === 'queued', 'busy queue');
    write(home + '/reply', '{"threadId":"abc","projectId":"project"}');
    check((await send({ target: { kind: 'project', path, projectId: 'project' } })).route === 'env/abc' &&
        read(calls).includes('thread start --json project -'), 'start and resolve link');
    write(home + '/reply', 'bad reply');
    const before = read(calls);
    check((await send()).state === 'unknown' && read(calls) === before + 'thread send --json abc -\n', 'no retry');
    policy(true);
    check((await send()).state === 'failed', 'local only');
    policy(false);
    fake(commandBody.replace('cat "$HOME/reply"', 'exec sleep 5'));
    const signal = new Gio.Cancellable();
    const previous = read(calls);
    const pending = send({}, signal);
    for (let n = 0; n < 100 && previous === read(calls); n++) await sleep(5);
    signal.cancel();
    check((await pending).state === 'unknown', 'cancel after dispatch');
    for (const body of ['exit 1', 'exec sleep 5']) {
        fake(body);
        let failed = false;
        try { await listThreads(path, new Gio.Cancellable(), 40); } catch { failed = true; }
        check(failed, 'failure or timeout');
    }
    // A folder that answers replaces what was saved for it. Its root stays open.
    const row = (id, projectId) => ({ threadId: id, projectId, title: id, link: 't3code://threads/env/' + id,
        status: 'completed', waitingForInput: false, updatedAt: new Date().toISOString() });
    fake(`echo '${JSON.stringify([row('n1', 'new')])}'`);
    const both = await freshThreads(['/a', '/a/b'], new Gio.Cancellable(), 2000);
    check(both.flat().length === 1 && both.flat()[0].root === null, 'one project behind two folders');
    check(cachedThreads().filter(t => t.id === 'n1').length === 1, 'saved once');
    fake("echo '[]'");
    const kept = cachedThreads().length;
    await freshThreads(['/a', '/a/b'], new Gio.Cancellable(), 2000);
    check(cachedThreads().length === kept - 1 && !cachedThreads().some(t => t.id === 'n1'), 'an empty answer clears the saved ones');
    fake('exit 1');
    const offline = t3Connection();
    offline.listTargets(v => { cached = v; });
    for (let n = 0; n < 200 && cached.loading; n++) await sleep(5);
    check(cached.threads.length && cached.offline, 'offline even with cached rows');
    check((await send()).offline, 'failed preflight');
    await offline.stop();
    fake(`trap 'echo term > "$HOME/term"; exit 0' TERM
echo started > "$HOME/started"
while true; do sleep .02; done`);
    const stop = new Gio.Cancellable();
    const readPending = listThreads(path, stop).catch(() => null);
    for (let n = 0; n < 200 && !read(home + '/started'); n++) await sleep(5);
    stop.cancel();
    await readPending;
    check(read(home + '/term')?.startsWith('term\n'), 'wrapper had time to clean up');
    // A command that ignores TERM ends too, even when Core kills the program that asked.
    // sh reports the end of its sleep. Into the pipe of a killed program that
    // would end the sh itself, before its trap runs.
    fake(`exec 2>/dev/null
trap 'echo term > "$HOME/term"' TERM
rm "$HOME/term"
echo $$ > "$HOME/pid"
while true; do sleep .02; done`);
    const asks = home + '/asks.js';
    write(asks, `import Gio from 'gi://Gio';
import { listThreads } from '${GLib.path_get_dirname(import.meta.url)}/../t3.js';
await listThreads('${path}', new Gio.Cancellable(), 60000);`);
    const program = Gio.Subprocess.new(['gjs', '-m', asks], 0);
    for (let n = 0; n < 400 && !read(home + '/pid'); n++) await sleep(20);
    const pid = read(home + '/pid')?.trim();
    // A container without an init process keeps an ended one as a zombie.
    const lives = () => /^State:\s+[^ZX\s]/m.test(read('/proc/' + pid + '/status') ?? '');
    check(pid && lives() && !read(home + '/term'), 'the command runs');
    program.force_exit();
    for (let n = 0; n < 100 && !read(home + '/term'); n++) await sleep(20);
    check(read(home + '/term'), 'the command hears that nobody waits for it');
    for (let n = 0; n < 250 && lives(); n++) await sleep(20);
    check(!lives(), 'and ends');
    await connection.stop();
    print('T3 connection tests passed.');
}
if (fixtureFolder()) await run();
else if (!runIsolated(GLib.filename_from_uri(import.meta.url)[0])) imports.system.exit(1);
