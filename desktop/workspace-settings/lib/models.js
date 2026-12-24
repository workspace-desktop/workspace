// Names, sizes and parsing for the Local models page. Pure (no gi imports).
// Everything parsed here comes from a server, so every field is checked and cut
// to a length, and a name has to match before it reaches a request.

const GB = 1e9;
const GIB = 2 ** 30;
/** Free disk space to leave alone, so a model never fills the disk. */
export const DISK_RESERVE = 2 * GB;
const MAX_SIZE = 1e14;

const object = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
const list = (v) => (Array.isArray(v) ? v : []);
const size = (v) => (Number.isFinite(v) && v > 0 && v < MAX_SIZE ? v : 0);
const json = (text) => { try { return JSON.parse(text); } catch { return null; } };

const DIRTY = /[\u0000-\u001F\u007F-\u009F\u2028\u2029\u061C\u200B-\u200F\u202A-\u202E\u2066-\u2069\uFEFF]|[^\S ]|  |^ | $/;

/** Server text for a label: one line, no control or direction characters, cut. */
export function clean(value, max = 80) {
    if (typeof value !== 'string') return '';
    let text = value.length > max * 8 ? value.slice(0, max * 8) : value;
    if (DIRTY.test(text)) {
        text = text
            .replace(/[\u0000-\u001F\u007F-\u009F\u2028\u2029\s]+/g, ' ')
            .replace(/[\u061C\u200B-\u200F\u202A-\u202E\u2066-\u2069\uFEFF]/g, '')
            .trim();
    }
    if (text.length <= max) return text;
    const chars = Array.from(text);
    return chars.length > max ? `${chars.slice(0, max - 1).join('')}…` : text;
}

// --- names ------------------------------------------------------------------

const PART = '[a-zA-Z0-9][a-zA-Z0-9._-]{0,95}';
// The same characters and length as `voice.model` and `agent.localModel`.
const NAME = new RegExp(`^(?:(hf\\.co|huggingface\\.co)/(${PART})/(${PART})|(?:([a-zA-Z0-9][a-zA-Z0-9_-]{0,63})/)?(${PART}))(?::(${PART}))?$`);
// The host in front may have a port.
const ANY = new RegExp(`^(?:${PART}:\\d{1,5}/)?${PART}(?:/${PART}){0,3}(?::${PART})?$`);

const isCloudName = (name) => /[:-]cloud$/.test(name);

/** A name Ollama may report for an installed model, from any source. */
export const validInstalled = (name) => typeof name === 'string' && name.length <= 128 && ANY.test(name);

/**
 * A name to download, as { name, host, path, tag }, or null. Ollama would fetch
 * from whatever host a name starts with, so only these two sources pass.
 */
export function parseName(name) {
    const m = typeof name === 'string' && name.length <= 128 ? NAME.exec(name) : null;
    if (!m) return null;
    const [, hf, user, repo, owner, model, tag = ''] = m;
    return hf ? { name, host: 'huggingface', path: `${user}/${repo}`, tag }
        : { name, host: 'ollama', path: `${owner ?? 'library'}/${model}`, tag };
}

/** What somebody typed or pasted: a name, a link or a whole ollama command. */
export function parseTyped(text) {
    let s = `${text}`.trim().replace(/^ollama\s+(?:run|pull)\s+/, '').replace(/^https:\/\//, '').replace(/[?#].*$/, '')
        .replace(/\/+$/, '');
    s = s.replace(/^(?:www\.)?ollama\.com\/(?:library\/)?/, '');
    if (/^(?:hf|huggingface)\.co\//.test(s)) {
        // A copied link can end in /tree/main or /blob/main/<file>.
        s = `hf.co/${s.split('/').slice(1, 3).join('/')}`;
    }
    const parsed = parseName(s);
    if (parsed && isCloudName(s)) return { error: 'This model runs on ollama.com, not on this computer.' };
    return parsed ?? { error: 'That is not a model name. Copy it from ollama.com or huggingface.co.' };
}

/** "gemma4" and "gemma4:latest" are the same model. */
export const sameModel = (a, b) => {
    const full = (n) => (/:[^/]*$/.test(n) ? n : `${n}:latest`);
    return !!a && !!b && full(a) === full(b);
};

/** A shorter title: Hugging Face names lose their host, author and ending. */
export function title(name) {
    const m = /^(?:hf\.co|huggingface\.co)\/[^/]+\/([^:]+)/.exec(name);
    return m ? m[1].replace(/[-_.]gguf$/i, '') : name.replace(/:latest$/, '');
}

// --- numbers as text --------------------------------------------------------

export function bytes(n) {
    if (n >= 99.95 * GB) return `${Math.round(n / GB)} GB`;
    if (n >= GB) return `${(n / GB).toFixed(1)} GB`;
    return `${Math.max(n > 0 ? 1 : 0, Math.round(n / 1e6))} MB`;
}

/** Memory is sold in powers of two: 24 GB of it is 24 x 2^30 bytes. */
export const memory = (n) => `${Math.round(n / GIB)} GB`;

export function duration(seconds) {
    if (!Number.isFinite(seconds) || seconds > 359999) return '';
    if (seconds < 60) return 'less than a minute';
    const minutes = Math.round(seconds / 60);
    if (minutes < 60) return minutes === 1 ? 'about a minute' : `about ${minutes} minutes`;
    const h = Math.floor(minutes / 60);
    return `about ${h} h ${minutes % 60} min`;
}

export function count(n) {
    if (n >= 1e6) return `${(n / 1e6).toFixed(1)} million`;
    return n >= 1000 ? `${Math.round(n / 1000)},000` : `${n}`;
}

// --- does it fit ------------------------------------------------------------

// The file, plus room for the conversation and the graphics driver.
export const needs = (n) => n * 1.1 + GB;
// The desktop and its apps keep the rest.
const spareRam = (ram) => Math.max(0, ram * 0.7 - 1.5 * GB);
// Less than this is a piece of the main memory lent to the graphics chip.
const usableVram = (vram) => (vram >= 3 * GB ? vram : 0);

/** 'fast' in graphics memory, 'slow' with main memory, 'big', or '' when unknown. */
export function fit(n, { ram = 0, vram = 0 } = {}) {
    if (!size(n) || !ram) return '';
    if (needs(n) <= usableVram(vram)) return 'fast';
    return needs(n) <= usableVram(vram) + spareRam(ram) ? 'slow' : 'big';
}

export function fitText(n, machine) {
    const how = fit(n, machine);
    if (how === 'fast') return 'Fits your graphics memory.';
    if (how === 'big') return 'Too big for this computer.';
    if (!how) return '';
    return usableVram(machine.vram) ? 'Slow here: it needs more than your graphics memory.'
        : 'Runs on the processor, so answers take longer.';
}

/** The largest model file that fits, in whole GB, for "this computer". */
export function largest(machine, how) {
    const room = usableVram(machine.vram) + (how === 'fast' ? 0 : spareRam(machine.ram));
    return Math.max(0, Math.floor((room - GB) / 1.1 / GB));
}

// --- installed models -------------------------------------------------------

/** /api/tags, or null when the answer is not one. */
export function parseTags(text) {
    const doc = json(text);
    if (!object(doc) || !Array.isArray(doc.models)) return null;
    const models = new Map();
    for (const m of doc.models.slice(0, 2000)) {
        const name = m?.name ?? m?.model;
        if (!validInstalled(name)) continue;
        const d = object(m.details) ? m.details : {};
        models.set(name, {
            name,
            title: title(name),
            size: size(m.size),
            // Never compare shortened or cleaned content identifiers for deletion.
            digest: !models.has(name) && typeof m.digest === 'string' && m.digest.length <= 80 && !DIRTY.test(m.digest)
                ? m.digest : '',
            modified: Date.parse(m.modified_at) || 0,
            cloud: !!(m.remote_host || m.remote_model || isCloudName(name)),
            can: Array.isArray(m.capabilities) ? m.capabilities.filter((c) => typeof c === 'string').slice(0, 20) : null,
            parameters: clean(d.parameter_size, 16),
            quant: clean(d.quantization_level, 24),
            context: size(d.context_length),
        });
    }
    // Add the version to repeated titles. If authors share it too, use full names.
    const titles = new Map();
    for (const m of models.values()) titles.set(m.title, (titles.get(m.title) ?? 0) + 1);
    if (titles.size < models.size) {
        const versions = new Map();
        for (const m of models.values()) {
            if (titles.get(m.title) < 2) continue;
            const tag = m.name.split(':')[1];
            const label = tag ? `${m.title} ${tag}` : m.name;
            const other = versions.get(label);
            if (other) other.title = other.name;
            m.title = other ? m.name : label;
            versions.set(label, m);
        }
    }
    return [...models.values()];
}

/** /api/ps as Map(name -> { size, vram }). */
export function parseLoaded(text) {
    const out = new Map();
    for (const m of list(json(text)?.models).slice(0, 200)) {
        const name = m?.name ?? m?.model;
        if (validInstalled(name)) out.set(name, { size: size(m.size), vram: size(m.size_vram) });
    }
    return out;
}

/** The first line with words in a license text: "Apache License". */
export function licenseLine(text) {
    const license = json(text)?.license;
    const first = typeof license === 'string' ? license.slice(0, 4000).split('\n').find((l) => /\w{3}/.test(l)) : '';
    return clean(first ?? '', 80);
}

/** Disk space of all models. Two names for one model count once. */
export function storeSize(models) {
    const seen = new Set();
    let sum = 0;
    for (const m of models) {
        const id = m.digest || m.name;
        if (m.cloud || seen.has(id)) continue;
        seen.add(id);
        sum += m.size;
    }
    return sum;
}

/** Another name for the same files, or null. Deleting one then frees nothing. */
export const twin = (model, models) =>
    (model.digest ? models.find((m) => m !== model && m.digest === model.digest) ?? null : null);

export function canText(can) {
    if (!can) return '';
    if (can.includes('completion')) {
        const parts = ['answers questions'];
        if (can.includes('tools')) parts.push('uses tools');
        if (can.includes('vision')) parts.push('sees pictures');
        if (can.includes('audio')) parts.push('hears sound');
        if (can.includes('thinking')) parts.push('thinks first');
        const text = parts.join(', ');
        return `${text[0].toUpperCase()}${text.slice(1)}.`;
    }
    if (can.includes('embedding')) return 'Helps apps search text. Cannot chat.';
    return 'Made for one task inside an app. Cannot chat.';
}

export const SORTS = {
    newest: (a, b) => b.modified - a.modified,
    largest: (a, b) => b.size - a.size,
    name: (a, b) => a.title.toLowerCase().localeCompare(b.title.toLowerCase()),
};

/** `models` that match `query` and `pass`, in order. */
export function arrange(models, { query = '', pass = null, sort = 'newest' } = {}) {
    const words = query.toLowerCase().split(/\s+/).filter(Boolean);
    return models.filter((m) => {
        const hay = m.name.toLowerCase();
        return words.every((w) => hay.includes(w)) && (!pass || pass(m));
    }).sort((a, b) => SORTS[sort](a, b) || (a.name < b.name ? -1 : 1));
}

// --- Hugging Face -----------------------------------------------------------

const REPO = new RegExp(`^${PART}/${PART}$`);
// Files these make are pictures, sound or video. Ollama cannot run them.
const NOT_TEXT = /^(?:text|image|video|audio)[a-z-]*-to-(?:image|video|audio|speech|3d)$|^automatic-speech|^text-to-speech/;

export const searchPath = (query) => {
    const q = encodeURIComponent(clean(query, 64).replace(/…$/, ''));
    const want = ['downloads', 'gated', 'tags', 'pipeline_tag'].map((k) => `&expand[]=${k}`).join('');
    return `/api/models?filter=gguf&apps=ollama&search=${q}&sort=downloads&limit=20${want}`;
};

const licenseOf = (tags) => clean(list(tags).find((t) => typeof t === 'string' && t.startsWith('license:'))?.slice(8), 40);
export function licenseText(id) {
    if (id === 'apache-2.0') return 'Open license (Apache 2.0).';
    if (id === 'mit') return 'Open license (MIT).';
    if (!id || id === 'other' || id === 'unknown') return 'Read its license on huggingface.co first.';
    return `License: ${id}.`;
}

/** A search answer, or null when it is not one. */
export function parseSearch(text) {
    const doc = json(text);
    if (!Array.isArray(doc)) return null;
    return doc.slice(0, 40).filter((m) => typeof m?.id === 'string' && REPO.test(m.id)
        && `hf.co/${m.id}`.length <= 110 && !NOT_TEXT.test(`${m.pipeline_tag ?? ''}`)).slice(0, 20).map((m) => ({
        repo: m.id,
        title: title(`hf.co/${m.id}`),
        author: m.id.split('/')[0],
        downloads: size(m.downloads),
        gated: m.gated !== undefined && m.gated !== false,
        vision: m.pipeline_tag === 'image-text-to-text',
        license: licenseOf(m.tags),
    }));
}

// Q4_K_M, IQ3_XXS, UD-Q4_K_XL, BF16: the part of a file name Ollama takes as tag.
const QUANT = /(?:^|[-_.\/])((?:UD-)?(?:I?Q\d(?:_[A-Z0-9]+)*|BF16|F16|F32))(?:-\d{5}-of-\d{5})?\.gguf$/i;

/** How exact a version is, 1 to 32: the bits it keeps of each number. */
export const bits = (quant) => Number(/(?:I?Q|BF|F)(\d+)/i.exec(quant)?.[1] ?? 0);

/** /api/models/<repo>?blobs=true as { gated, license, versions }, or null. */
export function parseRepo(text) {
    const doc = json(text);
    if (!object(doc) || typeof doc.id !== 'string' || !REPO.test(doc.id)) return null;
    const versions = new Map();
    const unnamed = [];
    let eyes = 0; // the separate file that lets a model see pictures
    for (const f of list(doc.siblings).slice(0, 5000)) {
        const file = typeof f?.rfilename === 'string' && f.rfilename.length < 300 ? f.rfilename : '';
        const n = size(f?.size);
        if (!/\.gguf$/i.test(file) || !n) continue;
        if (/mmproj/i.test(file)) {
            eyes = eyes ? Math.min(eyes, n) : n;
            continue;
        }
        if (/(?:^|[-_.\/])(?:imatrix|mtp|draft)[-_.]/i.test(file)) continue;
        const quant = QUANT.exec(file)?.[1].toUpperCase();
        // A large version comes in numbered parts. Other repeats are another model.
        const part = /-\d{5}-of-\d{5}\.gguf$/i.test(file);
        if (quant && (part || !versions.has(quant))) versions.set(quant, (versions.get(quant) ?? 0) + n);
        else if (!quant) unnamed.push(n);
    }
    // One file without a size in its name: Ollama takes it as the default.
    if (!versions.size && unnamed.length === 1) versions.set('', unnamed[0]);
    return {
        repo: doc.id,
        gated: !!doc.private || (doc.gated !== undefined && doc.gated !== false),
        license: clean(doc.cardData?.license, 40) || licenseOf(doc.tags),
        vision: eyes > 0,
        versions: [...versions].map(([quant, n]) => ({
            quant, size: n + eyes, name: `hf.co/${doc.id}${quant ? `:${quant}` : ''}`,
        })).filter((v) => parseName(v.name)).sort((a, b) => a.size - b.size).slice(0, 60),
    };
}

/**
 * The version to offer. Q4_K_M keeps nearly all of a model's quality at about a
 * quarter of its size, so it comes first. A small model takes the more exact
 * Q8_0, and a model that does not fit steps down to 3 or 2 bits.
 */
export function pickVersion(versions, machine) {
    if (!versions.length) return null;
    const named = (q) => versions.find((v) => v.quant === q);
    const fits = (v, how) => v && how.includes(fit(v.size, machine));
    const exact = named('Q8_0');
    if (exact && exact.size <= 4 * GB && fits(exact, ['fast', ''])) return exact;
    const usual = ['Q4_K_M', 'UD-Q4_K_M', 'UD-Q4_K_XL', 'Q4_K_S', 'Q4_0', 'Q5_K_M', 'Q8_0'].map(named).filter(Boolean);
    const smaller = versions.filter((v) => bits(v.quant) && bits(v.quant) < 5).sort((a, b) => b.size - a.size);
    for (const how of [['fast', ''], ['slow']]) {
        const found = [...usual, ...smaller, ...versions].find((v) => fits(v, how));
        if (found) return found;
    }
    return usual[0] ?? versions[0];
}

export function versionText(quant) {
    const n = bits(quant);
    if (!n) return '';
    if (n >= 16) return 'Full quality. Rarely worth the size.';
    if (n >= 7) return 'Closest to full quality.';
    if (n >= 5) return 'A little more exact than the usual one.';
    if (n === 4) return 'Good balance of size and quality.';
    return 'Smaller, but makes more mistakes.';
}

// --- sizes before a download ------------------------------------------------

/** Where a source describes a model, as [host key, path]. Both speak the same format. */
export function manifestPath(parsed) {
    return [parsed.host, `/v2/${parsed.path}/manifests/${parsed.tag || 'latest'}`];
}

/** A manifest as { size, cloud }, or null. A model without files runs elsewhere. */
export function parseManifest(text) {
    const doc = json(text);
    if (!object(doc) || !Array.isArray(doc.layers)) return null;
    const sum = doc.layers.slice(0, 2000).reduce((n, l) => n + size(l?.size), 0);
    return { size: sum, cloud: !doc.layers.length };
}

// --- the pull stream --------------------------------------------------------

export const newPull = (total = 0) => ({
    files: new Map(), expected: total, total, done: 0, filesTotal: 0, had: 0,
    phase: 'start', error: '', success: false, _rawDigest: '', _cleanDigest: '',
});

/** Take one line of /api/pull into `state`. False when the line is not one. */
export function pullLine(state, line) {
    const m = json(line);
    if (!object(m)) return false;
    state.success = false;
    if (typeof m.error === 'string') {
        state.error = clean(m.error, 300) || 'unknown';
        return true;
    }
    if (typeof m.status === 'string' && !m.status.startsWith('pulling ')) {
        const status = clean(m.status, 100);
        if (m.status === 'success' && !('error' in m)) state.success = true;
        else if (/^verifying/.test(status)) state.phase = 'check';
        else if (/^(writing|removing)/.test(status)) state.phase = 'finish';
    }
    const fTotal = size(m.total);
    if (fTotal && typeof m.digest === 'string' && m.digest) {
        let digest;
        if (m.digest === state._rawDigest) digest = state._cleanDigest;
        else {
            digest = clean(m.digest, 80);
            state._rawDigest = m.digest;
            state._cleanDigest = digest;
        }
        if (digest) {
            const entry = state.files.get(digest);
            if (entry || state.files.size < 500) {
                state.phase = 'files';
                const fDone = Math.min(size(m.completed), fTotal);
                if (entry) {
                    state.filesTotal += fTotal - entry.total;
                    state.done += fDone - entry.done;
                    entry.total = fTotal;
                    entry.done = fDone;
                } else {
                    // What the first line of a file reports was here before this download.
                    state.had += fDone;
                    state.files.set(digest, { total: fTotal, done: fDone });
                    state.filesTotal += fTotal;
                    state.done += fDone;
                }
                state.total = Math.max(state.filesTotal, state.expected);
            }
        }
    }
    return true;
}

/** Ollama's error in plain words. */
export function pullError(error) {
    const e = error.toLowerCase();
    if (/no space left|not enough.*(?:disk|space)/.test(e)) return 'The disk is full. Delete a model, then continue.';
    if (/newer version|requires.*update|\b412\b/.test(e)) return 'This model needs a newer version of Ollama. Update Ollama, then continue.';
    if (/restricted|gated|unauthori[sz]ed|access to model|\b40[13]\b|username or password/.test(e))
        return 'The source did not allow this download. The model may need an account.';
    if (/not a valid quantization|does not exist|not found|manifest unknown|\b404\b/.test(e))
        return 'This model was not found. Check the name.';
    if (/dial tcp|lookup|no such host|timeout|timed out|connection|network|max retries|eof/.test(e))
        return 'The connection was lost. Check the network, then continue.';
    if (/digest mismatch/.test(e)) return 'The download was damaged. Continue to fetch it again.';
    return 'Ollama could not download this model.';
}

// --- our tested models ------------------------------------------------------

// The replay covers some installed models outside the download shortlist.
export function voiceScores(text) {
    const { commands, correct } = json(text)?.voiceTests ?? {};
    const scores = new Map();
    if (Number.isSafeInteger(commands) && commands > 0 && object(correct)) {
        for (const [name, n] of Object.entries(correct)) {
            if (Number.isInteger(n) && n >= 0 && n <= commands)
                scores.set(name, `Got ${n} of ${commands} commands right in our test.`);
        }
    }
    return scores;
}

/** config/local-models.json: the models Workspace tested, best first. */
export function parseTested(text) {
    return list(json(text)?.models).filter((m) => object(m) && parseName(m.name) && size(m.bytes)
        && typeof m.title === 'string' && typeof m.good === 'string').map((m) => ({
        name: m.name, title: clean(m.title, 60), good: clean(m.good, 60), tested: clean(m.tested, 160), size: m.bytes,
        small: m.small === true,
    }));
}

/**
 * The tested models to show here: what runs fast first, never one that cannot
 * run. A small model makes more mistakes, so it only shows where no better one
 * runs fast.
 */
export function recommend(tested, machine, max = 3) {
    const usable = tested.filter((m) => fit(m.size, machine) !== 'big');
    const fast = usable.filter((m) => fit(m.size, machine) !== 'slow');
    const better = fast.filter((m) => !m.small);
    const slow = usable.filter((m) => !fast.includes(m)).sort((a, b) => b.small - a.small);
    return (better.length ? better : [...fast, ...slow]).slice(0, max);
}
