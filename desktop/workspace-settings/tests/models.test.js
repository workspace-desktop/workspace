// node desktop/workspace-settings/tests/models.test.js
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import * as M from '../lib/models.js';

const GB = 1e9;
const GIB = 2 ** 30;
const desktop = { ram: 64 * GIB, vram: 24 * GIB };
const laptop = { ram: 7.7 * GIB, vram: 0 };
const RLO = String.fromCharCode(0x202e);

// Text from a server: one line, no direction tricks, cut.
assert.equal(M.clean(`a${RLO}b\n\tc${String.fromCharCode(0, 7)}`), 'ab c');
assert.equal(M.clean('  a\u00A0\u00A0b  '), 'a b');
assert.equal(M.clean('plain ascii'), 'plain ascii');
assert.equal(M.clean('x'.repeat(500), 10), `${'x'.repeat(9)}…`);
assert.equal(M.clean('😀'.repeat(5), 5), '😀'.repeat(5));
assert.equal(M.clean({}), '');

// Only these two sources: Ollama would fetch from any host a name starts with.
for (const bad of ['', 'evil.com/a/b', 'evil.com/b', '../x', 'a/../b', 'hf.co/a', 'hf.co/a/b/c', '-x', 'a b', 'a;b', 'a\nb', 'a"b',
    '<b>x</b>', 'x:', 'x:a/b', 'http://hf.co/a/b', 'x'.repeat(129), null, 3])
    assert.equal(M.parseName(bad), null, `${bad}`);
assert.deepEqual(M.parseName('granite4.1:3b'), { name: 'granite4.1:3b', host: 'ollama', path: 'library/granite4.1', tag: '3b' });
assert.equal(M.parseName('huihui_ai/qwen3.5:27b').path, 'huihui_ai/qwen3.5');
assert.equal(M.parseName('hf.co/unsloth/Qwen-GGUF:UD-Q4_K_XL').path, 'unsloth/Qwen-GGUF');
for (const [typed, name] of [
    ['  ollama run granite4.1:3b ', 'granite4.1:3b'],
    ['https://ollama.com/library/granite4.1', 'granite4.1'],
    ['ollama.com/huihui_ai/qwen3.5', 'huihui_ai/qwen3.5'],
    ['https://huggingface.co/unsloth/Q-GGUF/blob/main/a.gguf?x=1', 'hf.co/unsloth/Q-GGUF'],
    ['ollama pull hf.co/unsloth/Q-GGUF:Q8_0', 'hf.co/unsloth/Q-GGUF:Q8_0']]) assert.equal(M.parseTyped(typed).name, name);
for (const typed of ['https://evil.com/a/b', 'x --insecure', 'glm:cloud', 'kimi:1t-cloud', 'hf.co/a']) assert.ok(M.parseTyped(typed).error, typed);

assert.ok(M.sameModel('gemma4', 'gemma4:latest') && !M.sameModel('gemma4', 'gemma4:e4b') && !M.sameModel('', ''));
assert.equal(M.title('hf.co/bartowski/Mellum-12B-GGUF:Q8_0'), 'Mellum-12B');
assert.equal(M.title('granite4.1:3b'), 'granite4.1:3b');
assert.deepEqual([0, 5e5, 731163903, 2.1 * GB, 601.4 * GB].map(M.bytes), ['0 MB', '1 MB', '731 MB', '2.1 GB', '601 GB']);
assert.deepEqual([5, 62, 1500, 7500, Infinity].map(M.duration),
    ['less than a minute', 'about a minute', 'about 25 minutes', 'about 2 h 5 min', '']);

// Fit: what graphics memory holds is fast, main memory is slow.
assert.equal(M.fit(17.4 * GB, desktop), 'fast');
assert.equal(M.fit(27.6 * GB, desktop), 'slow');
assert.equal(M.fit(90 * GB, desktop), 'big');
assert.equal(M.fit(1 * GB, laptop), 'slow');
assert.equal(M.fit(9 * GB, laptop), 'big');
assert.equal(M.fit(1 * GB, { ram: 0 }), '');
assert.equal(M.fit(2.1 * GB, { ram: 15 * GIB, vram: 512 * 2 ** 20 }), 'slow', 'a piece of main memory is no graphics card');

// Installed models.
assert.ok(M.validInstalled('localhost:5000/team/gemma4:e4b') && M.validInstalled('gemma4:e4b'));
assert.ok(!M.validInstalled('localhost:/gemma4') && !M.validInstalled('a:5000/b:5000/c') && !M.validInstalled('a:123456/b'));
const tag = (name, more = {}) => ({ name, size: 2 * GB, digest: name, capabilities: ['completion', 'tools'], details: {}, ...more });
assert.equal(M.parseTags('{'), null);
assert.equal(M.parseTags('{"data":[]}'), null);
const tags = M.parseTags(JSON.stringify({ models: [
    tag('b:1'), tag('a:2', { size: 9 * GB, modified_at: '2026-10-04T00:00:00Z' }), tag('c:1', { digest: 'b:1' }),
    tag('big:cloud', { size: 300 }), tag('far', { remote_host: 'https://ollama.com' }), tag('<b>bad</b>'), tag('../../x'), null, 7,
    tag('odd', { size: 'x', capabilities: 'all', details: 5, digest: {} }),
    tag('hf.co/u/M-GGUF:Q4_0'), tag('hf.co/u/M-GGUF:Q8_0'),
] }));
assert.deepEqual(tags.map((m) => m.name), ['b:1', 'a:2', 'c:1', 'big:cloud', 'far', 'odd', 'hf.co/u/M-GGUF:Q4_0', 'hf.co/u/M-GGUF:Q8_0']);
assert.deepEqual(tags.filter((m) => m.cloud).map((m) => m.name), ['big:cloud', 'far']);
assert.equal(tags[5].can, null);
assert.deepEqual(tags.slice(6).map((m) => m.title), ['M Q4_0', 'M Q8_0'], 'one title never stands for two models');
const sameTitle = ['alice', 'bob'].map((author) => tag(`hf.co/${author}/M-GGUF:Q4_0`));
const copies = M.parseTags(JSON.stringify({ models: sameTitle }));
assert.ok(copies[0].title.includes('alice') && copies[1].title.includes('bob'), 'same version by different authors');
for (const ambiguous of [[tag('m', { digest: 'x'.repeat(90) })], [tag('m', { digest: 'x\n' })], [tag('m'), tag('m')]])
    assert.equal(M.parseTags(JSON.stringify({ models: ambiguous }))[0].digest, '', 'do not delete by ambiguous content');
assert.equal(M.storeSize(tags), 15 * GB, 'a model with two names counts once, cloud models not at all');
assert.equal(M.twin(tags[0], tags).name, 'c:1');
assert.equal(M.twin(tags[1], tags), null);
assert.equal(M.arrange(tags)[0].name, 'a:2');
assert.equal(M.arrange(tags, { sort: 'largest' })[0].name, 'a:2');
assert.deepEqual(M.arrange(tags, { query: 'm-gguf q8' }).map((m) => m.name), ['hf.co/u/M-GGUF:Q8_0']);
assert.deepEqual(M.parseLoaded('{"models":[{"name":"b:1","size":5,"size_vram":4},{"name":"<x>"}]}').get('b:1'), { size: 5, vram: 4 });
assert.equal(M.parseLoaded('nope').size, 0);
assert.equal(M.canText(['tools', 'completion', 'vision', 'thinking']), 'Answers questions, uses tools, sees pictures, thinks first.');
assert.match(M.canText(['tools', 'embedding']), /Cannot chat/);
assert.match(M.canText(['decision']), /Cannot chat/);
assert.equal(M.canText(null), '');
assert.equal(M.licenseLine('{"license":"\\n   Apache License\\n  Version"}'), 'Apache License');
assert.equal(M.licenseLine('{}'), '');

// Hugging Face.
assert.ok(M.searchPath('a&limit=9#/../').includes('search=a%26limit%3D9%23%2F..%2F&'));
const search = M.parseSearch(JSON.stringify([
    { id: 'unsloth/Qwen-GGUF', downloads: 5, gated: false, tags: ['license:apache-2.0'], pipeline_tag: 'image-text-to-text' },
    { id: 'meta/Locked', gated: 'manual', tags: [{}] }, { id: '../../etc' }, { id: 'a/<img src=x>' }, { id: 'a/b/c' }, {}, null,
    { id: `a/${'x'.repeat(200)}` }, { id: 'a/Flux', pipeline_tag: 'text-to-image' },
    { id: 'a/Evil', downloads: -5, tags: [`license:${RLO}<b>free</b>\n${'y'.repeat(900)}`] },
]));
assert.deepEqual(search.map((r) => r.repo), ['unsloth/Qwen-GGUF', 'meta/Locked', 'a/Evil']);
assert.ok(search[0].vision && !search[0].gated && search[1].gated);
assert.ok(search[2].license.length <= 40 && !search[2].license.includes(RLO) && search[2].downloads === 0);
assert.equal(M.parseSearch('{"error":"x"}'), null);

const files = (list) => JSON.stringify({ id: 'u/M-GGUF', gated: false, cardData: { license: 'mit' },
    siblings: list.map(([rfilename, size]) => ({ rfilename, size })) });
const repo = M.parseRepo(files([['README.md', 9], ['M-Q4_K_M.gguf', 5 * GB], ['M-Q8_0.gguf', 9 * GB], ['M-BF16.gguf', 17 * GB],
    ['M-UD-Q2_K_XL.gguf', 3 * GB], ['mmproj-F16.gguf', 1 * GB], ['mmproj-BF16.gguf', 2 * GB], ['imatrix.gguf', 1], ['M.Q3_K_S.gguf', 4 * GB],
    ['Q5_K_M/M-Q5_K_M-00001-of-00002.gguf', 4 * GB], ['Q5_K_M/M-Q5_K_M-00002-of-00002.gguf', 2 * GB],
    ['x.gguf', 'big'], ['evil;rm-Q6_K.gguf', -4]]));
assert.deepEqual(repo.versions.map((v) => [v.quant, v.size / GB]),
    [['UD-Q2_K_XL', 4], ['Q3_K_S', 5], ['Q4_K_M', 6], ['Q5_K_M', 7], ['Q8_0', 10], ['BF16', 18]], 'parts add up, the picture file counts');
assert.equal(repo.versions[2].name, 'hf.co/u/M-GGUF:Q4_K_M');
assert.equal(M.pickVersion(repo.versions, desktop).quant, 'Q4_K_M');
assert.equal(M.pickVersion(repo.versions, { ram: 8 * GIB, vram: 6.2 * GIB }).quant, 'Q3_K_S', 'steps down until it is fast');
assert.equal(M.pickVersion(M.parseRepo(files([['a-Q4_K_M.gguf', GB], ['a-Q8_0.gguf', 2 * GB]])).versions, desktop).quant, 'Q8_0', 'small: exact');
assert.equal(M.pickVersion(M.parseRepo(files([['plain.gguf', GB]])).versions, desktop).name, 'hf.co/u/M-GGUF');
assert.equal(M.pickVersion([], desktop), null);
const uncommon = M.parseRepo(files([['a-Q8_0.gguf', 6 * GB], ['a-Q6_K.gguf', 2 * GB]])).versions;
assert.equal(M.pickVersion(uncommon, laptop).quant, 'Q6_K', 'prefer a fitting version over an oversized favourite');
assert.equal(M.parseRepo('[]'), null);
assert.ok(M.parseRepo(files(Array.from({ length: 9000 }, (_, i) => [`a${i}-Q4_K_M.gguf`, 1]))).versions.length === 1);

assert.deepEqual(M.manifestPath(M.parseName('granite4.1')), ['ollama', '/v2/library/granite4.1/manifests/latest']);
assert.deepEqual(M.manifestPath(M.parseName('hf.co/u/M-GGUF:Q8_0')), ['huggingface', '/v2/u/M-GGUF/manifests/Q8_0']);
assert.deepEqual(M.parseManifest('{"layers":[{"size":5},{"size":"x"},{"size":7}]}'), { size: 12, cloud: false });
assert.ok(M.parseManifest('{"layers":[]}').cloud);
assert.equal(M.parseManifest('{"errors":[]}'), null);

// The pull stream.
const pull = M.newPull(100);
const feed = (o) => M.pullLine(pull, JSON.stringify(o));
assert.ok(feed({ status: 'pulling manifest' }) && pull.phase === 'start');
feed({ status: 'pulling a', digest: 'a', total: 80, completed: 30 });
assert.deepEqual([pull.done, pull.total, pull.had, pull.phase], [30, 100, 30, 'files'], 'what was here before is not speed');
feed({ status: 'pulling a', digest: 'a', total: 80, completed: 999 });
feed({ status: 'pulling b', digest: 'b', total: 40 });
assert.deepEqual([pull.done, pull.total], [80, 120]);
assert.ok(!M.pullLine(pull, 'garbage') && !M.pullLine(pull, '[1]') && feed({ status: 5, total: 'x' }));
feed({ status: 'verifying sha256 digest' });
assert.equal(pull.phase, 'check');
feed({ status: 'success' });
assert.ok(pull.success);
feed({ error: `<b>${'z'.repeat(5000)}` });
assert.ok(pull.error.length <= 300);
for (let i = 0; i < 5000; i++) feed({ status: 'p', digest: `d${i}`, total: 1 });
assert.ok(pull.files.size <= 500);
for (const [error, want] of [['write /x: no space left on device', /disk is full/], ['pull model manifest: 412: requires a newer version', /newer version/],
    ['Access to model x is restricted', /account/], ['pull model manifest: file does not exist', /not found/],
    ['dial tcp: lookup registry.ollama.ai: no such host', /network/], ['digest mismatch', /damaged/], ['?', /could not download/]])
    assert.match(M.pullError(error), want);

// The shipped list of tested models.
const catalog = readFileSync(new URL('../../config/local-models.json', import.meta.url), 'utf8');
const tested = M.parseTested(catalog);
assert.match(M.voiceScores(catalog).get('qwen3.5:4b'), /36 of 40/);
assert.equal(M.voiceScores(catalog).has('ministral-3:3b'), false, 'picture tests do not count as Voice tests');
assert.equal(M.voiceScores('{"voiceTests":{"commands":3,"correct":{"model":4}}}').size, 0);
assert.ok(tested.length >= 3);
assert.equal(tested[0].name, 'granite4.1:8b', 'the first recommendation is Granite 4.1 8B');
const offered = (machine) => M.recommend(tested, machine).map((m) => m.title);
assert.deepEqual(offered(desktop), ['Granite 4.1 8B', 'Ministral 3 8B'], 'no small model where better ones run fast');
assert.deepEqual(offered({ ram: 32 * GB, vram: 0 }), ['Granite 4.1 3B', 'Ministral 3 3B', 'Granite 4.1 8B'],
    'without a graphics card the small ones come first');
assert.equal(offered({ ram: 32 * GB, vram: 5 * GB })[0], 'Granite 4.1 3B', 'the only one that runs fast comes first');
assert.ok(M.recommend(tested, laptop).every((m) => M.fit(m.size, laptop) !== 'big'));
assert.ok(M.recommend(tested, laptop).length > 0, 'something for the smallest computer');
assert.deepEqual(M.parseTested('{"models":[{"name":"evil.com/a/b","title":"x","good":"y","bytes":5}]}'), []);
console.log('all passed');
