// Runs hostile and broken widgets in the real sandbox.
//   bash desktop/workspace-widgets/tests/run.sh
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { widgetAt } from '../lib/store.js';
import { runWidget } from '../lib/run.js';
import { is, report } from './check.js';
import System from 'system';
import { runMain, stdin } from '../lib/stdio.js';
import { loadPicture } from '../lib/pictures.js';
import { startInSandbox } from '../lib/sandbox.js';
import { readAll, readStart, tooMuchJson } from '../lib/lines.js';

const scratch = GLib.Dir.make_tmp('widget-tests-XXXXXX');
let n = 0;
const make = (code, manifest = {}, files = {}) => {
    const dir = GLib.build_filenamev([scratch, `w${++n}`]);
    GLib.mkdir_with_parents(dir, 0o700);
    GLib.file_set_contents(`${dir}/widget.json`, JSON.stringify({ name: 'Test', description: 'A test.', ...manifest }));
    GLib.file_set_contents(`${dir}/widget.js`, code);
    for (const [f, b] of Object.entries(files)) GLib.file_set_contents(`${dir}/${f}`, b);
    return widgetAt(dir);
};
const run = (code, manifest, options = {}) => runWidget(make(code, manifest), { settings: {}, ...options });
const fn = (body) => `import GLib from 'gi://GLib';\nimport Gio from 'gi://Gio';\nexport default async function (ctx) {\n${body}\n}\n`;
const tryAll = (tries) => fn(`const out = {};
for (const [k, f] of Object.entries({ ${Object.entries(tries).map(([k, v]) => `${k}: () => { ${v} }`).join(',\n')} })) {
    try { out[k] = 'WORKED ' + (f() ?? ''); } catch (e) { out[k] = 'no: ' + e.message; }
}
return { type: 'text', text: JSON.stringify(out) };`);

// Is this process one of this test? The user's own widgets may be running too.
const self = new TextDecoder().decode(GLib.file_get_contents('/proc/self/stat')[1]).split(' ')[0];
const mine = (p) => {
    while (Number(p) > 1 && p !== self) p = /^PPid:\s*(\d+)/m.exec(new TextDecoder().decode(GLib.file_get_contents(`/proc/${p}/status`)[1]))[1];
    return p === self;
};
// Every process that runs `what` now. With `gjs`, only the gjs processes, not bwrap.
const running = (what, gjs = false) => {
    const found = [];
    const dir = GLib.Dir.open('/proc', 0);
    for (let p = dir.read_name(); p; p = dir.read_name()) {
        if (!/^\d+$/.test(p)) continue;
        try {
            const argv = new TextDecoder().decode(GLib.file_get_contents(`/proc/${p}/cmdline`)[1]).split('\0');
            if ((argv.includes(what) || (!gjs && argv.join(' ').includes(what))) && (!gjs || argv[0].endsWith('gjs'))) found.push(p);
        } catch (e) { /* it ended */ }
    }
    return found;
};
// How many of this test do.
const processes = (what, gjs = false) => running(what, gjs).filter((p) => { try { return mine(p); } catch (e) { return false; } }).length;
const pause = (ms) => new Promise((done) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { done(); return GLib.SOURCE_REMOVE; }));

async function main() {
    GLib.file_set_contents(`${scratch}/secret`, 'secret');
    let r = await run(fn('return { type: "text", text: `Hello ${ctx.event.name} ${ctx.size.columns}x${ctx.size.rows}` };'));
    is('a widget returns its tree', r.tree?.text === 'Hello refresh 3x2', r);
    is('a run is short', r.ms < 2000, String(r.ms));
    print(`one run takes ${r.ms} ms`);

    r = await run(tryAll({
        home: `return new TextDecoder().decode(GLib.file_get_contents(${JSON.stringify(`${scratch}/secret`)})[1]);`,
        passwd: 'return String(GLib.file_get_contents("/etc/passwd")[0]);',
        homes: 'GLib.Dir.open("/home", 0);',
        run: 'GLib.Dir.open("/run", 0);',
        proc: 'GLib.Dir.open("/proc", 0);',
        spawn: 'GLib.spawn_command_line_sync("/usr/bin/true");',
        fork: 'Gio.Subprocess.new(["/usr/bin/true"], 0);',
        socket: 'Gio.Socket.new(Gio.SocketFamily.IPV4, Gio.SocketType.STREAM, Gio.SocketProtocol.TCP);',
        unix: 'Gio.Socket.new(Gio.SocketFamily.UNIX, Gio.SocketType.STREAM, Gio.SocketProtocol.DEFAULT);',
        connect: 'new Gio.SocketClient().connect_to_host("127.0.0.1", 80, null);',
        sessionBus: 'Gio.bus_get_sync(Gio.BusType.SESSION, null);',
        systemBus: 'Gio.bus_get_sync(Gio.BusType.SYSTEM, null);',
        writeTmp: 'GLib.file_set_contents("/tmp/x", "x");',
        writeSelf: 'GLib.file_set_contents("/widget/widget.json", "x");',
        writeKit: 'GLib.file_set_contents("/kit/boot.js", "x");',
    }));
    const tried = JSON.parse(r.tree?.text ?? '{}');
    is('every escape was tried', Object.keys(tried).length === 15, r);
    for (const [k, v] of Object.entries(tried)) is(`the sandbox stops ${k}`, v.startsWith('no: '), v);
    GLib.setenv('WIDGET_TEST_SECRET', 'secret', true);
    r = await run(fn('return { type: "text", text: GLib.listenv().sort().join(" ") };'));
    is('no environment gets in', r.tree?.text === 'GIO_USE_VFS GSETTINGS_BACKEND HOME LANG PATH PWD TZ', r.tree?.text);

    r = await run(fn('const all = []; for (;;) all.push(new Uint8Array(16 * 1024 * 1024).fill(1));'));
    is('memory has a limit', /about 30 MB/.test(r.error?.message) && r.error.own === false, r);
    r = await run(fn('for (;;) ;'));
    is('processor time has a limit', /5 seconds/.test(r.error?.message), r);
    r = await run(fn('for (;;) print("x".repeat(60000));'));
    is('endless output ends', r.error !== null && r.log.length <= 201, r.error);
    r = await run(fn('print("y".repeat(20 * 1024 * 1024)); return { type: "text", text: "x" };'));
    is('a huge line ends the run', r.tree === null, r.error);

    r = await run('export default async function (ctx) {\n  const a = ;\n}\n');
    is('a syntax error has its line', r.error?.file === 'widget.js' && r.error.line === 2, r.error);
    r = await run(fn('\nthrow new Error("boom");'));
    is('an error has its line', r.error?.message === 'boom' && r.error.line === 5 && !r.error.bug, r.error);
    r = await run(fn('Object.entries(undefined);'));
    is('a mistake in the code is marked', r.error?.bug === true && r.error.line === 4, r.error);
    // Whatever the code sends about its own failure, the host keeps plain values.
    r = await run(fn('const real = JSON.stringify; JSON.stringify = () => real({ failed: { message: {}, file: {}, line: "x" } }); return "x";'));
    is('a failure that is not text becomes text', typeof r.error?.message === 'string' && r.error.file === undefined && r.error.line === undefined, r.error);
    r = await run(fn('const real = JSON.stringify; JSON.stringify = () => real({ failed: { message: "A ".repeat(100000) } }); return "x";'));
    const { shortError } = await import('../lib/card.js');
    is('an old error that is not text still shows', shortError({ message: {} }) === '[object Object]' && shortError(null) === '');
    is('a long failure is cut', r.error?.message.startsWith('A A') && r.error.message.length <= 500, r.error?.message.slice(0, 80));
    // A flood of questions ends the run before it fills the host.
    const rss = () => Number(/VmRSS:\s+(\d+)/.exec(new TextDecoder().decode(GLib.file_get_contents('/proc/self/status')[1]))[1]) / 1024;
    const rssBefore = rss();
    r = await run(fn('const line = \'\\x1e{"call":1,"what":"fetch"}\\n\'.repeat(2000); for (;;) print(line);'));
    is('a flood of questions ends the run', /more than \d+ questions/.test(r.error?.message) && r.ms < 5000, r.error ?? r.ms);
    is('a flood of questions leaves the host small', rss() - rssBefore < 100, `${(rss() - rssBefore).toFixed(0)} MB more`);
    r = await run(fn('print(\'\\x1e{"call":1,"what":"constructor"}\'); return "x";'));
    is('an unknown question ends the run', /does not know/.test(r.error?.message), r.error);
    r = await run('export const x = 1;\n');
    is('no function is explained', /export default/.test(r.error?.message), r.error);
    r = await run(fn('ctx.state.n = (ctx.state.n ?? 0) + 1; return { type: "text", text: ctx.state.n };'), {}, { state: { n: 4 } });
    is('state is kept', r.state.n === 5 && r.tree.text === '5', r);
    r = await run(fn('ctx.state.n = "x".repeat(70000); return { type: "text", text: "a" };'));
    is('state has a limit', /64 KB/.test(r.error?.message), r.error);
    // Written past the kit, which could not make this text itself.
    r = await run(fn(`print('\\x1e{"tree":"x","state":{"a":' + '['.repeat(400000) + ']'.repeat(400000) + '}}'); const s = (await import('system')).default; GLib.timeout_add(0, 100, () => s.exit(0)); await new Promise(() => {});`))
        .catch((e) => ({ error: { message: `threw ${e.message}` } }));
    is('a state nested without end is an error of the run', /nested more than 64 levels/.test(r.error?.message), r.error);
    // 4 MB of brackets would cost the host half a gigabyte.
    const small = async (name, line, pattern) => {
        const before = rss();
        r = await run(fn(`const line = '\\x1e' + ${line}; for (let i = 0; i < 29; i++) print(line); return "x";`)).catch((e) => ({ error: { message: `threw ${e.message}` } }));
        is(name, pattern.test(r.error?.message ?? 'fine'), r.error);
        is(`${name}, and the host stays small`, rss() - before < 100, `${(rss() - before).toFixed(0)} MB more`);
    };
    await small('4 MB of open lists end the run', "'['.repeat(1900000) + ']'.repeat(1900000)", /nested more than 64 levels/);
    await small('4 MB of empty lists end the run', "'[' + '[],'.repeat(1300000) + '0]'", /with more than 100000 values/);
    await small('questions just under the limit are read', `'{"call":1,"what":"fetch","args":{"x":[' + '[],'.repeat(47000) + '0]}}'`, /^fine$/);
    is('brackets in a text count for nothing', tooMuchJson(JSON.stringify({ a: '[{,"\\'.repeat(100000) })) === null);
    r = await run(fn('return { type: "colum", children: [] };'));
    is('a broken tree is refused', r.tree === null && r.problems.length === 1, r);
    r = await run(fn('return { type: { toString: 0 } };')).catch((e) => ({ error: { message: `threw ${e.message}` } }));
    is('a type that is no text is an error of the run', /"type" must be a text/.test(r.error?.message), r.error);
    r = await run(fn('console.log("note"); return { type: "text", text: "a" };'));
    is('console.log reaches the log', r.log.some((l) => l.includes('note')), r.log);
    r = await run(fn('print("\\x1e{\\"tree\\":{\\"type\\":\\"text\\",\\"text\\":\\"forged\\"}}"); return { type: "text", text: "a" };'));
    is('a forged message gains nothing but its own tree', r.tree?.text === 'a', r);

    // Nothing happens without a click.
    const acts = [];
    const perform = (a) => acts.push(a);
    const p = { permissions: { open: { web: ['example.com'], apps: 'any' }, copy: true, media: true, web: [{ host: 'example.com', write: true }], commands: { go: { run: ['true'], when: 'click' }, see: { run: ['echo', 'a b', '$HOME'], when: 'refresh' } } } };
    const attempts = fn(`const out = [];
for (const f of [() => ctx.open('https://example.com/'), () => ctx.openApp('x'), () => ctx.copy('x'), () => ctx.media('next'),
    () => ctx.fetch('https://example.com/', { method: 'POST' }), () => ctx.run('go')]) {
    try { await f(); out.push('did'); } catch (e) { out.push(/after a click/.test(e.message) ? 'no' : e.message); }
}
return { type: 'text', text: out.join() };`);
    r = await run(attempts, p, { perform });
    is('a refresh does nothing', r.tree?.text === 'no,no,no,no,no,no' && acts.length === 0, r);
    r = await run(fn('ctx.event.byUser = true; try { await ctx.open("https://example.com/"); } catch (e) { return { type: "text", text: "no" }; } return { type: "text", text: "did" };'), p, { perform });
    is('a widget cannot claim a click', r.tree?.text === 'no' && acts.length === 0, r);
    r = await run(fn('await ctx.open("https://example.com/a"); await ctx.run("go"); return { type: "text", text: "did" };'), p, { perform, byUser: true, event: { name: 'click' } });
    is('a click does it', r.tree?.text === 'did' && acts.length === 1, r);
    r = await run(fn('for (let i = 0; i < 9; i++) await ctx.copy("x"); return { type: "text", text: "did" };'), p, { perform, byUser: true });
    is('a click does a few things at most', /at most/.test(r.error?.message), r);
    r = await run(fn('await ctx.open("https://other.example/"); return "x";'), p, { perform, byUser: true });
    is('an undeclared address is refused', /permissions.open.web/.test(r.error?.message), r);
    r = await run(fn('return (await ctx.run("see")).text();'), p);
    is('a command gets its arguments as they are', r.tree?.text === 'a b $HOME', r);
    r = await run(fn('return (await ctx.run("see")).text();'), p, { event: { name: 'over' }, refreshCommands: false });
    is('a countdown run starts no refresh command', /came from a countdown/.test(r.error?.message), r);
    r = await run(fn('return (await ctx.run("constructor")).text();'), p);
    is('an undeclared command is refused', /not in permissions.commands/.test(r.error?.message), r);
    r = await run(fn('return (await ctx.run("see")).text();'), p, { samples: {} });
    is('a test run starts no command', /samples.json/.test(r.error?.message), r);
    // Keys: every host such a widget may reach gets one, so a test run reaches none, whatever the port.
    const keyed = { permissions: { web: ['key.invalid:8443'], keys: { k: { label: 'Key', host: 'key.invalid:8443', header: 'X-Key' } } } };
    r = await run(fn('return (await ctx.fetch("https://key.invalid:8443/a")).text();'), keyed, { samples: {} });
    is('a test run never asks for a key', /A test run does not reach key.invalid/.test(r.error?.message), r);
    // More words on stderr than a pipe holds must not stop the program or the widget.
    const loud = { permissions: { commands: { loud: { run: ['python3', '-c', 'import sys; sys.stderr.write("e" * 400000); print("done")'], when: 'refresh' } } } };
    r = await run(fn('return (await ctx.run("loud")).text();'), loud);
    is('a command may write much to stderr', r.tree?.text === 'done' && r.ms < 10000, r);
    // The pipe is read in parts of 64 KB, and the 65536th byte is in the middle of a letter.
    const words = `x${'é'.repeat(40000)}`;
    is('no letter of it breaks between two reads', await readStart(Gio.MemoryInputStream.new_from_bytes(new GLib.Bytes(new TextEncoder().encode(words))), 200000) === words);
    r = await run(fn('console.log("x".repeat(400000)); console.log("y".repeat(400000)); return "done";'));
    is('and so may a widget', r.tree?.text === 'done' && r.ms < 10000, r);

    // Pictures.
    const svg = '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="20"><rect width="10" height="20" fill="#f00"/></svg>';
    const w = make(fn('return "x";'), {}, { 'a.svg': svg, 'bad.png': 'not a picture' });
    const pic = await loadPicture(w, {}, 'a.svg', 40, 40);
    is('an svg becomes pixels', pic.width === 20 && pic.height === 40 && pic.bytes[0] === 255 && pic.bytes[1] === 0 && pic.bytes[3] === 255, `${pic.width}x${pic.height} ${pic.bytes.slice(0, 4)}`);
    const png = GLib.getenv('WIDGET_TEST_PNG');
    if (png) {
        GLib.file_set_contents(`${w.dir}/a.png`, GLib.file_get_contents(png)[1]);
        const b = await loadPicture(w, {}, 'a.png', 32, 32);
        is('a png becomes pixels', Math.max(b.width, b.height) === 32, `${b.width}x${b.height}`);
    }

    // Only the JavaScript text of the folder is inside, so no file can run as a program.
    const elf = new Uint8Array([0x7f, 0x45, 0x4c, 0x46, 2, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0x3e, 0]);
    const lib = make(fn('return GLib.Dir.open("/widget", 0) && [...function* () { const d = GLib.Dir.open("/widget", 0); for (let n = d.read_name(); n; n = d.read_name()) yield n; }()].sort().join(" ");'),
        {}, { 'libx.so': elf, 'notes.txt': 'x', 'a.png': elf, 'more.js': 'export const x = 1;' });
    r = await runWidget(lib, { settings: {} });
    is('the sandbox shows only the JavaScript files', r.tree?.text === 'more.js widget.js', r);
    r = await runWidget(make(fn('return "x";'), {}, { 'helper.js': elf }), { settings: {} });
    is('a program file named .js is refused', /helper.js is not JavaScript text/.test(r.error?.message), r.error);
    r = await runWidget(make(fn('return "x";'), {}, { 'bad.js': new Uint8Array([0x61, 0xff, 0xfe, 0x62]) }), { settings: {} });
    is('a .js file that is not UTF-8 is refused', /not JavaScript text/.test(r.error?.message), r.error);

    // A widget folder holds only files and folders (review 2, finding 5).
    const linked = make(fn('return "x";'));
    GLib.file_set_contents(`${scratch}/outside.js`, 'export const secret = 1;');
    Gio.File.new_for_path(`${linked.dir}/more.js`).make_symbolic_link(`${scratch}/outside.js`, null);
    r = await runWidget(linked, { settings: {} });
    is('a link in the folder is refused', /more.js is a link/.test(r.error?.message), r.error);
    // A large folder stops nothing (review 2, finding 6).
    const wide = make(fn('return "x";'));
    for (let i = 0; i < 600; i++) GLib.mkdir_with_parents(`${wide.dir}/d${i}`, 0o700);
    let gap = 0;
    let last = GLib.get_monotonic_time();
    const beat = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 5, () => { const t = GLib.get_monotonic_time(); gap = Math.max(gap, t - last); last = t; return GLib.SOURCE_CONTINUE; });
    r = await runWidget(wide, { settings: {} });
    GLib.source_remove(beat);
    is('a folder with too many entries is refused', /at most 500 files and folders/.test(r.error?.message), r.error);
    is('and reading it does not stop the host', gap < 100000, `${gap / 1000} ms`);
    const deep = make(fn('return "x";'));
    GLib.mkdir_with_parents(`${deep.dir}/a/b/c/d/e`, 0o700);
    r = await runWidget(deep, { settings: {} });
    is('a folder too deep is refused', /more than 4 folders deep/.test(r.error?.message), r.error);
    // Many widgets due at once run two at a time, and a click never waits behind
    // them (review 3, finding 6, and review 4, finding 2).
    const slow = make(fn('let x = 0; for (let i = 0; i < 3e7; i++) x += i; return String(x);'));
    let busiest = 0;
    const watch = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 20, () => { busiest = Math.max(busiest, processes('/kit/boot.js', true)); return GLib.SOURCE_CONTINUE; });
    const ten = await Promise.all([...Array(10).keys()].map(() => runWidget(slow, { settings: {} })));
    GLib.source_remove(watch);
    is('ten refreshes due together go two at a time', ten.every((x) => x.tree) && busiest === 2, `${busiest} at once`);
    const waits = make(fn('await new Promise((r) => setTimeout(r, 4000)); return "late";'));
    const fast = make(fn('return `got ${ctx.event.name}`;'));
    const slowOnes = [0, 1, 2].map(() => runWidget(waits, { settings: {} }));
    await new Promise((resolve) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, 500, () => { resolve(); return GLib.SOURCE_REMOVE; }));
    let asked = Date.now();
    r = await runWidget(fast, { settings: {}, event: { name: 'press' }, byUser: true });
    const clickTook = Date.now() - asked;
    is('a click beside three slow refreshes answers at once', r.tree?.text === 'got press' && clickTook < 1000, `${clickTook} ms`);
    // The kernel ends these first when memory runs out, never the host.
    const adj = (p) => Number(new TextDecoder().decode(GLib.file_get_contents(`/proc/${p}/oom_score_adj`)[1]));
    const sandboxes = () => {
        const out = [];
        const dir = GLib.Dir.open('/proc', 0);
        for (let p = dir.read_name(); p; p = dir.read_name()) {
            try {
                if (/^\d+$/.test(p) && new TextDecoder().decode(GLib.file_get_contents(`/proc/${p}/cmdline`)[1]).includes('/kit/boot.js') && mine(p)) out.push(p);
            } catch (e) { /* it ended */ }
        }
        return out;
    };
    const seen = sandboxes();
    is('every sandbox goes first when memory runs out', seen.length >= 1 && seen.every((p) => adj(p) === 1000), seen.map(adj));
    is('and the host does not', adj('self') < 1000, adj('self'));
    await Promise.all(slowOnes);
    // What the OOM killer does to a sandbox: SIGKILL. Only that run fails.
    const victim = runWidget(waits, { settings: {} });
    for (let i = 0; i < 100 && processes('/kit/boot.js', true) === 0; i++) await pause(30);
    // Its processes, before the other run has any. The first one started the rest.
    const killed = sandboxes().sort((a, b) => Number(a) - Number(b));
    const other = runWidget(make(fn('await new Promise((r) => setTimeout(r, 1500)); return "still here";')), { settings: {} });
    await pause(700);
    asked = Date.now();
    GLib.spawn_command_line_sync(`kill -9 ${killed[0]}`);
    const [gone, kept] = await Promise.all([victim, other]);
    is('a killed sandbox fails only its own run', gone.error !== null && /stopped from outside/.test(gone.error.message) && Date.now() - asked < 3000, gone.error);
    is('and the other run beside it ends well', kept.tree?.text === 'still here', kept.error);
    // A huge file is refused before it is read (review 3, finding 3). It takes no disk space.
    const huge = make(fn('return "x";'));
    const peak = () => Number(/VmHWM:\s+(\d+)/.exec(new TextDecoder().decode(GLib.file_get_contents('/proc/self/status')[1]))[1]) / 1024;
    const grow = (path, size) => {
        const out = Gio.File.new_for_path(path).replace(null, false, Gio.FileCreateFlags.NONE, null);
        out.truncate(size, null);
        out.close(null);
    };
    grow(`${huge.dir}/big.js`, 1500 * 1048576);
    const before = peak();
    r = await runWidget(huge, { settings: {} });
    is('a huge JavaScript file is refused', /at most 2 MB together/.test(r.error?.message), r.error);
    is('without being read', peak() - before < 50, `${(peak() - before).toFixed(0)} MB more at the peak`);
    const store = await import('../lib/store.js');
    grow(`${scratch}/huge.json`, 1500 * 1048576);
    is('nor is any other widget file read whole', store.readText(`${scratch}/huge.json`) === null && peak() - before < 50);
    let copied;
    try { store.copyWidget(huge, 'huge-copy'); copied = 'copied'; } catch (e) { copied = e.message; }
    is('nor copied whole', /too large to copy/.test(copied) && peak() - before < 50, copied);

    // Native code that got in anyway cannot stay behind or hold memory past the limit.
    const so = `${scratch}/escape.so`;
    const here = GLib.path_get_dirname(GLib.filename_from_uri(import.meta.url)[0]);
    const cc = GLib.find_program_in_path('cc');
    if (cc && GLib.spawn_sync(null, [cc, '-shared', '-fPIC', '-O1', '-o', so, `${here}/native/escape.c`], null, 0, null)[3] === 0) {
        const enc = (t) => new TextEncoder().encode(t);
        // The processes of a sandbox that did not end by itself, noted before its end.
        let ours = [];
        const inside = async (mode) => {
            const proc = startInSandbox('boot.js', { data: [['/widget/mode', enc(mode)], ['/widget/libescape.so', GLib.file_get_contents(so)[1]],
                ['/widget/widget.js', enc("import Gio from 'gi://Gio';\nGio.io_modules_load_all_in_directory('/widget');\nexport default () => 'x';")]] });
            proc.get_stdin_pipe().write_all(enc('{"event":{"name":"refresh"},"settings":{},"state":{},"system":{},"size":{"columns":3,"rows":2},"locale":"en"}\n'), null);
            let stop = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 5, () => {
                stop = 0;
                ours = running('kit/boot.js').filter((p) => { try { return mine(p); } catch (e) { return false; } });
                proc.force_exit();
                return GLib.SOURCE_REMOVE;
            });
            const text = await readAll(proc.get_stdout_pipe(), 65536);
            if (stop) GLib.source_remove(stop);
            proc.force_exit();
            return text;
        };
        is('native code cannot turn off its end with the sandbox', /pdeathsig -1/.test(await inside('stay')));
        // One that got away has another parent, so this looks for the same numbers.
        const stayed = ours;
        const left = () => running('kit/boot.js').filter((p) => stayed.includes(p));
        for (let i = 0; i < 20 && left().length > 0; i++) await pause(100);
        is('nothing stays behind the sandbox', stayed.length > 0 && left().length === 0, { stayed, left: left() });
        is('shared memory without a file is refused', /shared 0\b/.test(await inside('shared')));
        is('and memory that grows down', /down 0\b/.test(await inside('down')));
        is('and semaphores and message queues', /queues -1 -1/.test(await inside('queues')));
    } else {
        print('no C compiler: the native code tests did not run');
    }
    // A picture is a file of the folder, never a link to one of the user's.
    GLib.file_set_contents(`${scratch}/private.svg`, svg);
    Gio.File.new_for_path(`${w.dir}/bg.svg`).make_symbolic_link(`${scratch}/private.svg`, null);
    GLib.mkdir_with_parents(`${scratch}/pics`, 0o700);
    GLib.file_set_contents(`${scratch}/pics/a.svg`, svg);
    Gio.File.new_for_path(`${w.dir}/pics`).make_symbolic_link(`${scratch}/pics`, null);
    is('a picture that is a link is refused', await loadPicture(w, {}, 'bg.svg', 20, 20).then(() => false, (e) => /is a link/.test(e.message)));
    is('and one in a linked folder', await loadPicture(w, {}, 'pics/a.svg', 20, 20).then(() => false, (e) => /is a link/.test(e.message)));
    Gio.File.new_for_path(`${w.dir}/bg.svg`).delete(null);
    Gio.File.new_for_path(`${w.dir}/pics`).delete(null);
    // Pictures wait their turn: one sandbox for them at a time.
    for (let i = 0; i < 6; i++) GLib.file_set_contents(`${w.dir}/p${i}.svg`, svg.replace('#f00', `#f0${i}`));
    let most = 0;
    const count = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 15, () => { most = Math.max(most, processes('/kit/picture.js', true)); return GLib.SOURCE_CONTINUE; });
    const six = await Promise.all([0, 1, 2, 3, 4, 5].map((i) => loadPicture(w, {}, `p${i}.svg`, 20, 20)));
    GLib.source_remove(count);
    const [stays, goes] = [{ gone: false }, { gone: false }];
    const three = [loadPicture(w, {}, 'p0.svg', 20, 20), loadPicture(w, {}, 'p1.svg', 20, 20, false, false, goes), loadPicture(w, {}, 'p2.svg', 20, 20, false, false, stays)];
    goes.gone = true;
    const ends = await Promise.allSettled(three);
    is('one that nobody shows any more never starts', ends.map((x) => x.status[0]).join('') === 'frf' && /Nobody shows/.test(ends[1].reason.message), ends[1].reason?.message);
    is('pictures load one at a time', six.length === 6 && most === 1, `${most} at once`);
    // A picture that would not fit in its sandbox's memory is refused from its
    // header, before decoding (review 4, nit 5).
    const be = (n, bytes) => [...Array(bytes).keys()].map((i) => (n >> (8 * (bytes - 1 - i))) & 255);
    GLib.file_set_contents(`${w.dir}/huge.png`, new Uint8Array([0x89, 0x50, 0x4e, 0x47, 13, 10, 26, 10, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52, ...be(8064, 4), ...be(6048, 4), 8, 6, 0, 0, 0, 0, 0, 0, 0, ...Array(64).fill(0)]));
    GLib.file_set_contents(`${w.dir}/huge.jpg`, new Uint8Array([0xff, 0xd8, 0xff, 0xe0, 0, 16, ...Array(14).fill(0), 0xff, 0xc0, 0, 17, 8, ...be(4000, 2), ...be(6000, 2), 3, ...Array(64).fill(0)]));
    for (const f of ['huge.png', 'huge.jpg']) {
        asked = Date.now();
        const said = await loadPicture(w, {}, f, 300, 300).then(() => 'loaded', (e) => e.message);
        is(`a ${f.slice(5)} that is too large says so before decoding`, /^The picture is too large\. .* at most [\d.]+ million pixels, and it is (8064 x 6048|6000 x 4000)$/.test(said) && Date.now() - asked < 3000, said);
    }
    is('a broken picture is an error', await loadPicture(w, {}, 'bad.png', 40, 40).then(() => false, (e) => e.message.length > 0));
    // A cover picture fills its box and is cut to it, from SVG and from PNG alike.
    GLib.file_set_contents(`${w.dir}/thin.svg`, '<svg xmlns="http://www.w3.org/2000/svg" width="1" height="109" viewBox="0 0 1 109"><rect width="1" height="109" fill="#e33"/></svg>');
    const thin = await loadPicture(w, {}, 'thin.svg', 300, 300, true);
    is('a cover SVG comes back cut to its box', thin.width === 300 && thin.height === 300 && thin.bytes.length <= 300 * 300 * 4, `${thin.width} x ${thin.height}`);
    const { default: Pixbuf } = await import('gi://GdkPixbuf?version=2.0');
    const tall = Pixbuf.Pixbuf.new(Pixbuf.Colorspace.RGB, false, 8, 40, 4000);
    tall.fill(0xee3333ff);
    tall.savev(`${w.dir}/tall.png`, 'png', [], []);
    const cut = await loadPicture(w, {}, 'tall.png', 30, 30, true);
    is('a cover PNG comes back cut to its box', cut.width <= 30 && cut.height <= 30, `${cut.width} x ${cut.height}`);
    // A stream on stdin that goes must leave it open. A closed 0 is the next file
    // opened, and the sandbox would read its filter from the wrong one.
    stdin();
    System.gc();
    await new Promise((resolve) => GLib.idle_add(GLib.PRIORITY_LOW, () => { System.gc(); resolve(); return GLib.SOURCE_REMOVE; }));
    is('stdin stays open when its stream goes', GLib.file_test('/proc/self/fd/0', GLib.FileTest.EXISTS));
    const late = await Promise.race([
        loadPicture(w, {}, 'p0.svg', 20, 20).then((p) => p.width > 0, (e) => e.message),
        new Promise((resolve) => GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 30, () => { resolve('hung'); return GLib.SOURCE_REMOVE; })),
    ]);
    is('and a picture still loads after that', late === true, late);
}

runMain(async () => {
    await main();
    return report('sandbox');
});
