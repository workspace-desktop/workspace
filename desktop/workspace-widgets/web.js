// Does the web requests of one widget run, then exits. The host starts it with the
// first request and closes its stdin at the end, so neither Soup nor a key stays in
// memory. One JSON text per line:
//   in    { call, url, method, headers, body, web, keys, widget, byUser, file }
//   out   { call, status, type, text } or { call, error, key }
// `web` is the list from manifest.js webHosts(). Every request and every redirect is
// checked against it, and so is the numeric address before anything is sent.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Soup from 'gi://Soup?version=3.0';
import { checkAddress, checkRequest, splitHost, splitUrl } from './lib/rules.js';
import { lookup } from './keyring.js';
import { readLines } from './lib/lines.js';
import System from 'system';
import { runMain, stdin, stdout } from './lib/stdio.js';

const SECONDS = 15;
const REDIRECTS = 3;
export const BYTES = 2 * 1024 * 1024;
// All answers of one run together. One web.js serves one run, so this bounds
// what it, the host and the sandbox hold of them (lib/budget.js).
const RUN_BYTES = 4 * 1024 * 1024;
// The longest line the host reads from here (LINE in lib/run.js). JSON writes some
// letters as six, so an answer within BYTES may still be longer than this.
const LINE = 2 * BYTES;
let received = 0;
// The host sets these, or they would undo a check.
// The method overrides would turn a read into a change on many servers.
const NOT_HEADERS = /^(host|connection|content-length|transfer-encoding|upgrade|te|trailer|expect|cookie2?|proxy-.*|sec-.*|accept-encoding|user-agent|x-http-method-override|x-http-method|x-method-override)$/i;

/**
 * The common ways a key may come back in an answer, longest first. This only saves
 * the widget from showing the key by mistake. A host can always return it in some
 * other form, which is why a widget with a key reaches no other host.
 */
const forms = (values) => [...new Set(values.flatMap((v) => [v, GLib.uri_escape_string(v, null, false), encodeURIComponent(v), v.replaceAll('/', '\\/')]))]
    .filter((v) => v.length >= 4).sort((a, b) => b.length - a.length);
/** `text` with every form of the keys in `values` replaced. */
const hide = (text, values) => forms(values).reduce((t, v) => t.split(v).join('•••'), text);

/** Does a key for `host` (from widget.json, with or without a port) belong to this address? */
const keyFits = (host, at) => {
    const k = splitHost(host);
    return k.host === at.host && (k.port === null ? at.port === 443 || at.port === 80 : k.port === at.port);
};

const wait = (start, finish) => new Promise((resolve, reject) => start((source, res) => {
    try { resolve(finish(source, res)); } catch (e) { reject(e); }
}));

// No proxy: the check on the numeric address would then see the proxy instead.
const session = new Soup.Session({ timeout: SECONDS, user_agent: 'Workspace-widget', proxy_resolver: null });
session.remove_feature_by_type(Soup.AuthManager.$gtype);

async function request(r) {
    let { url, method, body } = r;
    const deadline = new Gio.Cancellable();
    const timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, SECONDS, () => { deadline.cancel(); return GLib.SOURCE_REMOVE; });
    let refused = null;
    // The keys sent in this request, so that no answer and no redirect carries them on.
    const sent = [];
    const keyQueries = new Set();
    if (body !== undefined && body !== null && (method === 'GET' || method === 'HEAD')) throw new Error(`A ${method} request has no body`);
    try {
        for (let hop = 0; ; hop++) {
            const { entry, url: at, error } = checkRequest(url, method, r.web, r.byUser);
            if (error) throw new Error(error);
            let uri = GLib.Uri.parse(url, GLib.UriFlags.NON_DNS | GLib.UriFlags.ENCODED_PATH | GLib.UriFlags.ENCODED_QUERY | GLib.UriFlags.ENCODED_FRAGMENT);
            if (uri.get_host().toLowerCase() !== at.host.replace(/^\[|\]$/g, '')) throw new Error('The address is not clear');
            const mine = Object.entries(r.keys).filter(([, k]) => keyFits(k.host, at));
            const secret = [];
            for (const [name, k] of mine) {
                // checkAddress() below ends an http connection that leaves the local network, before anything is sent.
                if (at.scheme !== 'https' && !entry.local) throw new Error(`A key is only sent over https, and ${at.host} does not use it`);
                const value = await lookup(r.widget, name, k.host).catch((e) => { throw new Error(e instanceof GLib.Error ? 'The keyring did not answer' : e.message); });
                if (!value) throw Object.assign(new Error(`The key "${k.label}" is not filled in yet`), { key: name });
                secret.push([k, k.format.replace('{key}', () => value)]);
                sent.push(value, secret.at(-1)[1]);
                if (k.query) {
                    keyQueries.add(k.query);
                    const query = [uri.get_query(), `${k.query}=${GLib.uri_escape_string(secret.at(-1)[1], null, false)}`].filter(Boolean).join('&');
                    uri = GLib.Uri.build(uri.get_flags(), uri.get_scheme(), null, uri.get_host(), uri.get_port(), uri.get_path(), query, null);
                }
            }
            const msg = Soup.Message.new_from_uri(method, uri);
            if (!msg) throw new Error('The address is not valid');
            msg.set_flags(Soup.MessageFlags.NO_REDIRECT | Soup.MessageFlags.NEW_CONNECTION);
            const headers = msg.get_request_headers();
            headers.append('Accept', 'application/json, text/*;q=0.9, */*;q=0.5');
            for (const [k, v] of Object.entries(r.headers ?? {}).slice(0, 20)) {
                if (!/^[A-Za-z0-9-]{1,64}$/.test(k) || NOT_HEADERS.test(k) || /[\r\n\x00]/.test(String(v)) || String(v).length > 4096) throw new Error(`The header "${k.slice(0, 64)}" is not allowed`);
                headers.replace(k, String(v));
            }
            for (const [k, v] of secret) if (k.header) headers.replace(k.header, v);
            if (body !== undefined && body !== null) {
                msg.set_request_body_from_bytes(headers.get_one('Content-Type') ?? 'text/plain', new GLib.Bytes(new TextEncoder().encode(body)));
            }
            // Before the TLS handshake and before the request: is this address one the widget may reach?
            msg.connect('network-event', (_m, event, connection) => {
                if (event !== Gio.SocketClientEvent.CONNECTED) return;
                refused = checkAddress(connection.get_remote_address().get_address().to_string(), entry, at.scheme);
                if (refused) deadline.cancel();
            });
            const stream = await wait((done) => session.send_async(msg, GLib.PRIORITY_DEFAULT, deadline, done), (s, res) => s.send_finish(res));
            const status = msg.get_status();
            const to = msg.get_response_headers().get_one('Location');
            if ([301, 302, 303, 307, 308].includes(status) && to) {
                stream.close(null);
                if (method !== 'GET' && method !== 'HEAD') throw new Error(`${at.host} sent the change to another address`);
                if (hop >= REDIRECTS) throw new Error(`${at.host} redirects too often`);
                url = withoutKeys(GLib.Uri.resolve_relative(url, to, GLib.UriFlags.NON_DNS | GLib.UriFlags.ENCODED), keyQueries);
                if (forms(sent).some((v) => url.includes(v))) throw new Error(`${at.host} put the key into the address it sent the request on to`);
                continue;
            }
            const chunks = [];
            for (let total = 0; ;) {
                const part = await wait((done) => stream.read_bytes_async(65536, GLib.PRIORITY_DEFAULT, deadline, done), (s, res) => s.read_bytes_finish(res));
                if (part.get_size() === 0) break;
                total += part.get_size();
                received += part.get_size();
                if (total > BYTES) { deadline.cancel(); throw new Error(`The answer from ${at.host} is larger than 2 MB`); }
                if (received > RUN_BYTES) { deadline.cancel(); throw new Error('The answers of one run can have at most 4 MB together'); }
                chunks.push(part.toArray());
            }
            stream.close(null);
            const all = new Uint8Array(chunks.reduce((n, c) => n + c.length, 0));
            chunks.reduce((n, c) => { all.set(c, n); return n + c.length; }, 0);
            const type = msg.get_response_headers().get_one('Content-Type') ?? '';
            if (r.file) {
                if (status !== 200) throw new Error(`${at.host} has no such picture (${status})`);
                GLib.file_set_contents(r.file, all);
                return { status, type: hide(type, sent) };
            }
            // A server that repeats the request in its answer would hand the widget the key.
            return { status, type: hide(type, sent), text: hide(new TextDecoder().decode(all), sent) };
        }
    } catch (e) {
        if (refused) throw new Error(refused);
        const { host } = splitUrl(url) ?? { host: 'the website' };
        if (e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED) || e.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.TIMED_OUT)) throw new Error(`${host} did not answer in time`);
        if (e instanceof GLib.Error && !e.key) {
            throw Object.assign(new Error(/resolv|unreachable|connect|network|route/i.test(e.message) ? `Cannot reach ${host}. Check your internet connection` : hide(`${host}: ${e.message}`, sent)), { offline: true });
        }
        throw e;
    } finally {
        if (!deadline.is_cancelled()) GLib.source_remove(timer);
    }
}

/** `url` without the query fields in `names`. */
function withoutKeys(url, names) {
    if (names.size === 0) return url;
    const [head, query = null] = url.split('#')[0].split(/\?(.*)/s);
    if (query === null) return url;
    const keep = query.split('&').filter((f) => !names.has(decodeURIComponent(f.split('=')[0].replace(/\+/g, ' '))));
    return keep.length ? `${head}?${keep.join('&')}` : head;
}

const out = stdout();
let open = 0;
let ended = false;
const say = (o) => {
    let line = new TextEncoder().encode(`${JSON.stringify(o)}\n`);
    // The host ends this program after a longer line, and every other request with it.
    if (line.length > LINE) line = new TextEncoder().encode(`${JSON.stringify({ call: o.call, error: 'The answer is too large, or it is no text' })}\n`);
    out.write_all(line, null);
};
let finish;
runMain(() => new Promise((resolve) => { finish = resolve; }));
// At most two requests at a time. Each answer is up to 2 MB and web.js holds a
// few copies of it while it checks it, so this keeps web.js small however many
// requests a run makes. The others wait in order.
const AT_ONCE = 2;
let fetching = 0;
const later = [];
const inTurn = async (job) => {
    if (fetching < AT_ONCE) fetching++;
    else await new Promise((go) => later.push(go));
    try {
        return await job();
    } finally {
        const go = later.shift();
        if (go) go();
        else fetching--;
    }
};
readLines(stdin(), BYTES, (line) => {
    const r = JSON.parse(line);
    open++;
    inTurn(() => request(r)).then((a) => say({ call: r.call, ...a }), (e) => say({ call: r.call, error: e.message, key: e.key, offline: e.offline }))
        .finally(() => {
            // The copies of an answer lie outside the JavaScript heap, so nothing
            // else starts a collection for them.
            System.gc();
            if (--open === 0 && ended) finish();
        });
}).catch(() => {}).finally(() => {
    ended = true;
    if (open === 0) finish();
});
