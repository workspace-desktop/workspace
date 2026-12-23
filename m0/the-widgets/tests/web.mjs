// The web rules and the keys against real servers, in the network of closed.sh.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Soup from 'gi://Soup?version=3.0';
import { CACHE_DIR, findWidget, WIDGETS_DIR, KIT_DIR, readText } from '../lib/store.js';
import { permissionSentences } from '../lib/manifest.js';
import { runWidget } from '../lib/run.js';
import { loadPicture } from '../lib/pictures.js';
import { is, report } from './check.js';
import { runMain } from '../lib/stdio.js';

const KEY = 'sk-very-secret-1234';
const seen = [];
function serve(scheme, port) {
    const server = new Soup.Server(scheme === 'https' ? { tls_certificate: Gio.TlsCertificate.new_from_file(GLib.getenv('WIDGET_TLS')) } : {});
    server.add_handler(null, (_s, msg, path, query) => {
        const h = msg.get_request_headers();
        const all = {};
        h.foreach((k, v) => { all[k.toLowerCase()] = v; });
        seen.push({ scheme, port, path, query, method: msg.get_method(), headers: all, body: new TextDecoder().decode(msg.get_request_body().flatten().toArray()) });
        const to = { '/to-other': 'https://other.test/x', '/to-lan': 'https://lan.test/x', '/to-http': 'http://public.test/x', '/to-self': '/json', '/loop': '/loop', '/to-file': 'file:///etc/passwd' }[path];
        if (to) { msg.set_redirect(302, to); return; }
        // Some servers send the request back, and some redirect with the whole query.
        if (path === '/moved') { msg.set_redirect(301, `https://other.test/new?${msg.get_uri().get_query()}`); return; }
        const body = path.startsWith('/two-mb') ? JSON.stringify({ s: 'x'.repeat(2 * 1024 * 1024 - 100) }) : path === '/echo' ? JSON.stringify({ headers: all, query, raw: msg.get_uri().to_string() }) : path === '/odd' ? '\x01'.repeat(1024 * 1024) : path === '/big' ? 'x'.repeat(3 * 1024 * 1024) : path === '/svg' ? '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8"/></svg>' : JSON.stringify({ ok: true, path });
        // A service that is still working on it, and one that fails and repeats the request.
        if (path === '/later' || path === '/fail') {
            msg.set_status(path === '/later' ? 202 : 500, null);
            msg.set_response('text/plain', Soup.MemoryUse.COPY, new TextEncoder().encode(path === '/later' ? '\n  Not ready yet  \nTry again soon' : `Bad key ${all.authorization}\nmore`));
            return;
        }
        msg.set_status(path === '/missing' ? 404 : 200, null);
        msg.set_response('application/json', Soup.MemoryUse.COPY, new TextEncoder().encode(body));
    });
    server.listen_all(port, scheme === 'https' ? Soup.ServerListenOptions.HTTPS : 0);
    return server;
}

const make = (id, code, permissions, settings = []) => {
    const dir = GLib.build_filenamev([WIDGETS_DIR, id]);
    GLib.mkdir_with_parents(dir, 0o700);
    GLib.file_set_contents(`${dir}/widget.json`, JSON.stringify({ name: 'Test', description: 'A test.', permissions, settings }));
    GLib.file_set_contents(`${dir}/widget.js`, `export default async function (ctx) {\n${code}\n}\n`);
    const w = findWidget(id);
    if (!w.manifest) throw new Error(JSON.stringify(w.problems));
    return w;
};
const get = (id, permissions) => async (url, options = {}, more = {}) => {
    seen.length = 0;
    const w = make(id, `const r = await ctx.fetch(${JSON.stringify(url)}, ${JSON.stringify(options)}); return { type: 'text', text: r.status + ' ' + r.text().slice(0, 300) };`, permissions);
    const r = await runWidget(w, { settings: {}, ...more });
    return { text: r.tree?.text ?? '', error: r.error?.message ?? '', all: r };
};

function keyring(...args) {
    const p = Gio.Subprocess.new(['gjs', '-m', `${KIT_DIR}/keyring.js`, ...args], Gio.SubprocessFlags.STDIN_PIPE | Gio.SubprocessFlags.STDOUT_PIPE | Gio.SubprocessFlags.STDERR_PIPE);
    const [, out, err] = p.communicate_utf8(args[0] === 'store' ? `${KEY}\n` : null, null);
    return { code: p.get_exit_status(), out, err };
}

runMain(async () => {
    const servers = [serve('https', 443), serve('http', 80), serve('https', 8443)];
    const pub = get('pub', { web: ['public.test', { host: 'sneaky.test' }] });
    let r = await pub('https://public.test/json');
    is('a listed host answers', r.text.startsWith('200 {"ok":true'), r);
    is('the name of the program says little', seen[0]?.headers['user-agent'] === 'Workspace-widget', seen[0]);
    r = await pub('https://public.test/missing');
    is('a 404 is an answer', r.text.startsWith('404'), r);
    r = await pub('https://public.test/to-self');
    is('a redirect on the same host works', r.text.includes('"/json"'), r);
    for (const [what, url, text] of [
        ['an unlisted host', 'https://other.test/x', /not in permissions.web/],
        ['another port', 'https://public.test:8443/x', /not in permissions.web/],
        ['http on the internet', 'http://public.test/x', /not in permissions.web|https/],
        ['a sign-in in the address', 'https://a:b@public.test/x', /not a web address/],
        ['a name that points home', 'https://sneaky.test/x', /your own network/],
    ]) {
        r = await pub(url);
        is(`${what} is refused`, text.test(r.error) && seen.length === 0, { error: r.error, seen });
    }
    for (const [what, path, text] of [['another host', '/to-other', /not in permissions.web/], ['the local network', '/to-lan', /not in permissions.web/],
        ['http', '/to-http', /permissions.web|https/], ['a file', '/to-file', /not a web address/], ['itself without end', '/loop', /redirects too often/]]) {
        r = await pub(`https://public.test${path}`);
        is(`a redirect to ${what} is refused`, text.test(r.error) && seen.every((s) => s.path === path), { error: r.error, n: seen.length });
    }
    r = await pub('https://public.test/big');
    is('a big answer is refused', /larger than 2 MB/.test(r.error), r);
    // One megabyte, which JSON writes as six.
    r = await runWidget(make('pub', `const [odd, fine] = await Promise.allSettled([ctx.fetch('https://public.test/odd'), ctx.fetch('https://public.test/json')]);
        return odd.reason?.message + ' / ' + fine.value?.status;`, { web: ['public.test'] }), { settings: {} });
    is('an answer too large as JSON fails alone', /^The answer is too large, or it is no text \/ 200$/.test(r.tree?.text), r.tree ?? r.error);
    r = await pub('https://public.test/x', { method: 'POST', body: { a: 1 } }, { byUser: true });
    is('a write needs the permission', /"write": true/.test(r.error) && seen.length === 0, r);
    r = await pub('https://public.test/x', { headers: { Host: 'other.test' } });
    is('the Host header is refused', /header "Host"/.test(r.error) && seen.length === 0, r);
    const writes = get('writes', { web: [{ host: 'public.test', write: true }] });
    r = await writes('https://public.test/x', { method: 'POST', body: { a: 1 } });
    is('a write needs a click', /after a click/.test(r.error) && seen.length === 0, r);
    r = await writes('https://public.test/x', { method: 'POST', body: { a: 1 } }, { byUser: true });
    is('a write after a click goes out', seen[0]?.body === '{"a":1}' && seen[0].headers['content-type'] === 'application/json', seen);
    r = await writes('https://public.test/to-self', { method: 'DELETE' }, { byUser: true });
    is('a write does not follow a redirect', /another address/.test(r.error) && seen.length === 1, r);
    const lan = get('lan', { web: [{ host: 'lan.test', local: true }, { host: 'localhost', local: true }, { host: 'public.test', local: true }] });
    r = await lan('http://lan.test/x');
    is('a local host the user allowed answers', r.text.startsWith('200'), r);
    r = await lan('http://public.test/x');
    is('http never goes to the internet', /must use https|own network/.test(r.error) && seen.length === 0, r);
    r = await lan('https://public.test/x');
    is('a host asked for in the own network is not reached on the internet', /only in your own network/.test(r.error) && seen.length === 0, r);
    r = await pub('https://public.test/x', { headers: { 'X-HTTP-Method-Override': 'DELETE' } });
    is('a read cannot ask to be a change', /header "X-HTTP-Method-Override"/.test(r.error) && seen.length === 0, r);
    r = await pub('https://public.test/x', { body: 'x' });
    is('a read has no body', /has no body/.test(r.error) && seen.length === 0, r);

    // Keys.
    const token = { token: { label: 'token', host: 'public.test', header: 'Authorization', format: 'Bearer {key}' } };
    const perms = { web: ['public.test'], keys: token };
    // A host may hand the key back in any form (review 2, finding 3), so a widget
    // with a key reaches nothing but the hosts of its keys.
    const refused = (permissions, settings = []) => { try { make('mixed', 'return "x";', permissions, settings); return 'made'; } catch (e) { return e.message; } };
    is('a widget with a key lists no other host', /may reach only the hosts of its keys, and \\"other.test\\" is not one/.test(refused({ web: ['public.test', 'other.test'], keys: token })), refused({ web: ['public.test', 'other.test'], keys: token }));
    is('nor an address from a setting', /not an address from a setting/.test(refused({ web: ['public.test', { setting: 'u' }], keys: token }, [{ key: 'u', label: 'Server', type: 'url' }])));
    is('nor opens another host', /is not one/.test(refused({ web: ['public.test'], keys: token, open: { web: ['other.test'] } })) && /in place of/.test(refused({ web: ['public.test'], keys: token, open: { web: 'any' } })));
    is('nor runs commands', /has no commands/.test(refused({ web: ['public.test'], keys: token, commands: { a: { run: ['true'], when: 'refresh' } } })));
    const keyed = get('keyed', perms);
    r = await keyed('https://public.test/x');
    is('a missing key is named', /not filled in/.test(r.error) && r.all.error.key === 'token' && seen.length === 0, r.all);
    let k = keyring('store', 'keyed', 'token', 'public.test');
    is('a key is stored', k.code === 0, k);
    is('storing says nothing back', !`${k.out}${k.err}`.includes(KEY), k);
    k = keyring('has', 'keyed', 'token', 'public.test');
    is('"has" only says yes', k.code === 0 && k.out === '', k);
    is('another widget has no key', keyring('has', 'pub', 'token', 'public.test').code === 3);
    r = await keyed('https://public.test/x', { headers: { authorization: 'mine' } });
    is('the host puts the key in', seen[0]?.headers.authorization === `Bearer ${KEY}`, seen);
    is('the widget never sees the key', !JSON.stringify(r).includes(KEY), r);
    r = await keyed('https://other.test/x');
    is('it cannot ask another host', r.error !== '' && seen.length === 0, r);
    r = await keyed('https://public.test/to-other');
    is('nor be sent on to one', r.error !== '' && seen.length === 1, seen);
    const query = { web: ['public.test'], keys: { token: { label: 'token', host: 'public.test', query: 'appid' } } };
    r = await get('keyed', query)('https://public.test/x?a=1');
    is('a key can go in the address', seen[0]?.query?.appid === KEY && seen[0].query.a === '1', seen);
    is('and stays out of the answer', !JSON.stringify(r).includes(KEY), r);
    // A server that repeats the request, and one that redirects with the whole query.
    // Hiding the key there is only a help: it would not stop a host that changes its form.
    r = await get('keyed', query)('https://public.test/echo?a=1');
    is('a key in the address that comes back is hidden', seen[0]?.query?.appid === KEY && !JSON.stringify(r).includes(KEY) && r.text.includes('•••'), r.text);
    r = await keyed('https://public.test/echo');
    is('a key in a header that comes back is hidden', seen[0]?.headers.authorization === `Bearer ${KEY}` && !JSON.stringify(r).includes(KEY), r.text);
    r = await keyed('https://public.test/fail');
    const failed = r.all.web?.[0];
    is('a failed answer is listed with its first line', failed?.status === 500 && !failed.ok && failed.first === 'Bad key •••', r.all.web);
    is('the log names it without the key', r.all.log.some((l) => l === 'GET public.test answered 500: Bad key •••') && !JSON.stringify(r.all).includes(KEY), r.all.log);
    r = await pub('https://public.test/later');
    is('"not ready yet" is listed', r.all.web?.[0]?.status === 202 && r.all.web[0].ok && r.all.web[0].first === 'Not ready yet', r.all.web);
    r = await pub('https://public.test/json');
    is('a good answer is listed without its text', r.all.web?.[0]?.ok === true && r.all.web[0].first === '' && !r.all.log.some((l) => /answered/.test(l)), r.all);
    r = await get('keyed', query)('https://public.test/moved?x=1');
    is('a redirect with the key in the address goes nowhere', seen.length === 1 && !JSON.stringify(r).includes(KEY), { seen, r: r.text || r.error });
    // A computer in the user's own network often has no https.
    const own = { web: [{ host: 'lan.test', local: true }, { host: 'public.test', local: true }], keys: { near: { label: 'near', host: 'lan.test', header: 'X-Key' }, far: { label: 'far', host: 'public.test', header: 'X-Key' } } };
    for (const [key, host] of [['near', 'lan.test'], ['far', 'public.test']]) keyring('store', 'own', key, host);
    r = await get('own', own)('http://lan.test/x');
    is('a key goes over http in the local network', seen[0]?.headers['x-key'] === KEY, r);
    r = await get('own', own)('http://public.test/x');
    is('and never over http to the internet', r.error !== '' && seen.length === 0, r);
    is('the question says so', permissionSentences(findWidget('own').manifest).some((t) => /without encryption/.test(t)));
    is('a key is removed', keyring('clear', 'keyed', 'token', 'public.test').code === 0 && keyring('has', 'keyed', 'token', 'public.test').code === 3);
    // Delete clears every key of a widget, also one its widget.json no longer names.
    keyring('store', 'own', 'old-name', 'gone.test');
    is('forget clears every key of one widget', keyring('forget', 'own').code === 0
        && [['near', 'lan.test'], ['far', 'public.test'], ['old-name', 'gone.test']].every(([key, host]) => keyring('has', 'own', key, host).code === 3));
    keyring('store', 'keyed', 'token', 'public.test');
    is('and leaves the others', keyring('forget', 'own').code === 0 && keyring('has', 'keyed', 'token', 'public.test').code === 0);
    is('forget needs a widget', keyring('forget').code !== 0);
    // Without the user nobody can unlock it, and saying that the keys are gone would be wrong.
    const { default: Secret } = await import('gi://Secret?version=1');
    const service = Secret.Service.get_sync(Secret.ServiceFlags.LOAD_COLLECTIONS, null);
    service.lock_sync(service.get_collections(), null);
    k = keyring('forget', 'keyed');
    is('a locked keyring keeps its keys and says so', k.code !== 0 && /stayed locked|prompt/i.test(k.err), k);

    const w = make('pic', 'return "x";', { web: ['public.test'] });
    const p = await loadPicture(w, {}, 'https://public.test/svg', 16, 16);
    is('a picture from the web', p.width === 16, p.width);
    seen.length = 0;
    await loadPicture(w, {}, 'https://public.test/svg', 16, 16);
    is('comes from the cache the second time', seen.length === 0);
    // check and preview run before the user said yes.
    const near = make('near-pic', 'return "x";', { web: ['public.test', { host: 'lan.test', local: true }] });
    const load = (url, test) => { seen.length = 0; return loadPicture(near, {}, url, 16, 16, false, test).then(() => 'loaded', (e) => e.message); };
    let got = await load('http://lan.test/svg?1', true);
    is('a test run loads no picture from the local network', /loads no picture from lan.test/.test(got) && seen.length === 0, got);
    got = await load('https://public.test/to-lan', true);
    is('nor over a redirect', got !== 'loaded' && seen.length === 1, { got, seen });
    got = await load('http://lan.test/svg?1', false);
    is('an allowed widget does', got === 'loaded' && seen.length === 1, got);
    got = await load('http://lan.test/svg?1', true);
    is('and a test run does not take that one from the cache', /loads no picture from lan.test/.test(got), got);
    // Two days old, the picture an allowed widget still shows when the download fails.
    const kept = Gio.File.new_for_path(`${CACHE_DIR}/near-pic/${GLib.compute_checksum_for_string(GLib.ChecksumType.SHA256, 'http://lan.test/svg?1', -1)}`);
    kept.set_attribute_uint64('time::modified', Math.floor(Date.now() / 1000) - 2 * 86400, Gio.FileQueryInfoFlags.NONE, null);
    got = await load('http://lan.test/svg?1', true);
    is('nor an old one', /loads no picture from lan.test/.test(got) && seen.length === 0, got);
    is('an unlisted picture is refused', await loadPicture(w, {}, 'https://other.test/svg', 16, 16).then(() => false, (e) => /permissions.web/.test(e.message)));
    is('a widget with a key loads no picture from another host', await loadPicture(findWidget('keyed'), {}, 'https://other.test/svg', 16, 16).then(() => false, (e) => /permissions.web/.test(e.message)));
    is('the question says where the key may go', permissionSentences(findWidget('keyed').manifest).some((t) => t === 'It can reach no other address than public.test, and public.test receives what it sends.')
        && !permissionSentences(findWidget('keyed').manifest).some((t) => /only there|never/.test(t)));
    // Three requests to one host at once. web.js closed no answer, so libsoup kept
    // both its connections to the host and the third waited for the end of the run.
    r = await runWidget(make('three', "const rs = await Promise.all([1, 2, 3].map((i) => ctx.fetch(`https://public.test/n${i}`))); return { type: 'text', text: rs.map((x) => x.status).join(' ') };", { web: ['public.test'] }), { settings: {} });
    is('three requests to one host at once all come back', r.tree?.text === '200 200 200' && r.ms < 5000, r.error ?? r.ms);
    // A run gets at most 4 MB of answers together (lib/budget.js).
    r = await runWidget(make('six-mb', "const rs = await Promise.all([1, 2, 3].map((i) => ctx.fetch(`https://public.test/two-mb${i}`).then((x) => x.text().length, (e) => e.message))); return { type: 'text', text: rs.join(' | ') };", { web: ['public.test'] }), { settings: {} });
    const parts = r.tree?.text.split(' | ') ?? [];
    is('a run gets at most 4 MB of answers together', parts.filter((x) => x === String(2 * 1024 * 1024 - 100 + 8)).length === 2 && parts.some((x) => /at most 4 MB together/.test(x)), r.tree?.text ?? r.error);
    // A sandbox that stops reading its answers must not stop the host. Its pipe
    // blocked, and GIO wrote the whole answer at once on the main thread.
    let last = GLib.get_monotonic_time();
    let gap = 0;
    const beat = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 50, () => {
        const now = GLib.get_monotonic_time();
        gap = Math.max(gap, now - last);
        last = now;
        return GLib.SOURCE_CONTINUE;
    });
    // The widget asks for 2 MB, then sleeps without using the processor, so nothing
    // reads its stdin for 4 seconds.
    const sleeper = make('stops-reading', "const answer = ctx.fetch('https://public.test/two-mb'); GLib.usleep(4000000); return { type: 'text', text: String((await answer).text().length) };", { web: ['public.test'] });
    GLib.file_set_contents(`${sleeper.dir}/widget.js`, `import GLib from 'gi://GLib';\n${readText(`${sleeper.dir}/widget.js`)}`);
    r = await runWidget(sleeper, { settings: {} });
    GLib.source_remove(beat);
    is('a sandbox that stops reading does not stop the host', gap < 1000000 && r.tree?.text === String(2 * 1024 * 1024 - 100 + 8), `${gap / 1000} ms, ${r.error?.message ?? r.tree?.text}`);
    is('three servers ran', servers.length === 3);
    return report('web');
});
