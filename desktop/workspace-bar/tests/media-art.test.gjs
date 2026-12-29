// The quick settings album art loader against real files and a local HTTP
// server on 127.0.0.1: the scaled square decode, the byte and pixel caps, the
// file type checks, the request it sends, cancellation, the cache, and teardown.
// Run: dbus-run-session -- gjs -m desktop/workspace-bar/tests/media-art.test.gjs
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf?version=2.0';
import Soup from 'gi://Soup?version=3.0';
import system from 'system';
import { artLoader, artRedirect, playerCover, sharedArt, ART_MAX_BYTES, ART_MAX_PIXELS } from '../media-core.js';

const check = (c, m) => {
    if (!c) {
        printerr(`FAIL ${m}`);
        system.exit(1);
    }
    print(`ok ${m}`);
};
const until = (cond, ms = 8000) => {
    const end = Date.now() + ms;
    while (!cond() && Date.now() < end) GLib.MainContext.default().iteration(false);
    return cond();
};
const spin = (ms) => until(() => false, ms);

const dir = GLib.dir_make_tmp('media-art-test-XXXXXX');
const path = (n) => GLib.build_filenamev([dir, n]);
const uri = (n) => GLib.filename_to_uri(path(n), null);
const image = (w, h, type, name) => {
    const pb = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, false, 8, w, h);
    pb.fill(0x3584e4ff);
    pb.savev(path(name), type, [], []);
    return GLib.file_get_contents(path(name))[1];
};
const pngBytes = image(400, 300, 'png', 'a.png');
image(1280, 720, 'jpeg', 'wide.jpg');
GLib.file_set_contents(path('a.svg'), '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"/>');
// A PNG header claiming 50000 x 50000 pixels, padded with garbage.
const bomb = new Uint8Array(4096);
bomb.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52, 0, 0, 0xc3, 0x50, 0, 0, 0xc3, 0x50]);
GLib.file_set_contents(path('bomb.png'), bomb);
// Valid images one pixel either side of the pixel cap: only the cap refuses the larger one.
image(3000, 3000, 'png', 'cap.png');
image(3001, 3000, 'png', 'over-cap.png');
check(3000 * 3000 <= ART_MAX_PIXELS && 3001 * 3000 > ART_MAX_PIXELS, 'the cap sits between the two images');
// A decodable PNG bigger than the byte cap (noise does not compress), so only
// the cap can refuse it.
const noise = new Uint8Array(1400 * 1400 * 3);
for (let i = 0, x = 1; i < noise.length; i++) {
    x = (Math.imul(x, 1103515245) + 12345) >>> 0;
    noise[i] = x >>> 24;
}
GdkPixbuf.Pixbuf.new_from_bytes(new GLib.Bytes(noise), GdkPixbuf.Colorspace.RGB, false, 8, 1400, 1400, 1400 * 3)
    .savev(path('big.png'), 'png', [], []);
const big = GLib.file_get_contents(path('big.png'))[1];
check(big.length > ART_MAX_BYTES && GdkPixbuf.Pixbuf.new_from_file(path('big.png')).get_width() === 1400,
    `the big image decodes and is over the byte cap (${big.length} bytes)`);
GLib.mkdir_with_parents(path('dir.png'), 0o700);
const fifo = Gio.Subprocess.new(['mkfifo', path('fifo.png')], Gio.SubprocessFlags.NONE);
fifo.wait(null);

// --- a local server ---------------------------------------------------------------
const requests = [];
const server = new Soup.Server({});
const serve = (p, fn) => server.add_handler(p, (_s, msg) => {
    const h = msg.get_request_headers();
    requests.push({ path: p, ua: h.get_one('User-Agent'), cookie: h.get_one('Cookie'), auth: h.get_one('Authorization'), accept: h.get_one('Accept') });
    fn(msg);
});
const reply = (msg, status, bytes, type = 'image/png') => {
    msg.set_status(status, null);
    msg.get_response_headers().set_content_type(type, null);
    if (bytes) msg.get_response_body().append_bytes(new GLib.Bytes(bytes));
};
serve('/a.png', (m) => reply(m, 200, pngBytes));
let heldReply = null; // the first request, answered after the second
serve('/race.png', (m) => {
    reply(m, 200, pngBytes);
    if (heldReply) return;
    heldReply = m;
    m.pause();
});
const held = []; // requests the test answers itself
for (const p of ['/first.png', '/second.png', '/slow-small.png', '/slow-sharp.png']) {
    serve(p, (m) => {
        held.push(m);
        m.pause();
    });
}
serve('/missing.png', (m) => reply(m, 404, null));
serve('/auth.png', (m) => {
    m.get_response_headers().append('WWW-Authenticate', 'Basic realm="x"');
    reply(m, 401, null);
});
serve('/big.png', (m) => {
    // Chunked, so no Content-Length warns the client: the read cap has to stop it.
    m.get_response_headers().set_encoding(Soup.Encoding.CHUNKED);
    reply(m, 200, big);
});
const redirect = (to) => (m) => {
    m.get_response_headers().append('Location', to);
    m.set_status(302, null);
};
serve('/moved.png', (m) => redirect('/a.png')(m));
serve('/loop.png', (m) => redirect('/loop.png')(m));
serve('/to-proxied.png', (m) => redirect(`http://localhost:${port}/a.png`)(m));
serve('/to-userinfo.png', (m) => redirect(`http://user:pw@127.0.0.1:${port}/a.png`)(m));
serve('/svg.png', (m) => reply(m, 200, new TextEncoder().encode('<svg xmlns="http://www.w3.org/2000/svg"/>'), 'image/svg+xml'));
server.listen_local(0, Soup.ServerListenOptions.IPV4_ONLY);
const port = server.get_uris()[0].get_port();
const http = (p) => `http://127.0.0.1:${port}${p}`;

// --- the loader ---------------------------------------------------------------------
const errors = [];
const cleanups = [];
let alive = true;
const timers = new Set();
const ctx = {
    Gio, GLib, Gdk,
    logError: (e, m) => { errors.push(m); printerr(`${m} ${e}`); },
    timeoutAdd: (ms, cb) => {
        const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
            timers.delete(id);
            return cb();
        });
        timers.add(id);
        return id;
    },
    timeoutRemove: (id) => {
        if (timers.delete(id)) GLib.source_remove(id);
    },
};
const life = { cancel: new Gio.Cancellable(), alive: () => alive, onCleanup: (f) => cleanups.push(f) };
const art = artLoader(ctx, life);
const load = (url, px = 112) => {
    const r = { done: false, tex: undefined };
    r.cancel = art.load(url, px, `${px}|${url}`, (t) => {
        r.done = true;
        r.tex = t;
    });
    return r;
};
const ok = (url, px, what) => {
    const r = load(url, px);
    check(until(() => r.done), `${what}: loaded`);
    check(r.tex instanceof Gdk.Texture && r.tex.get_width() === px && r.tex.get_height() === px,
        `${what}: ${px} px square (${r.tex?.get_width()} x ${r.tex?.get_height()})`);
    return r;
};
const fails = (url, what) => {
    const r = load(url);
    check(until(() => r.done), `${what}: answered`);
    check(r.tex === null, `${what}: refused`);
};

ok(uri('a.png'), 112, 'file png');
ok(uri('wide.jpg'), 112, 'file jpeg, cropped');
ok(uri('wide.jpg'), 168, 'scale 3');
fails(uri('a.svg'), 'svg');
check(art.cache.get(`112|${uri('a.svg')}`) === null, 'a failure is cached as null');
fails(uri('bomb.png'), 'pixel bomb header');
ok(uri('cap.png'), 112, 'an image at the pixel cap');
fails(uri('over-cap.png'), 'a valid image one pixel column over the cap');
fails(uri('big.png'), 'file over the byte cap');
fails(uri('dir.png'), 'directory');
fails(uri('fifo.png'), 'fifo');
fails('file:///dev/zero', 'device');
fails(uri('nothing-here.png'), 'missing file');
fails('ftp://127.0.0.1/a.png', 'other scheme');
check(art.cache.size <= 6, `the cache stays small (${art.cache.size})`);

// Eight file loads at once: two read at a time, the rest wait their turn, and
// every one answers with its art.
{
    const many = [];
    for (let i = 0; i < 8; i++) {
        const r = { done: false, tex: undefined };
        art.load(uri('a.png'), 40 + i, `many${i}`, (t) => {
            r.done = true;
            r.tex = t;
        });
        many.push(r);
    }
    check(until(() => many.every((r) => r.done)), 'eight file loads at once all answer');
    check(many.every((r, i) => r.tex instanceof Gdk.Texture && r.tex.get_width() === 40 + i), 'each with its own art');
}

ok(http('/a.png'), 112, 'http png');
// A small load that ends after a larger one of the same cover.
{
    const widths = [];
    art.load(http('/race.png'), 32, 'race', (t) => widths.push(t?.get_width()));
    check(until(() => heldReply), 'the small one waits for its answer');
    art.load(http('/race.png'), 112, 'race', (t) => widths.push(t?.get_width()));
    check(until(() => widths.length === 1) && widths[0] === 112, 'the large one is done first');
    heldReply.unpause();
    check(until(() => widths.length === 2) && widths[1] === 32, 'the small one still answers its own caller');
    check(art.cache.get('race').get_width() === 112, 'the sharper one stays');

    // A sharper one that cannot be had: the one there is counts for that size.
    const small = art.cache.get('race');
    let answer;
    art.load(http('/missing.png'), 168, 'race', (t) => { answer = t; });
    check(until(() => answer !== undefined) && answer === small, 'the smaller one answers for it');
    check(art.madeFor.get(small) === 168, 'and nobody asks for the sharper one again');
}
// Bars on two screens with different scales load the same cover at two sizes. One load
// fails and the other does not: both bars show the cover, whichever ends first. The
// deadline of a load is two seconds here.
const hurried = new Proxy(GLib, {
    get: (glib, key) => (key === 'timeout_add' ? (prio, ms, fn) => glib.timeout_add(prio, Math.min(ms, 2000), fn) : glib[key]),
});
for (const [name, failsFirst] of [['/first.png', true], ['/second.png', false], ['/slow-small.png'], ['/slow-sharp.png']]) {
    const uses = [];
    const shared = { alive: () => true, onCleanup: (f) => uses.push(f) };
    const slow = name.startsWith('/slow');
    const arts = sharedArt(slow ? { ...ctx, GLib: hurried } : ctx, shared);
    const player = { busName: 'org.mpris.MediaPlayer2.nobody', desktopEntry: '', artUrl: http(name), webArt: true };
    const covers = [1, 2].map((scale) => {
        const image = {
            shows: null, get_scale_factor: () => scale, set_pixel_size: () => {}, clear: () => { image.shows = null; },
            set_from_paintable: (t) => { image.shows = t; }, set_from_gicon: () => { image.shows = 'icon'; }, set_from_icon_name: () => { image.shows = 'icon'; },
        };
        const frame = { add_css_class: () => {}, remove_css_class: () => {} };
        const cover = playerCover(ctx, arts, { image, frame, side: () => 32, iconSide: () => 24 });
        const count = held.length;
        cover.load(player);
        check(until(() => held.length === count + 1), `${name}: the bar at scale ${scale} asks`);
        return { image, cover };
    });
    // The load that fails gets a 404, or no answer before its deadline.
    const late = name === '/slow-sharp.png' ? 1 : 0;
    const [bad, good] = [held.at(late - 2), held.at(-1 - late)];
    const answer = () => {
        reply(good, 200, pngBytes);
        good.unpause();
    };
    const fail = () => {
        if (slow) return spin(2500);
        reply(bad, 404, null);
        bad.unpause();
        return spin(300);
    };
    if (slow) {
        answer();
        fail();
    } else for (const step of failsFirst ? [fail, answer] : [answer, fail]) step();
    check(until(() => covers.every(({ image }) => image.shows instanceof Gdk.Texture)), `${name}: both show the cover`);
    if (name === '/slow-sharp.png') {
        const count = held.length;
        covers[1].cover.load(player, true);
        check(until(() => held.length === count + 1), 'the sharper one that ran out of time is asked for again');
        reply(held.at(-1), 200, pngBytes);
        held.at(-1).unpause();
        check(until(() => covers[1].image.shows.get_width() === 112), 'and replaces the smaller one');
    }
    for (const { cover } of covers) cover.dispose();
    for (const f of uses) f();
}
const req = requests.find((r) => r.path === '/a.png');
check(req.ua === 'Workspace-shell' && req.cookie === null && req.auth === null && req.accept === 'image/*',
    `request headers ${JSON.stringify(req)}`);
fails(http('/missing.png'), 'http 404');
fails(http('/auth.png'), 'http 401');
check(!requests.some((r) => r.path === '/auth.png' && r.auth), 'no credentials offered');
fails(http('/big.png'), 'http body over the byte cap');
fails(http('/svg.png'), 'http svg');
ok(http('/moved.png'), 112, 'a redirect to http is followed');
const before = requests.filter((r) => r.path === '/a.png').length;
fails(http('/to-userinfo.png'), 'a redirect to a URL with credentials');
check(requests.filter((r) => r.path === '/a.png').length === before, 'the refused redirect target got no request');
check(!requests.some((r) => r.path === '/a.png' && r.auth), 'no credentials sent after the redirect');

// DNS rebinding: a second loader sends every connection to 127.0.0.1, as a
// public name that resolves there would. A LAN name may land there; a public
// one gets no request through.
const lan = artLoader(ctx, life, { remoteConnectable: Gio.InetSocketAddress.new_from_string('127.0.0.1', port) });
const viaLan = (url) => {
    const r = { done: false, tex: undefined };
    lan.load(url, 112, `112|${url}`, (t) => {
        r.done = true;
        r.tex = t;
    });
    check(until(() => r.done), `${url}: answered`);
    return r.tex;
};
const seen = requests.length;
check(viaLan('http://nas/a.png') instanceof Gdk.Texture, 'a LAN name may reach a loopback address');
check(requests.length === seen + 1, 'that request reached the server');
check(viaLan('http://art.example.com/a.png') === null, 'a public name that lands on loopback is refused');
check(requests.length === seen + 1, `no request from the public name reached the server (${requests.length - seen})`);

// A URL the system would send through a proxy is not fetched at all.
const viaLoader = (loader, url) => {
    const r = { done: false, tex: undefined };
    loader.load(url, 112, `112|${url}`, (t) => {
        r.done = true;
        r.tex = t;
    });
    check(until(() => r.done), `${url}: answered`);
    return r.tex;
};
const proxied = artLoader(ctx, life, { proxyResolver: Gio.SimpleProxyResolver.new('http://127.0.0.1:9', null) });
const direct = artLoader(ctx, life, { proxyResolver: Gio.SimpleProxyResolver.new(null, null) });
const seenProxy = requests.length;
check(viaLoader(proxied, http('/a.png')) === null, 'a proxied URL is refused');
check(requests.length === seenProxy, 'and sends nothing');
check(viaLoader(direct, http('/a.png')) instanceof Gdk.Texture && requests.length === seenProxy + 1, 'a direct URL loads');

// Each hop asks for its own route: 127.0.0.1 goes direct here, localhost does not.
const mixed = artLoader(ctx, life, { proxyResolver: Gio.SimpleProxyResolver.new('http://127.0.0.1:9', ['127.0.0.1']) });
const sent = () => requests.filter((r) => r.path === '/a.png').length;
const seenMixed = sent();
check(viaLoader(mixed, http('/moved.png')) instanceof Gdk.Texture && sent() === seenMixed + 1, 'a redirect that stays direct loads');
check(viaLoader(mixed, http('/to-proxied.png')) === null, 'a redirect to a proxied host is refused');
check(sent() === seenMixed + 1, 'and sends that host nothing');
check(viaLoader(direct, http('/to-proxied.png')) instanceof Gdk.Texture, 'the same redirect loads without a proxy');
fails(http('/loop.png'), 'a redirect loop');
check(requests.filter((r) => r.path === '/loop.png').length === 6, 'which stops after five hops');
check(artRedirect(GLib, 'https://a.example/x/y.png?q', '../z.png') === 'https://a.example/z.png', 'a relative redirect');
for (const bad of ['http://a.example/z.png', 'file:///etc/passwd', 'https://u:p@a.example/z.png', '', null])
    check(artRedirect(GLib, 'https://a.example/y.png', bad) === null, `no redirect from https to ${bad}`);

// A cancelled load never answers and is not cached.
const c = load(uri('a.png'), 64);
c.cancel.cancel();
spin(500);
check(!c.done && art.cache.get(`64|${uri('a.png')}`) === undefined, 'a cancelled load stays silent');

// Dropping an in-flight load cancels it and keeps its texture out of the cache.
const d = load(uri('cap.png'), 72);
spin(5);
art.drop(d.cancel);
spin(500);
check(!d.done && art.cache.get(`72|${uri('cap.png')}`) === undefined, 'a dropped load never populates the cache');

// Teardown: in-flight loads stop, nothing answers, the cache empties.
const late = load(http('/a.png'), 96);
alive = false;
life.cancel.cancel();
for (const f of cleanups.reverse()) f();
spin(800);
check(!late.done && art.cache.size === 0, 'teardown: no answer, empty cache');
check(timers.size === 0, `no timer left (${timers.size})`);
check(errors.length === 0, `nothing logged (${errors.join('; ')})`);

server.disconnect();
for (const n of ['a.png', 'wide.jpg', 'a.svg', 'bomb.png', 'big.png', 'fifo.png', 'cap.png', 'over-cap.png']) GLib.unlink(path(n));
GLib.rmdir(path('dir.png'));
GLib.rmdir(dir);
print('media-art: all checks passed');
