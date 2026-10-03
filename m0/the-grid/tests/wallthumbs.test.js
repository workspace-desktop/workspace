// Headless: dbus-run-session -- gjs -m the-grid/tests/wallthumbs.test.js
//
// Drives the wallpaper thumbnail cache with hand-held stat and decode calls, so
// every async ordering below is exact: a reopen while a decode runs, a file
// changing or going away mid-decode, two card sizes for one path.
import GLib from 'gi://GLib';
import System from 'system';
import { createWallThumbs, oneAtATime } from '../wallthumbs.js';

let failures = 0;
const check = (name, ok) => { if (ok) print(`ok - ${name}`); else { failures++; print(`FAIL - ${name}`); } };

// A fake disk: `files[path]` is the current version (null = missing). Stat and
// decode calls queue up and resolve only when the test says so.
function harness() {
    const files = {};
    const stats = [];
    const decodes = [];
    const thumbs = createWallThumbs({
        stat: (path, done) => stats.push({ path, done }),
        // A decode returns a "texture" naming the version it read at its start.
        decode: (path, h, done) => decodes.push({ path, h, version: files[path], done }),
    });
    const runStats = () => { for (const s of stats.splice(0)) s.done(files[s.path] ?? null); };
    const runDecode = (i = 0) => { const [d] = decodes.splice(i, 1); d.done(d.version ? `tex:${d.version}@${d.h}` : null); };
    // A strip of `n` cards for `path`; returns what each card shows last.
    const strip = (path, n = 2, h = 96) => {
        thumbs.beginStrip();
        const cards = Array.from({ length: n }, () => ({ shown: undefined }));
        for (const c of cards) thumbs.request(path, h, (t) => { c.shown = t; });
        return cards;
    };
    return { files, stats, decodes, thumbs, runStats, runDecode, strip };
}

{
    // First open decodes once for two cards; a second open with the file
    // unchanged decodes nothing.
    const t = harness();
    t.files['/w.png'] = 'v1';
    t.thumbs.beginOpen();
    const cards = t.strip('/w.png');
    t.runStats();
    check('one decode for two cards of one path', t.decodes.length === 1);
    t.runDecode();
    t.runStats(); // the check after the decode
    check('both cards get the texture', cards.every((c) => c.shown === 'tex:v1@96'));
    t.thumbs.beginOpen();
    const again = t.strip('/w.png');
    check('a reopen shows the cached texture at once', again.every((c) => c.shown === 'tex:v1@96'));
    t.runStats();
    check('an unchanged file is not decoded again', t.decodes.length === 0);
}

{
    // Reopen while the decode runs, after the file changed: the old decode's
    // result is dropped and the new version wins on every card.
    const t = harness();
    t.files['/w.png'] = 'v1';
    t.thumbs.beginOpen();
    t.strip('/w.png');
    t.runStats(); // decode of v1 starts
    t.files['/w.png'] = 'v2';
    t.thumbs.beginOpen();
    const cards = t.strip('/w.png');
    t.runStats(); // finds v2, starts a replacing decode
    check('a changed file starts a replacing decode', t.decodes.length === 2);
    t.runDecode(0); // the old v1 decode finishes late
    t.runStats();
    check('the old decode delivers nothing', cards.every((c) => c.shown === undefined));
    t.runDecode(0);
    t.runStats();
    check('the new version reaches every card', cards.every((c) => c.shown === 'tex:v2@96'));
}

{
    // Reopen while the replacing decode runs, then another change and reopen.
    const t = harness();
    t.files['/w.png'] = 'v1';
    t.thumbs.beginOpen();
    t.strip('/w.png');
    t.runStats();
    t.runDecode();
    t.runStats(); // v1 cached
    t.files['/w.png'] = 'v2';
    t.thumbs.beginOpen();
    t.strip('/w.png');
    t.runStats(); // v2 decode in flight
    t.thumbs.beginOpen();
    t.strip('/w.png');
    t.runStats(); // still v2: no second decode
    check('a reopen does not duplicate a decode of the same version', t.decodes.length === 1);
    t.files['/w.png'] = 'v3';
    t.thumbs.beginOpen();
    const cards = t.strip('/w.png');
    t.runStats(); // v3 replaces v2
    check('a further change replaces the in-flight decode', t.decodes.length === 2);
    t.runDecode(0); // v2 finishes
    t.runStats();
    check('cards keep the cached texture until the newest decode lands', cards.every((c) => c.shown === 'tex:v1@96'));
    t.runDecode(0);
    t.runStats();
    check('the newest version wins', cards.every((c) => c.shown === 'tex:v3@96'));
}

{
    // The file changes while its decode runs (same open): decoded again.
    const t = harness();
    t.files['/w.png'] = 'v1';
    t.thumbs.beginOpen();
    const cards = t.strip('/w.png');
    t.runStats();
    t.files['/w.png'] = 'v2';
    t.runDecode(); // read v1
    t.runStats(); // the check after the decode sees v2
    check('a change during the decode decodes again', t.decodes.length === 1 && cards.every((c) => c.shown === undefined));
    t.runDecode();
    t.runStats();
    check('and shows the new version', cards.every((c) => c.shown === 'tex:v2@96'));
}

{
    // The file changes during every decode attempt: the cards show the newest
    // texture there is, but it is not taken as current. A rebuilt strip in the
    // same open shows it without a new check; the next open decodes again.
    const t = harness();
    t.files['/w.png'] = 'v1';
    t.thumbs.beginOpen();
    const cards = t.strip('/w.png');
    t.runStats();
    for (const next of ['v2', 'v3', 'v4']) {
        t.files['/w.png'] = next;
        t.runDecode();
        t.runStats();
    }
    check('three attempts, then no fourth', t.decodes.length === 0 && t.stats.length === 0);
    check('the cards show the last decoded texture', cards.every((c) => c.shown === 'tex:v3@96'));
    check('the entry counts as the version it shows, not the newer file', t.thumbs.stampOf('/w.png', 96) === 'v3');
    const same = t.strip('/w.png');
    t.runStats();
    check('a rebuild in the same open shows it and decodes nothing',
        same.every((c) => c.shown === 'tex:v3@96') && t.decodes.length === 0);
    t.thumbs.beginOpen();
    const reopened = t.strip('/w.png');
    t.runStats();
    check('the next open decodes the newest version', t.decodes.length === 1 && t.decodes[0].version === 'v4');
    t.runDecode();
    t.runStats();
    check('and shows it', reopened.every((c) => c.shown === 'tex:v4@96'));
}

{
    // The file is deleted while its decode runs: flat cards, nothing cached.
    const t = harness();
    t.files['/w.png'] = 'v1';
    t.thumbs.beginOpen();
    const cards = t.strip('/w.png');
    t.runStats();
    t.files['/w.png'] = null;
    t.runDecode();
    t.runStats();
    check('a file deleted mid-decode gives flat cards', cards.every((c) => c.shown === null));
    // Deleted between opens while a stale texture is cached.
    const u = harness();
    u.files['/w.png'] = 'v1';
    u.thumbs.beginOpen();
    u.strip('/w.png');
    u.runStats(); u.runDecode(); u.runStats();
    u.files['/w.png'] = null;
    u.thumbs.beginOpen();
    const later = u.strip('/w.png');
    u.runStats();
    check('a file gone by the next open clears the cards', later.every((c) => c.shown === null));
}

{
    // Two card sizes for one path are separate entries and decodes.
    const t = harness();
    t.files['/w.png'] = 'v1';
    t.thumbs.beginOpen();
    t.thumbs.beginStrip();
    const small = { shown: undefined };
    const large = { shown: undefined };
    t.thumbs.request('/w.png', 64, (x) => { small.shown = x; });
    t.thumbs.request('/w.png', 96, (x) => { large.shown = x; });
    t.runStats();
    check('one decode per size', t.decodes.length === 2);
    t.runDecode(); t.runDecode();
    t.runStats();
    check('each size gets its own texture', small.shown === 'tex:v1@64' && large.shown === 'tex:v1@96');
}

{
    // A rebuilt strip while the decode runs: the new cards get the texture,
    // the removed ones are not called.
    const t = harness();
    t.files['/w.png'] = 'v1';
    t.thumbs.beginOpen();
    const old = t.strip('/w.png');
    t.runStats();
    const fresh = t.strip('/w.png');
    t.runDecode();
    t.runStats();
    check('removed cards are not called', old.every((c) => c.shown === undefined));
    check('the rebuilt strip gets the texture', fresh.every((c) => c.shown === 'tex:v1@96'));
}

{
    // A failed decode is retried on the next open; the cache stays bounded.
    const t = harness();
    t.thumbs.beginOpen();
    t.files['/bad.png'] = 'v1';
    t.thumbs.beginStrip();
    t.thumbs.request('/bad.png', 96, () => {});
    t.runStats();
    t.decodes.shift().done(null); // corrupt
    t.thumbs.beginOpen();
    t.thumbs.request('/bad.png', 96, () => {});
    t.runStats();
    check('a failed decode is tried again next open', t.decodes.length === 1);
    const b = createWallThumbs({ stat: (p, d) => d('v'), decode: (p, h, d) => d(`t${p}`), maxEntries: 3 });
    b.beginOpen();
    for (const p of ['/a', '/b', '/c', '/d', '/e']) b.request(p, 96, () => {});
    check('the cache is bounded', b.size() === 3);
}

{
    // Decodes run one at a time, in order; a run that throws lets the next start.
    const running = [];
    const got = [];
    const serial = oneAtATime((name, done) => {
        if (name === 'boom') throw new Error('test: decode throws');
        running.push({ name, done });
    });
    for (const n of ['a', 'boom', 'b']) serial(n, (r) => got.push(`${n}=${r}`));
    check('only the first decode starts', running.length === 1 && running[0].name === 'a');
    running.shift().done('A');
    check('a throwing decode ends with null and the next starts',
        got.join(',') === 'a=A,boom=null' && running.length === 1 && running[0].name === 'b');
    running[0].done('B');
    running[0].done('again');
    check('a second done call is ignored', got.join(',') === 'a=A,boom=null,b=B');
}

{
    // A decode that never finishes gives up its turn after the limit.
    const got = [];
    let hung = null;
    const serial = oneAtATime((name, done) => {
        if (name === 'hang') hung = done;
        else done(name.toUpperCase());
    }, 50);
    for (const n of ['hang', 'b']) serial(n, (r) => got.push(`${n}=${r}`));
    check('the next decode waits for a running one', got.length === 0);
    const loop = new GLib.MainLoop(null, false);
    GLib.timeout_add(GLib.PRIORITY_DEFAULT, 500, () => { loop.quit(); return GLib.SOURCE_REMOVE; });
    loop.run();
    check('a hung decode ends with null and the next runs', got.join(',') === 'hang=null,b=B');
    hung('late');
    check('a late result is dropped', got.length === 2);
}

if (failures) { print(`${failures} failure(s)`); System.exit(1); }
print('all wallthumbs checks passed');
