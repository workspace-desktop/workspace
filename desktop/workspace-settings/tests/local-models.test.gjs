// The Local models page and its download queue against a fake Ollama, Hugging
// Face and ollama.com on loopback. Run on a private session bus:
//   dbus-run-session -- gjs -m desktop/workspace-settings/tests/local-models.test.gjs
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

const dir = GLib.dir_make_tmp('workspace-models-test-XXXXXX');
const config = `${dir}/config.json`;
const here = Gio.File.new_for_uri(import.meta.url).get_parent().get_path();
const widgets = ARGV[0] === '--widgets';
for (const [key, value] of [['WORKSPACE_CONFIG', config], ['WORKSPACE_ROOT', `${here}/../..`], ['XDG_DATA_HOME', dir],
    ['XDG_CONFIG_HOME', dir], ['XDG_STATE_HOME', dir], ['XDG_CACHE_HOME', dir], ['HOME', dir], ['GTK_A11Y', 'none'],
    ['GDK_BACKEND', 'broadway'], ['BROADWAY_DISPLAY', ':72'], ...(widgets ? [] : [['XDG_RUNTIME_DIR', dir]])]) GLib.setenv(key, value, true);

const { Downloads, Stop, api, unload, ask, lookUp, modelsFolder, installCommand, freeSpace, HOSTS } = await import('../lib/ollama.js');
const { bytesPart } = await import('../../workspace-theme/bytes.js');
const { fakeServer, fakeOllama, sample, sleep, until, GB } = await import('./fake-models.js');
const read = (p) => JSON.parse(new TextDecoder().decode(GLib.file_get_contents(p)[1]));
const write = (doc) => GLib.file_set_contents(config, JSON.stringify(doc));
let count = 0;
function check(value, name) {
    if (!value) throw new Error(name);
    count++;
}

const MODELS = [
    sample('granite4.1:3b', 2.1 * GB, ['completion', 'tools']),
    sample('gemma4:e4b', 9.6 * GB, ['completion', 'vision', 'tools'], { digest: 'same' }),
    sample('gemma4:latest', 9.6 * GB, ['completion', 'vision', 'tools'], { digest: 'same' }),
    sample('huge:70b', 90 * GB, ['completion']),
    sample('search:1b', 0.6 * GB, ['embedding']),
    sample('far:cloud', 300, ['completion'], { remote_host: 'https://ollama.com' }),
    sample('granite4.1:8b', 1 * GB, ['completion']), sample('two:1b', 1 * GB, ['completion']),
];

/** A pull that sends `parts` steps of one file and waits `ms` between them. */
const steps = (total, parts, ms = 20, from = 0) => async (c, name, state) => {
    c.line({ status: 'pulling manifest' });
    for (let i = from; i <= parts && !c.closed; i++) {
        c.line({ status: 'pulling abc', digest: 'sha256:abc', total, completed: Math.round(total * i / parts) });
        await sleep(ms);
    }
    if (c.closed) return;
    c.line({ status: 'verifying sha256 digest' });
    c.line({ status: 'success' });
    if (state) state.models = [...state.models, sample(name, total, ['completion', 'tools'])];
    c.end();
};

async function requests() {
    const local = fakeOllama({ loaded: MODELS.slice(0, 2) });
    try {
        check(await unload(local.url), 'unload the running models');
        check(local.state.loaded.length === 0 && local.paths().join(',') === 'GET /api/ps,POST /api/generate,POST /api/generate'
            && local.requests.slice(1).every(r => r.body.keep_alive === 0), 'only unload what was running');
        local.state.fail['/api/ps'] = 503;
        check(!await unload(local.url), 'an unavailable server fails without a write');
    } finally { local.stop(); }
    const seen = [];
    const server = fakeServer((r, c) => {
        seen.push(r);
        if (r.path === '/big') {
            c.start();
            const chunk = 'x'.repeat(1024 * 1024);
            for (let i = 0; i < 12 && !c.closed; i++) c.write(chunk);
            return c.end();
        }
        if (r.path === '/silent') return null;
        if (r.path === '/away') {
            c.write('HTTP/1.1 302 X\r\nLocation: http://127.0.0.1:1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n');
            return c.end();
        }
        if (r.path === '/headers') {
            c.write('HTTP/1.1 200 OK\r\nX-Test: ' + 'x'.repeat(32768) + '\r\n\r\n');
            return c.end();
        }
        if (r.path === '/chunked') {
            c.write('HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n');
            c.write('5;ext=1\r\n{"ok"');
            c.write('\r\n6\r\n:true}\r\n0\r\n\r\n');
            return c.end();
        }
        if (r.path === '/chunked-cut') {
            c.write('HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\nhel');
            return c.end();
        }
        if (r.path.startsWith('/v2/library/locked/')) return c.send({ error: 'Access is restricted' }, 401);
        if (r.path.startsWith('/v2/library/cloudy/')) return c.send({ layers: [] });
        if (r.path.startsWith('/v2/library/ok/')) return c.send({ layers: [{ size: 5e9 }] });
        if (r.path.startsWith('/v2/library/busy/')) return c.send('', 429);
        return c.send('', 404);
    });
    GLib.file_set_contents(`${dir}/.curlrc`, 'user-agent = "leak"\nheader = "X-Leak: 1"\n');
    const hosts = { huggingface: server.url, ollama: server.url };
    check((await ask(hosts, 'ollama', '/v2/library/nope/manifests/latest')).status === 404, 'status');
    check(!/user-agent|x-leak|cookie|referer|authorization/i.test(seen[0].head), 'no header tells who asks');
    const away = await ask(hosts, 'ollama', '/away');
    check(away.status === 302 && seen.length === 2, 'redirects are not followed');
    GLib.setenv('http_proxy', 'http://127.0.0.1:1', true);
    check((await api(server.url, '/v2/library/ok/manifests/1b')).status === 200, 'Ollama is never asked through a proxy');
    GLib.unsetenv('http_proxy');
    check((await api(server.url, '/big')).status === 0, 'a huge answer is cut off');
    check((await api(server.url, '/headers')).status === 0, 'reject oversized headers even with a terminator');
    const output = Gio.OutputStream.prototype;
    const writeBytes = output.write_bytes_async;
    let writes = 0;
    output.write_bytes_async = function (bytes, ...args) {
        writes++;
        return writeBytes.call(this, bytesPart(bytes, 0, Math.min(20, bytes.get_size())), ...args);
    };
    const ch = await api(server.url, '/chunked');
    output.write_bytes_async = writeBytes;
    check(writes > 1, 'loopback requests finish short writes with owned bytes');
    check(ch.status === 200 && ch.body === '{"ok":true}', 'chunked loopback response');
    check((await api(server.url, '/chunked-cut')).status === 0, 'truncated chunked response fails');
    check((await api('http://192.0.2.1:11434', '/api/tags')).status === 0, 'non-loopback refused');
    check((await api(server.url, '/bad\r\nInject: 1')).status === 0, 'header injection refused');
    const stop = new Stop();
    const silent = api(server.url, '/silent', { stop });
    await sleep(100);
    stop.stop();
    check((await silent).status === 0 && stop.ends.size === 0, 'a stopped request ends at once');
    check((await api(server.url, '/silent', { timeoutMs: 200 })).status === 0, 'a silent server times out');
    check((await lookUp(hosts, 'ok:1b')).size === 5e9, 'size before a download');
    check(/sign in/.test((await lookUp(hosts, 'locked:1b')).error), 'locked');
    check(/not on this computer/.test((await lookUp(hosts, 'cloudy:1b')).error), 'cloud');
    check(/size after it/.test((await lookUp(hosts, 'nope')).error), 'a name without a size');
    check(/busy/.test((await lookUp(hosts, 'busy')).error), 'busy');
    server.stop();
    check(/network/.test((await lookUp(hosts, 'ok:1b')).error), 'no network');
    check(Object.values(HOSTS).every((h) => h.startsWith('https://')), 'the real hosts use https');
    GLib.unlink(`${dir}/.curlrc`);

    check(modelsFolder('PATH=/bin OLLAMA_MODELS=/data/models OLLAMA_HOST=x') === '/data/models', 'folder from the service');
    check(modelsFolder('"OLLAMA_MODELS=/my disk/models" A=b') === '/my disk/models', 'quoted folder');
    check(modelsFolder('XOLLAMA_MODELS=/no') === null && modelsFolder('OLLAMA_MODELS=../x') === null && modelsFolder(undefined) === null, 'no folder');
    check(await freeSpace(`${dir}/not/there`) > 0, 'free space of the closest folder');
    check(installCommand('ID=cachyos\nID_LIKE=arch\n', 'amd') === 'sudo pacman -S ollama ollama-rocm && sudo systemctl enable --now ollama', 'arch');
    check(installCommand('ID=fedora\n', '').startsWith('sudo dnf'), 'fedora');
    check(installCommand('ID=ubuntu\nID_LIKE=debian\n', '') === null && installCommand(null, '') === null, 'others get the website');
}

/** Ollama says nothing for a long time while it checks a large download. */
async function silence() {
    const ollama = fakeOllama({ models: [] });
    ollama.state.pull = async (c) => {
        c.line({ status: 'verifying sha256 digest' });
        await sleep(9000);
        c.line({ status: 'success' });
        c.end();
    };
    const d = new Downloads({ origin: ollama.url, path: `${dir}/state/silence.json`, free: async () => 500 * GB, onList: () => {}, onProgress: () => {} });
    d.add('silent:1');
    await until(() => ['done', 'failed'].includes(d.items[0].state), 'a silent download ends', 30000);
    check(d.items[0].state === 'done', `nine silent seconds do not end a download: ${d.items[0].error}`);
    d.close();
    ollama.stop();
}

async function pullChecks() {
    const success = '{"status":"success"}\n';
    const replies = [
        ['http', '500 Error\r\n', success],
        ['short', '200 OK\r\nContent-Length: 100\r\n', success],
        ['chunk', '200 OK\r\nTransfer-Encoding: chunked\r\n', `${success.length.toString(16)}\r\n${success}\r\n0\r\n`],
        ['late', '200 OK\r\n', success + '{"error":"disk full"}\n'],
        ['progress', '200 OK\r\n', success + '{"status":"pulling x"}\n'],
        ['tail', '200 OK\r\n', success + 'not json'],
        ['bad', '200 OK\r\n', 'not json'],
    ];
    let reply;
    let tags = { models: [] };
    const server = fakeServer((r, c) => {
        if (r.path === '/api/version') return c.send({ version: '0.40.22' });
        if (r.path === '/api/tags') return c.send(tags);
        c.write(reply);
        c.end();
    });
    let free = async () => 4 * GB;
    let address = server.url;
    const options = { origin: server.url, configuredOrigin: () => address, path: `${dir}/checks.json`, free: () => free(), onList() {}, onProgress() {} };
    const d = new Downloads(options);
    const run = async (name, total = 0) => {
        d.add(name, total);
        const item = d.items.at(-1);
        await until(() => item.state !== 'running', name);
        return item;
    };
    for (const [name, header, body] of replies) {
        reply = `HTTP/1.1 ${header}\r\n${body}`;
        const item = await run(name);
        check(item.state === 'failed' && (name !== 'bad' || /understand/.test(item.error)), `reject pull: ${name}`);
    }
    const layer = (digest, total, completed = 0) => JSON.stringify({ status: 'pulling', digest, total, completed }) + '\n';
    reply = 'HTTP/1.1 200 OK\r\n\r\n' + layer('x', GB) + layer('y', 2 * GB) + success;
    check(/free space/.test((await run('layers', GB)).error), 'another layer exceeds the estimate');
    const resumed = d.items.at(-1);
    Object.assign(resumed, { state: 'paused', total: 3 * GB, done: 2 * GB });
    reply = 'HTTP/1.1 200 OK\r\n\r\n' + layer('x', 3 * GB) + success;
    d.resume(resumed);
    await until(() => resumed.state !== 'running', 'resume without the old files');
    check(/free space/.test(resumed.error), 'check again when saved progress is gone');
    Object.assign(resumed, { total: 4 * GB, done: 3 * GB });
    reply = 'HTTP/1.1 200 OK\r\n\r\n' + layer('x', GB, GB);
    d.resume(resumed);
    await until(() => resumed.state !== 'running', 'interrupted before the second file');
    check(read(options.path).at(-1).done === 3 * GB && !/free space/.test(resumed.error),
        'keep the saved progress until every file reports');
    reply += layer('y', 3 * GB, 2 * GB) + layer('y', 3 * GB, 3 * GB) + success;
    d.resume(resumed);
    await until(() => resumed.state !== 'running', 'resume both files');
    check(resumed.state === 'done', 'only the last gigabyte needs free space');
    // Ollama dropped the partial main file. The small file reports only at the end.
    Object.assign(resumed, { state: 'paused', total: 4 * GB + 18000, done: 3 * GB });
    reply = 'HTTP/1.1 200 OK\r\n\r\n' + layer('x', 4 * GB) + layer('x', 4 * GB, GB);
    d.resume(resumed);
    await until(() => resumed.state !== 'running', 'the main file starts over');
    check(/free space/.test(resumed.error) && resumed.done < 2 * GB, 'a small unreported file does not keep the old progress');
    // Two large files. The first starts over and fills most of the disk before the second one reports.
    let left = 8 * GB;
    free = async () => left;
    Object.assign(resumed, { state: 'paused', total: 10 * GB, done: 4 * GB });
    reply = 'HTTP/1.1 200 OK\r\n\r\n' + layer('x', 5 * GB) + layer('x', 5 * GB, 5 * GB);
    d.resume(resumed);
    await until(() => resumed.state !== 'running', 'the first large file starts over');
    check(!/free space/.test(resumed.error), 'the kept progress may still belong to the second file');
    Object.assign(resumed, { state: 'paused', total: 10 * GB, done: 4 * GB });
    reply += layer('y', 5 * GB) + success;
    let asked = 0;
    free = async () => (asked++ ? 3 * GB : left);
    d.resume(resumed);
    await until(() => resumed.state !== 'running', 'both large files start over');
    check(/free space/.test(resumed.error), 'new bytes of one file do not count as kept bytes of another');
    let calls = 0;
    free = async () => {
        if (++calls === 1) return 4 * GB;
        await sleep(20);
        throw new Error('disk went away');
    };
    check(/space/.test((await run('disk')).error), 'a failed disk check stops the download before success');
    free = async () => 4 * GB;
    reply = 'HTTP/1.1 200 OK\r\n\r\n' + success;
    const pulls = () => server.paths().filter((p) => p === 'POST /api/pull').length;
    const before = pulls();
    tags = { other: true };
    await run('other');
    check(pulls() === before, 'a version without a model list cannot start a pull');
    tags = { models: [] };
    address = 'http://127.0.0.1:1';
    const changed = await run('changed');
    check(changed.state === 'paused' && pulls() === before, 'check the address before a pull without waiting for a file change');
    d.close();
    server.stop();

    const saved = new Downloads(options);
    for (let i = 0; i < 55; i++) saved.add(`model-${i}`);
    saved.close();
    const restored = new Downloads(options);
    check(restored.items.length === saved.items.length && restored.find('model-54'), 'all saved downloads survive closing');
    restored.close();
}

async function queue() {
    const path = `${dir}/state/downloads.json`;
    const ollama = fakeOllama({ models: [] });
    let free = 500 * GB;
    const progress = [];
    const make = () => new Downloads({ origin: ollama.url, path, free: async () => free, onList: () => {}, onProgress: (i) => progress.push(i.done) });
    let d = make();
    const state = (name) => d.items.find((i) => i.name === name)?.state;
    const pulls = () => ollama.requests.filter((r) => r.path === '/api/pull').map((r) => r.body.model);

    check(!GLib.file_test(path, GLib.FileTest.EXISTS), 'nothing is written before a download');
    ollama.state.pull = steps(4 * GB, 60, 50);
    d.add('a:1', 4 * GB);
    d.add('b:1');
    d.add('a:1', 4 * GB);
    d.add('evil.com/a/b');
    d.add('../../x');
    check(d.items.length === 2 && state('a:1') === 'running' && state('b:1') === 'waiting', 'one at a time, no doubles, no other host');
    await until(() => progress.some((n) => n > 0), 'progress');
    const a = d.items[0];
    await until(() => a.speed > 0, 'speed');
    check(pulls().length === 1, 'the second one waits');
    check(read(path).length === 2, 'the queue is saved');
    d.pause(a);
    await until(() => state('b:1') === 'running', 'the next one starts after a pause');
    check(a.state === 'paused' && a.done > 0 && a.speed === 0, 'paused where it was');
    d.resume(a);
    check(a.state === 'waiting', 'continues after the running one');
    const before = a.done;
    ollama.state.pull = steps(4 * GB, 40, 5, 20);
    await until(() => state('a:1') === 'done' && state('b:1') === 'done', 'both done', 8000);
    check(pulls().join() === 'a:1,b:1,a:1' && before > 0, 'order');
    check(read(path).length === 0, 'done ones leave the saved list');

    // A broken stream, an error, no success line, a flood without line ends.
    const ends = [
        ['broken', (c) => { c.write('<html>not json</html>\n'); c.end(); }, /does not understand/],
        ['error', (c) => { c.line({ error: 'write /x: no space left on device' }); c.end(); }, /disk is full/],
        ['cut', (c) => { c.line({ status: 'pulling x', digest: 'x', total: 9, completed: 1 }); c.end(); }, /stopped during the download/],
        ['flood', (c) => { for (let i = 0; i < 40 && !c.closed; i++) c.write('x'.repeat(8192)); c.end(); }, /does not understand/],
        ['array', (c) => { c.line([1, 2]); c.end(); }, /does not understand/],
    ];
    for (const [name, pull, want] of ends) {
        ollama.state.pull = pull;
        d.add(`${name}:1`);
        await until(() => state(`${name}:1`) === 'failed', name);
        check(want.test(d.items.at(-1).error), `${name}: ${d.items.at(-1).error}`);
    }
    ollama.state.pull = (c) => { c.write('{"status":"success"}'); c.end(); };
    d.add('tail:1');
    await until(() => state('tail:1') === 'done', 'a last line without its end');
    // Very many lines at once: all read, few redraws.
    progress.length = 0;
    ollama.state.pull = async (c) => {
        for (let i = 1; i <= 40; i++) {
            c.write(Array.from({ length: 500 }, (_, k) => `{"status":"p","digest":"z","total":20000,"completed":${(i - 1) * 500 + k + 1}}\n`).join(''));
            await sleep(1);
        }
        c.line({ status: 'success' });
        c.end();
    };
    d.add('many:1');
    await until(() => state('many:1') === 'done', '20000 lines');
    check(d.items.at(-1).done === 20000 && progress.length < 20, `few redraws: ${progress.length}`);

    // Disk space, known before and known only from the stream.
    for (const i of [...d.items]) d.remove(i);
    free = 3 * GB;
    const asked = pulls().length;
    d.add('full:1', 4 * GB);
    await until(() => state('full:1') === 'failed', 'disk check');
    check(/free space/.test(d.items[0].error) && pulls().length === asked, 'too large: Ollama is never asked');
    let gone = null;
    ollama.state.pull = (c) => { gone = c; c.line({ status: 'p', digest: 'q', total: 4 * GB, completed: 1 }); };
    d.add('full:2');
    await until(() => state('full:2') === 'failed', 'disk check from the stream');
    check(/free space/.test(d.items[1].error), 'says what is missing');
    await until(() => gone.closed, 'and the download ends');
    free = null;
    ollama.state.pull = steps(1 * GB, 2);
    d.resume(d.items[1]);
    await until(() => state('full:2') === 'done', 'an unknown disk does not block');
    free = 500 * GB;

    // A stream that goes quiet: pause still works, cancel forgets it.
    for (const i of [...d.items]) d.remove(i);
    let quiet = null;
    ollama.state.pull = (c) => { quiet = c; c.line({ status: 'p', digest: 'q', total: 4 * GB, completed: GB }); };
    d.add('quiet:1', 4 * GB);
    await until(() => quiet && d.items[0].done === GB, 'quiet stream');
    d.remove(d.items[0]);
    check(d.items.length === 0 && read(path).length === 0, 'cancelled');
    await until(() => quiet.closed, 'cancel ends the request');

    // Settings closes and opens again.
    d.add('later:1', 4 * GB);
    d.add('later:2', 2 * GB);
    await until(() => d.items[0].done === GB, 'running');
    d.close();
    d = make();
    check(d.items.map((i) => `${i.name} ${i.state} ${i.done}`).join() === `later:1 paused ${GB},later:2 paused 0`, 'both wait for Continue');
    await sleep(100);
    const n = pulls().length;
    ollama.state.pull = steps(4 * GB, 4, 5, 1);
    d.resume(d.items[0]);
    await until(() => state('later:1') === 'done', 'goes on');
    check(pulls().length === n + 1, 'nothing started by itself');
    GLib.file_set_contents(path, '[{"name":"evil.com/a/b"},{"name":"ok:1","total":"x","done":-4},{"name":"ok:1"},5,null]');
    check(make().items.map((i) => `${i.name}${i.total}${i.done}`).join() === 'ok:100', 'a changed file is checked again');
    GLib.file_set_contents(path, '{{{');
    check(make().items.length === 0, 'a damaged file is an empty queue');

    // Ollama goes away in the middle, then is not there at all.
    d = make();
    ollama.state.pull = async (c) => {
        c.line({ status: 'p', digest: 'q', total: 4 * GB, completed: GB });
        await sleep(50);
        ollama.stop();
        c.end();
    };
    d.add('gone:1', 4 * GB);
    d.add('gone:2', 4 * GB);
    await until(() => d.items.every((i) => i.state !== 'running' && i.state !== 'waiting'), 'both stop');
    check(/stopped during/.test(d.items[0].error), 'went away');
    check(/not running/.test(d.items[1].error), 'not there');
}

async function pageTests() {
    const { default: Gtk } = await import('gi://Gtk?version=4.0');
    const { default: page } = await import('../pages/local-models.js');
    check(Gtk.init_check(), 'private GTK display');
    const ollama = fakeOllama({ models: MODELS, loaded: [{ name: 'granite4.1:3b', size: 7 * GB, size_vram: 5 * GB }] });
    const evil = '<b>x</b> & <span size="999999">';
    let override = null;
    let lookup;
    const hub = fakeServer((r, c) => {
        if (r.path.startsWith('/api/models?')) {
            if (r.path.includes('search=none')) return c.send([]);
            if (r.path.includes('search=broken')) return c.send('<html>');
            return c.send([
                { id: 'unsloth/Good-GGUF', downloads: 3072104, gated: false, pipeline_tag: 'image-text-to-text', tags: ['license:apache-2.0'] },
                { id: 'meta/Locked-GGUF', downloads: 9, gated: 'manual', tags: ['license:llama'] },
                { id: 'a/Evil-GGUF', downloads: 1, tags: [`license:${evil}`] }, { id: '../../etc/passwd' }, { id: `b/${evil}` },
            ]);
        }
        if (override && r.path.startsWith('/api/models/unsloth/Good-GGUF')) return c.send(override);
        if (r.path.startsWith('/api/models/unsloth/Good-GGUF')) return c.send({ id: 'unsloth/Good-GGUF', siblings: [
            { rfilename: 'Good-Q4_K_M.gguf', size: 5 * GB }, { rfilename: 'Good-Q8_0.gguf', size: 9 * GB }, { rfilename: 'Good-Q2_K.gguf', size: 3 * GB }] });
        if (r.path.startsWith('/api/models/a/Evil')) return c.send({ id: 'a/Evil-GGUF', siblings: [] });
        if (r.path === '/v2/library/slow/manifests/1b') { lookup = c; return; }
        if (r.path === '/v2/author/Book-GGUF/manifests/Q6_K') return c.send({ layers: [{ size: GB }] });
        if (r.path === '/v2/library/typed/manifests/1b') return c.send({ layers: [{ size: 1.5 * GB }] });
        return c.send('', 404);
    });
    write({ bars: [], voice: { baseUrl: `${ollama.url}/v1`, model: 'granite4.1:3b' }, agent: { localModel: 'gemma4' } });

    let close;
    const errors = [];
    const asked = [];
    let answer = false;
    const models = {
        hosts: { huggingface: hub.url, ollama: hub.url },
        find: async () => ({ program: '/usr/bin/ollama', user: false, system: true, folder: '/srv/models' }),
        free: async () => 601 * GB,
        computer: async () => ({ ram: 64 * 2 ** 30, vram: 24 * 2 ** 30, brand: 'amd' }),
        osRelease: () => 'ID=arch\n',
        start: async () => ({ ok: true }),
        confirm: async (_w, message, detail) => { asked.push([message, detail]); return answer; },
    };
    const build = (more = {}) => page.build({
        onTeardown: (fn) => { close = fn; }, oops: (m) => errors.push(m), getWindow: () => null, openPage: () => {}, models: { ...models, ...more },
    });
    const all = (w, pick, out = []) => {
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) {
            if (c.get_visible() && pick(c)) out.push(c);
            if (c.get_visible()) all(c, pick, out);
        }
        return out;
    };
    const window = new Gtk.Window({ default_width: 800, default_height: 900 });
    let widget = build();
    window.set_child(widget);
    window.present();
    const labels = () => all(widget, (w) => w instanceof Gtk.Label).map((l) => l.get_label());
    const has = (text) => labels().some((l) => l.includes(text));
    const buttons = (label, inside = widget) => all(inside, (w) => w instanceof Gtk.Button && (w.get_label() === label || w.get_tooltip_text() === label));
    const press = (label, i = 0, inside = widget) => {
        const b = buttons(label, inside)[i];
        if (!b) throw new Error(`no button ${label}`);
        if (!b.is_sensitive()) throw new Error(`disabled button ${label}`);
        b.emit('clicked');
    };
    const rowOf = (title) => {
        let w = all(widget, (x) => x instanceof Gtk.Label && x.get_label() === title)[0];
        while (w && !w.has_css_class('settings-row')) w = w.get_parent();
        return w;
    };
    const texts = (w) => all(w, (x) => x instanceof Gtk.Label).map((l) => l.get_label()).join('|');

    check(!has('Recommended'), 'no empty recommendations during detection');
    await until(() => has('This computer') && has('Voice commands'), 'the page fills');
    check(ollama.paths().sort().join() === 'GET /api/ps,GET /api/tags,GET /api/version', `three requests on open: ${ollama.paths()}`);
    check(hub.requests.length === 0, 'no public host is asked before a search');
    check(has('Version 0.40.22.') && has('601 GB free.') && has('Kept in /srv/models.'), 'status');
    check(has('7 models use about 104 GB.'), 'one file set counts once, cloud models not at all');
    check(has('24 GB of graphics memory. Models up to 22 GB answer fast.'), 'what fits');
    check(has('Voice uses this') && has('Loaded'), 'used and loaded are marked');
    check(has('Show all 8') && !rowOf('two:1b'), 'a short list first');
    press('Show all 8');
    check(has('AI assistant uses this') && rowOf('two:1b'), 'the whole list');
    check(texts(rowOf('far:cloud')).includes('not on this computer'), 'cloud models say so');
    check(texts(rowOf('huge:70b')).includes('Too big for this computer.'), 'too big');
    check(texts(rowOf('Voice commands')).includes('Installed'), 'recommended and here');

    widget.offerModel('granite4.1:3b');
    check(texts(rowOf('Voice commands with less memory')).includes('Installed'), 'Voice can point to the smaller model on a large computer');
    widget.offerModel('unlisted:123');
    check(!rowOf('Voice commands with less memory') && !has('unlisted:123'), 'only the tested list can add a recommendation');

    // Filter and order.
    const [what, sort] = all(widget, (w) => w instanceof Gtk.DropDown);
    what.set_selected(3);
    check(rowOf('gemma4:e4b') && !rowOf('granite4.1:8b') && !rowOf('search:1b'), 'filter by pictures');
    what.set_selected(1);
    check(rowOf('gemma4') && rowOf('granite4.1:3b') && !rowOf('gemma4:e4b'), 'filter by use');
    what.set_selected(0);
    sort.set_selected(1);
    check(rowOf('huge:70b'), 'largest first');
    const entries = all(widget, (w) => w instanceof Gtk.SearchEntry);
    entries[0].set_text('nothing like this');
    await until(() => has('Nothing matches'), 'empty filter');
    entries[0].set_text('');
    await until(() => rowOf('granite4.1:3b'), 'filter cleared');

    // Details ask about one model, once.
    press('Details and delete', 0, rowOf('granite4.1:3b'));
    buttons('Details and delete', rowOf('granite4.1:3b'))[0].set_active(true);
    await until(() => texts(rowOf('granite4.1:3b')).includes('Apache License'), 'license');
    check(ollama.paths().filter((p) => p === 'POST /api/show').length === 1, 'one request for details');
    check(texts(rowOf('granite4.1:3b')).includes('5.0 GB of graphics memory and 2.0 GB of main memory'), 'where it is loaded');

    // Delete asks, warns and only then deletes.
    press('Delete', 0, rowOf('granite4.1:3b'));
    await until(() => asked.length === 1, 'asked');
    await sleep(50);
    check(asked[0][0] === 'Delete granite4.1:3b?' && /Voice and doodle uses this model/.test(asked[0][1]) && /2\.1 GB/.test(asked[0][1]), asked[0].join());
    check(!ollama.paths().includes('DELETE /api/delete'), 'no means no');
    buttons('Details and delete', rowOf('gemma4'))[0].set_active(true);
    answer = true;
    press('Delete', 0, rowOf('gemma4'));
    await until(() => ollama.paths().includes('DELETE /api/delete') && !rowOf('gemma4'), 'deleted');
    check(/frees no space, because gemma4:e4b/.test(asked[1][1]) && /AI assistant/.test(asked[1][1]), asked[1][1]);
    check(ollama.requests.find((r) => r.method === 'DELETE').body.model === 'gemma4:latest', 'the full name is deleted');
    ollama.state.fail['/api/delete'] = 500;
    buttons('Details and delete', rowOf('granite4.1:8b'))[0].set_active(true);
    press('Delete', 0, rowOf('granite4.1:8b'));
    await until(() => errors.length === 1, 'a failed delete is reported');
    check(/did not delete/.test(errors[0]) && rowOf('granite4.1:8b'), 'and the model stays');
    press('Unload', 0, rowOf('granite4.1:3b'));
    const unloading = rowOf('granite4.1:3b');
    check(!has('Deleting...') && buttons('Unloading...', unloading).length === 1
        && buttons('Delete', unloading).length === 1 && !buttons('Delete', unloading)[0].is_sensitive(),
        'unloading disables Delete without saying it is deleting');
    await until(() => !has('Loaded'), 'unloaded');
    check(ollama.requests.find((r) => r.path === '/api/generate').body.keep_alive === 0, 'unload request');
    check(ollama.requests.filter((r) => r.path === '/api/show' && r.body?.model === 'granite4.1:3b').length === 1, 'details are not fetched again on unload');

    // Search Hugging Face and download.
    const query = entries[1];
    query.set_text('none');
    press('Search');
    await until(() => has('Nothing found.'), 'no results');
    query.set_text('broken');
    press('Search');
    await until(() => has('Hugging Face did not answer.'), 'broken answer');
    query.set_text('good & <b>');
    press('Search');
    await until(() => rowOf('Good'), 'results');
    check(hub.requests.at(-1).path.includes('search=good%20%26%20%3Cb%3E&'), 'the query is escaped');
    check(texts(rowOf('Good')).includes('By unsloth. 3.1 million downloads. Sees pictures. Open license (Apache 2.0).'), texts(rowOf('Good')));
    check(buttons('Choose', rowOf('Locked')).length === 0 && texts(rowOf('Locked')).includes('Locked: its author'), 'a locked model explains itself');
    const bad = all(rowOf('Evil'), (w) => w instanceof Gtk.Label).find((l) => l.get_label().includes('<b>'));
    check(bad && !bad.get_use_markup() && !has('passwd'), 'names and licenses are plain text');
    for (const change of [{ id: 'other/Good-GGUF' }, { gated: 'manual' }, { private: true }]) {
        override = { id: 'unsloth/Good-GGUF', siblings: [{ rfilename: 'Good-Q4_K_M.gguf', size: GB }], ...change };
        press('Choose', 0, rowOf('Good'));
        await until(() => !has('Looking at its versions'), 'version answer');
        check(!rowOf('Best version for this computer') && !buttons('Download', rowOf('Good').get_parent()).length,
            `no download for a changed repository: ${JSON.stringify(change)}`);
        press('Close', 0, rowOf('Good'));
    }
    override = null;
    press('Choose', 0, rowOf('Good'));
    await until(() => rowOf('Best version for this computer'), 'versions');
    check(texts(rowOf('Best version for this computer')).includes('5.0 GB. Fits your graphics memory.'), 'best version');
    all(widget, (w) => w instanceof Gtk.Expander)[0].set_expanded(true);
    check(rowOf('Q8_0') && texts(rowOf('Q2_K')).includes('more mistakes'), 'other versions');
    let pulled = null;
    ollama.state.pull = (c, name) => { pulled = c; c.line({ status: 'p', digest: 'q', total: 5 * GB, completed: 2 * GB }); pulled.name = name; };
    press('Download', 0, rowOf('Best version for this computer'));
    await until(() => has('2.0 GB of 5.0 GB'), 'progress is shown');
    check(pulled.name === 'hf.co/unsloth/Good-GGUF:Q4_K_M', 'the right version');
    check(texts(rowOf('Best version for this computer')).includes('In downloads'), 'no second download');

    // Another page is shown and this one comes back.
    const other = new Gtk.Label({ label: 'x' });
    window.set_child(other);
    pulled.line({ status: 'p', digest: 'q', total: 5 * GB, completed: 4 * GB });
    await sleep(700);
    window.set_child(widget);
    pulled.line({ status: 'p', digest: 'q', total: 5 * GB, completed: 4 * GB });
    await until(() => has('4.0 GB of 5.0 GB'), 'the download went on');
    ollama.state.models = [...ollama.state.models, sample('hf.co/unsloth/Good-GGUF:Q4_K_M', 5 * GB, ['completion'])];
    pulled.line({ status: 'success' });
    pulled.end();
    await until(() => texts(rowOf('Best version for this computer')).includes('Installed'), 'done and installed');
    check(!has('Choose it under Voice'), 'no unsupported advice after a download');
    ollama.state.models = ollama.state.models.filter((m) => m.name !== pulled.name);
    press('Look again');
    await until(() => !texts(rowOf('Best version for this computer')).includes('Installed'), 'removed from Ollama');
    check(has('Downloaded.') && !has('Ready to use.'), 'a finished download does not promise the model is still installed');
    press('Hide');

    // By name.
    const entry = all(widget, (w) => w instanceof Gtk.Entry)[0];
    entry.set_text('evil.com/a/b');
    const n = hub.requests.length;
    press('Look up');
    check(has('That is not a model name.') && hub.requests.length === n, 'another host is refused before a request');
    entry.set_text('ollama run typed:1b');
    press('Look up');
    await until(() => rowOf('typed:1b'), 'found by name');
    check(texts(rowOf('typed:1b')).includes('1.5 GB.'), 'with its size');
    entry.set_text('slow:1b');
    check(!rowOf('typed:1b'), 'editing removes the old download');
    press('Look up');
    await until(() => lookup, 'lookup in progress');
    entry.set_text('');
    await until(() => lookup.closed, 'editing cancels a pending lookup');
    check(!has('Looking...'), 'no stale lookup');
    const typedName = 'hf.co/author/Book-GGUF:Q6_K';
    entry.set_text(typedName);
    press('Look up');
    await until(() => rowOf(typedName), 'show the full name beside Download');
    check(buttons('Download', rowOf(typedName))[0].is_sensitive(), 'the named download is available');
    entry.set_text('typo:9b');
    press('Look up');
    await until(() => has('No model has this name.'), 'a typo');

    // Ollama goes away.
    ollama.stop();
    press('Look again');
    await until(() => has('Ollama is not running'), 'not running');
    check(has('sudo systemctl start ollama') && !buttons('Start').length, 'a system service gets a command');
    check(!has('Installed models'), 'no stale list');
    check(buttons('Download').every((b) => !b.get_sensitive()) && has('Downloads work once Ollama runs.'), 'downloads say why not');
    close();

    let detected;
    widget = build({ computer: () => new Promise((resolve) => { detected = resolve; }) });
    window.set_child(widget);
    all(widget, (w) => w instanceof Gtk.SearchEntry).at(-1).set_text('good');
    press('Search');
    await until(() => rowOf('Good'), 'search before hardware detection');
    press('Choose', 0, rowOf('Good'));
    const best = () => rowOf('Best version for this computer');
    await until(() => best() && texts(best()).includes('5.0 GB'), 'initial choice');
    detected({ ram: 9 * GB, vram: 0 });
    await until(() => has('Ollama is not running'), 'hardware detection finished');
    check(texts(best()).includes('3.0 GB') && !texts(best()).includes('Too big'), 'update the choice when memory is known');
    close();

    // Not installed, a user service, another program.
    widget = build({ find: async () => ({ program: null, user: false, system: false, folder: null }) });
    window.set_child(widget);
    await until(() => has('Ollama is not installed') && has('pacman'), 'install command');
    check(has('sudo pacman -S ollama ollama-rocm'), 'for this graphics card');
    close();
    let started = 0;
    widget = build({ find: async () => ({ program: '/usr/bin/ollama', user: true, system: false, folder: null }), start: async () => { started++; return { ok: false }; } });
    window.set_child(widget);
    await until(() => buttons('Start').length === 1, 'a user service gets a button');
    press('Start');
    await until(() => started === 1 && /did not start/.test(errors.at(-1)), 'start fails loudly');
    await until(() => buttons('Start')[0]?.is_sensitive(), 'can retry a failed start', 2500);
    check(!has('Starting...'), 'no stale start label');
    close();
    const web = fakeServer((_r, c) => c.send('<html>hello</html>'));
    write({ bars: [], voice: { baseUrl: `${web.url}/v1` } });
    const saved = `${dir}/saved.json`;
    const twins = ['hf.co/one/Book-GGUF:Q4_0', 'hf.co/two/Book-GGUF:Q6_K'];
    GLib.file_set_contents(saved, JSON.stringify(twins.map((name) => ({ name }))));
    let finishFind;
    let diskReads = 0;
    widget = build({
        saved: () => saved,
        find: () => new Promise((resolve) => { finishFind = resolve; }),
        free: async () => { diskReads++; return GB; },
    });
    window.set_child(widget);
    check(!buttons('Continue')[0].is_sensitive(), 'skip disk detection for saved downloads until ready');
    close();
    finishFind({ folder: '/srv/models' });
    await sleep(30);
    check(!diskReads, 'closing during detection skips the disk check');

    widget = build({ saved: () => saved });
    window.set_child(widget);
    check(!buttons('Continue')[0].is_sensitive(), 'cannot continue before detection');
    check(has('start over'), 'a partial download may be lost');
    await until(() => has('Another program answers'), 'not Ollama');
    check(!buttons('Continue')[0].is_sensitive() && !web.paths().includes('POST /api/pull'), 'never continue against another program');
    check(has('Paused. Continue once Ollama is ready.'), 'say how to restart a download');
    check(twins.every((name) => labels().includes(name)), 'downloads with the same title show their full names');
    press('Cancel this download');
    check(labels().includes('Book'), 'a unique title stays short');
    close();
    web.stop();
    const empty = fakeOllama({ models: [] });
    write({ bars: [], voice: { baseUrl: `${empty.url}/v1` } });
    widget = build();
    window.set_child(widget);
    await until(() => has('No models yet') && buttons('Download').length === 2, 'a fresh Ollama');
    empty.state.pull = steps(2.1 * GB, 3);
    press('Download');
    await until(() => rowOf('granite4.1:8b') && has('Downloaded.'), 'one click gives a working model');
    close();

    // Keep the new rows and the cached answer together when refreshes overlap.
    let release;
    let delay = false;
    widget = build({ free: () => delay ? new Promise((resolve) => { release = resolve; }) : models.free() });
    window.set_child(widget);
    await until(() => rowOf('granite4.1:8b'), 'initial rows');
    empty.state.models = [sample('new:1', GB, ['completion'])];
    write({ bars: [], voice: { baseUrl: `${empty.url}/v1`, model: 'new:1' } });
    delay = true;
    press('Look again');
    await until(() => release, 'waiting for disk');
    delay = false;
    press('Look again');
    release(123 * GB);
    await until(() => rowOf('new:1') && has('Voice uses this'), 'second refresh draws identical answers');
    check(!has('123 GB free.'), 'old refresh cannot overwrite disk space');
    empty.state.fail['/api/tags'] = 503;
    press('Look again');
    await until(() => !has('Installed models'), 'list unavailable');
    check(!has('Another program answers') && has('model list'), 'distinguish a failed list from a different program');
    close();
    delete empty.state.fail['/api/tags'];

    const next = fakeOllama({ models: [] });
    let active;
    empty.state.pull = (c) => { active = c; };
    widget = build({ saved: () => saved });
    window.set_child(widget);
    await until(() => has('Ollama is running'), 'ready to continue');
    press('Continue');
    await until(() => active, 'running on first server');
    press('Download');
    check(has('Waits for the download'), 'second item waits');
    empty.state.fail['/api/tags'] = 503;
    press('Look again');
    await until(() => has('Ollama could not send the model list'), 'failed refresh during a download');
    check(!active.closed && buttons('Pause').length === 2, 'a failed list refresh leaves the queue running');
    delete empty.state.fail['/api/tags'];
    window.set_child(other);
    write({ bars: [], voice: { baseUrl: `${next.url}/v1` } });
    await until(() => active.closed, 'changing the address while hidden stops the running download');
    window.set_child(widget);
    await until(() => has('No models yet'), 'new server');
    check(active.closed && buttons('Continue').length === 2 && !next.paths().includes('POST /api/pull'),
        'changing servers pauses both running and waiting downloads');
    close();
    empty.stop();
    next.stop();

    // Keep the question open across a server change, replacement or change in use.
    const fullName = 'hf.co/author/Book-GGUF:Q4_0';
    const book = sample(fullName, GB, ['completion']);
    for (const change of ['server', 'content', 'users', 'missing', 'unreachable']) {
        const first = fakeOllama({ models: [change === 'missing' ? { ...book, digest: '' } : book] });
        const second = fakeOllama({ models: [book, sample('second:1', GB, [])] });
        const select = (server, model = '', localModel = '') =>
            write({ bars: [], voice: { baseUrl: `${server.url}/v1`, model }, agent: { localModel } });
        select(first);
        const questions = [];
        const beforeErrors = errors.length;
        let reply;
        widget = build({ confirm: async (_w, message, detail) => {
            questions.push([message, detail]);
            if (questions.length > 1) return false;
            return new Promise((resolve) => { reply = resolve; });
        } });
        window.set_child(widget);
        await until(() => rowOf('Book'), 'model before delete');
        buttons('Details and delete', rowOf('Book'))[0].set_active(true);
        if (change === 'users') select(first, fullName);
        press('Delete', 0, rowOf('Book'));
        if (change !== 'missing') check(questions[0][0] === `Delete ${fullName}?`, 'question includes author and version');
        if (change === 'server') {
            select(second);
            press('Look again');
            await until(() => rowOf('second:1'), 'other server loaded');
        } else if (change === 'content') first.state.models = [{ ...book, digest: 'replacement' }];
        else if (change === 'unreachable') first.state.fail['/api/tags'] = 503;
        else if (change === 'users') {
            check(has('Voice uses this'), 'badge changes with the question');
            select(first, '', fullName);
        }
        reply?.(true);
        const deleted = () => [first, second].some((s) => s.paths().includes('DELETE /api/delete'));
        await until(() => deleted() || errors.length > beforeErrors || questions.length > 1, `delete: ${change}`);
        check(!deleted(), `no stale delete: ${change}`);
        if (change === 'users') {
            check(questions[1]?.[1].includes('AI assistant') && !questions[1][1].includes('Voice')
                && has('AI assistant uses this') && !has('Voice uses this'), 'repeat with the current warning and badges');
        }
        close();
        first.stop();
        second.stop();
    }

    // If the server check is slow, a model list read in parallel can already be stale.
    let versions = 0;
    let currentBook = book;
    const slow = fakeServer(async (r, c) => {
        if (r.path === '/api/version') {
            if (++versions === 2) {
                await sleep(50);
                currentBook = { ...book, digest: 'changed' };
            }
            return c.send({ version: '0.40.22' });
        }
        if (r.path === '/api/tags') return c.send({ models: [currentBook] });
        return c.send({});
    });
    write({ bars: [], voice: { baseUrl: `${slow.url}/v1` } });
    widget = build();
    window.set_child(widget);
    await until(() => rowOf('Book'), 'model before slow check');
    const beforeSlow = errors.length;
    buttons('Details and delete', rowOf('Book'))[0].set_active(true);
    press('Delete', 0, rowOf('Book'));
    await until(() => errors.length > beforeSlow || slow.paths().includes('DELETE /api/delete'), 'slow server check');
    check(!slow.paths().includes('DELETE /api/delete'), 'verify the digest last');
    close();
    slow.stop();

    const replace = fakeOllama({ models: MODELS.slice(0, 7) });
    replace.state.models[6] = { ...MODELS[6], modified_at: '+010001-01-01T00:00:00Z' };
    write({ bars: [], voice: { baseUrl: `${replace.url}/v1` } });
    widget = build();
    window.set_child(widget);
    await until(() => has('Show all 7'), 'seven models');
    const filter = all(widget, (w) => w instanceof Gtk.SearchEntry)[0];
    filter.set_text('granite4.1:8b');
    await until(() => rowOf('granite4.1:8b') && !has('Show all 7'), 'one filtered match');
    buttons('Details and delete', rowOf('granite4.1:8b'))[0].set_active(true);
    check(!has('Added') && buttons('Delete', rowOf('granite4.1:8b'))[0]?.is_sensitive(), 'an invalid date leaves Delete available');
    press('Delete', 0, rowOf('granite4.1:8b'));
    await until(() => replace.state.models.length === 6 && !rowOf('granite4.1:8b'), 'delete the only match');
    check(all(widget, (w) => w === filter).length || !has('Nothing matches'), 'the filter remains clearable');
    filter.set_text('');
    await until(() => rowOf('granite4.1:3b'), 'cleared after delete');

    const toggle = buttons('Details and delete', rowOf('granite4.1:3b'))[0];
    toggle.set_active(true);
    await until(() => has('Apache License'), 'first license');
    replace.state.models[0] = { ...MODELS[0], size: 3 * GB, digest: 'new', details: { quantization_level: 'Q6_K' } };
    replace.state.show.license = 'New License';
    press('Look again');
    await until(() => texts(rowOf('granite4.1:3b')).includes('3.0 GB'), 'replacement drawn');
    await until(() => has('New License') && has('Q6_K'), 'open details follow the replacement');
    toggle.set_active(false);
    const shows = () => replace.paths().filter((path) => path === 'POST /api/show').length;
    const beforeShows = shows();
    replace.state.models[0] = { ...replace.state.models[0], size: 4 * GB, modified_at: '2026-03-01T00:00:00Z' };
    replace.state.show.license = 'Another License';
    press('Look again');
    await until(() => texts(rowOf('granite4.1:3b')).includes('4.0 GB'), 'modified');
    check(shows() === beforeShows, 'closed details do not ask for a license');
    toggle.set_active(true);
    await until(() => has('Another License'), 'new modification date invalidates the license');
    close();
    replace.stop();

    // Long list: off-screen rows wait until scrolled near the viewport.
    const many = fakeOllama({
        models: Array.from({ length: 30 }, (_, i) => sample(`m-${String(i).padStart(2, '0')}:7b`, 2 * GB,
            i < 12 ? ['completion', 'tools'] : ['completion'])),
    });
    write({ bars: [], voice: { baseUrl: `${many.url}/v1` } });
    widget = build();
    window.set_child(widget);
    await until(() => has('Show all 30'), 'many models');
    press('Show all 30');
    await new Promise((r) => widget.add_tick_callback(() => { r(); return GLib.SOURCE_REMOVE; }));
    const countRows = () => {
        const card = all(widget, (x) => x instanceof Gtk.Label && x.get_label() === 'Installed models')[0].get_parent().get_last_child();
        let n = 0;
        for (let r = card.get_first_child(); r; r = r.get_next_sibling()) if (r.has_css_class('settings-row')) n++;
        return n;
    };
    const initialBuilt = countRows();
    check(initialBuilt >= 12 && initialBuilt < 30, `lazy batch built ${initialBuilt} of 30`);
    const vadj = widget.get_vadjustment();
    for (let step = 0; step < 10 && countRows() < 30; step++) {
        vadj.set_value(Math.max(0, vadj.get_upper() - vadj.get_page_size()));
        await new Promise((r) => widget.add_tick_callback(() => { r(); return GLib.SOURCE_REMOVE; }));
    }
    check(countRows() === 30 && rowOf('m-29:7b'), 'scrolling loads the rest of the list');
    // The top twelve rows are identical before and after the filter widens.
    const [which] = all(widget, (w) => w instanceof Gtk.DropDown);
    const fullHeight = vadj.get_upper();
    which.set_selected(2);
    await until(() => countRows() === 12 && vadj.get_upper() < fullHeight, 'first twelve');
    const shortHeight = vadj.get_upper();
    vadj.set_value(vadj.get_upper() - vadj.get_page_size());
    which.set_selected(0);
    await until(() => countRows() > 12 && vadj.get_upper() > shortHeight, 'more rows without another scroll event');
    vadj.set_value(vadj.get_upper() - vadj.get_page_size());
    await until(() => countRows() === 30, 'all rows after widening');
    // Reorder and recycle rows across sorts, then open details on a moved row.
    const [, sortMany] = all(widget, (w) => w instanceof Gtk.DropDown);
    sortMany.set_selected(2);
    check(rowOf('m-00:7b') && rowOf('m-29:7b'), 'sorted by name');
    buttons('Details and delete', rowOf('m-29:7b'))[0].set_active(true);
    await until(() => texts(rowOf('m-29:7b')).includes('Apache License'), 'details after sort');
    close();
    many.stop();
    window.destroy();
}

async function inBroadway() {
    const broadway = GLib.find_program_in_path('gtk4-broadwayd');
    if (!broadway) return;
    const server = Gio.Subprocess.new([broadway, '--unixsocket', `${dir}/http.sock`, ':72'], Gio.SubprocessFlags.STDOUT_SILENCE);
    try {
        await until(() => GLib.file_test(`${dir}/http.sock`, GLib.FileTest.EXISTS), 'broadway');
        const child = Gio.Subprocess.new(['gjs', '-m', GLib.filename_from_uri(import.meta.url)[0], '--widgets'], Gio.SubprocessFlags.NONE);
        check(child.wait_check(null), 'page tests');
    } finally {
        server.force_exit();
        server.wait(null);
    }
}

try {
    write({ bars: [] });
    if (widgets) await pageTests();
    else {
        await requests();
        await pullChecks();
        await Promise.all([queue(), silence()]);
        await inBroadway();
    }
    print(`${widgets ? 'page' : 'local models'}: ${count} checks passed`);
} finally {
    const remove = (path) => {
        const info = path.query_info('standard::type', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        if (info.get_file_type() === Gio.FileType.DIRECTORY) {
            const e = path.enumerate_children('standard::name', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
            for (let i = e.next_file(null); i; i = e.next_file(null)) remove(path.get_child(i.get_name()));
            e.close(null);
        }
        path.delete(null);
    };
    remove(Gio.File.new_for_path(dir));
}
