// widget.json: what it may hold, and what its permissions mean in plain words.
// Pure: node and gjs both load this file.
import { lineOf, parseWithLines } from './json-lines.js';
import { splitHost, splitUrl } from './rules.js';

export const ID = /^[a-z0-9](?:[a-z0-9-]{0,46}[a-z0-9])?$/;
export const GRID_MAX = [12, 12];
const KEY = /^[a-z][a-zA-Z0-9]{0,31}$/;
const SETTING_TYPES = ['text', 'number', 'switch', 'choice', 'url', 'file', 'folder', 'links'];
const SYSTEM = ['battery', 'load', 'memory', 'media'];
// A hint for agents, not a safety measure: these hide the program that really runs,
// and many other programs can run any code too. The question shows the whole command.
const NOT_COMMANDS = ['sh', 'bash', 'dash', 'zsh', 'fish', 'ksh', 'csh', 'tcsh', 'busybox', 'env', 'sudo', 'doas',
    'pkexec', 'su', 'eval', 'exec', 'xargs', 'nohup', 'setsid', 'systemd-run', 'flatpak-spawn'];

const isObject = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
// Control and format characters can make a text look like more lines or turn it around.
export const HIDDEN = /[\x00-\x1f\x7f-\x9f\u2028\u2029\p{Cf}]/u;
// Every space but the plain one, and the letters that draw nothing. A run of them
// wraps into empty lines and pushes the rest of the question out of sight.
export const BLANK = /[\u00a0\u1680\u2000-\u200a\u202f\u205f\u3000\u2800\u3164\u115f\u1160\uffa0\u034f\u17b4\u17b5\u180e]/u;
/** Text that shows all it holds: nothing hidden or blank, also once normalised. */
export const plain = (v) => !HIDDEN.test(v) && !BLANK.test(v) && !HIDDEN.test(v.normalize('NFKC')) && !BLANK.test(v.normalize('NFKC'));
const isText = (v, max) => typeof v === 'string' && v.trim() !== '' && v.length <= max && plain(v);

/**
 * Read the text of widget.json. Returns `{ manifest, problems }`. Each problem is
 * `{ line, message }`. `manifest` is null when anything is wrong.
 */
export function readManifest(text) {
    try {
        return readChecked(text);
    } catch (e) {
        // One broken file must never stop the program that shows all widgets.
        return { manifest: null, problems: [{ line: 1, message: 'widget.json has a value of the wrong kind' }] };
    }
}

function readChecked(text) {
    let parsed;
    try {
        if (text.length > 65536) throw Object.assign(new Error('The file is larger than 64 KB'), { line: 1 });
        parsed = parseWithLines(text);
    } catch (e) {
        return { manifest: null, problems: [{ line: e.line ?? 1, message: e.message }] };
    }
    const { value: raw, lines } = parsed;
    const problems = [];
    const bad = (path, message) => problems.push({ line: lineOf(lines, path), message });
    if (!isObject(raw)) {
        bad('', 'widget.json must be an object in braces');
        return { manifest: null, problems };
    }
    const known = (obj, path, names) => {
        for (const k of Object.keys(obj)) {
            if (!names.includes(k)) bad(path ? `${path}.${k}` : k, `"${k}" is not known here. Use one of: ${names.join(', ')}`);
        }
    };
    known(raw, '', ['$schema', 'name', 'description', 'icon', 'size', 'refreshMinutes', 'settings', 'permissions']);

    if (!isText(raw.name, 40)) bad('name', '"name" must be a text of at most 40 characters');
    if (!isText(raw.description, 160)) bad('description', '"description" must be one sentence of at most 160 characters');
    if (raw.icon !== undefined && !(isText(raw.icon, 80) && /^[\w.-]+$/.test(raw.icon))) {
        bad('icon', '"icon" must be an icon name such as "weather-clear-symbolic"');
    }
    if (raw.refreshMinutes !== undefined && !(Number.isFinite(raw.refreshMinutes) && raw.refreshMinutes >= 1 && raw.refreshMinutes <= 10080)) {
        bad('refreshMinutes', '"refreshMinutes" must be a number from 1 to 10080. Leave it out when nothing has to refresh');
    }

    const size = { default: [3, 2], min: [2, 1], max: [8, 8] };
    if (raw.size !== undefined) {
        if (!isObject(raw.size)) bad('size', '"size" must look like { "default": [3, 2], "min": [2, 2], "max": [6, 4] }');
        else {
            known(raw.size, 'size', ['default', 'min', 'max']);
            for (const k of ['default', 'min', 'max']) {
                const v = raw.size[k];
                if (v === undefined) continue;
                if (Array.isArray(v) && v.length === 2 && v.every((n, i) => Number.isInteger(n) && n >= 1 && n <= GRID_MAX[i])) size[k] = v;
                else bad(`size.${k}`, `"${k}" must be two whole numbers, columns and rows, from 1 to ${GRID_MAX[0]}`);
            }
        }
        for (const i of [0, 1]) {
            if (raw.size?.min === undefined) size.min = size.min.map((n, j) => (j === i ? Math.min(n, size.default[j]) : n));
            if (raw.size?.max === undefined) size.max = size.max.map((n, j) => (j === i ? Math.max(n, size.default[j]) : n));
            if (size.min[i] > size.default[i] || size.default[i] > size.max[i]) {
                bad('size', '"default" must lie between "min" and "max"');
                break;
            }
        }
    }

    const settings = [];
    const seen = new Set();
    if (raw.settings !== undefined && !Array.isArray(raw.settings)) bad('settings', '"settings" must be a list');
    (Array.isArray(raw.settings) ? raw.settings : []).slice(0, 20).forEach((s, i) => {
        const at = `settings[${i}]`;
        if (!isObject(s)) { bad(at, 'A setting must be an object'); return; }
        known(s, at, ['key', 'type', 'label', 'help', 'default', 'choices', 'min', 'max']);
        if (typeof s.key !== 'string' || !KEY.test(s.key)) bad(`${at}.key`, '"key" must be a short name in letters and digits that starts with a small letter');
        else if (seen.has(s.key)) bad(`${at}.key`, `The setting "${s.key}" is there twice`);
        seen.add(s.key);
        if (!isText(s.label, 60)) bad(`${at}.label`, '"label" must be a text of at most 60 characters');
        if (s.help !== undefined && !isText(s.help, 200)) bad(`${at}.help`, '"help" must be a text of at most 200 characters');
        if (!SETTING_TYPES.includes(s.type)) {
            bad(`${at}.type`, s.type === 'secret' || s.type === 'password' || s.type === 'key'
                ? 'A key or password goes in permissions.keys, not in a setting'
                : `"type" must be one of: ${SETTING_TYPES.join(', ')}`);
            return;
        }
        if (s.type === 'choice' && !(Array.isArray(s.choices) && s.choices.length > 0 && s.choices.length <= 30
            && s.choices.every((c) => isObject(c) && typeof c.value === 'string' && c.value.length <= 200 && isText(c.label, 60)))) {
            bad(`${at}.choices`, '"choices" must be a list such as [{ "value": "c", "label": "Celsius" }]');
            return;
        }
        if (s.default !== undefined && (s.type === 'file' || s.type === 'folder' || settingValue(s, s.default) === undefined)) {
            bad(`${at}.default`, s.type === 'file' || s.type === 'folder'
                ? 'The user picks the file or folder, so it has no default'
                : `"default" does not fit the type "${s.type}"`);
        }
        settings.push(s);
    });
    if (Array.isArray(raw.settings) && raw.settings.length > 20) bad('settings', 'At most 20 settings');

    const permissions = readPermissions(raw.permissions, settings, bad, known);
    if (problems.length > 0) return { manifest: null, problems: problems.sort((a, b) => a.line - b.line) };
    return {
        manifest: {
            name: raw.name.trim(), description: raw.description.trim(), icon: raw.icon ?? 'application-x-addon-symbolic',
            size, refreshMinutes: raw.refreshMinutes ?? null, settings, permissions,
        },
        problems,
    };
}

function readPermissions(raw, settings, bad, known) {
    const out = { web: [], keys: {}, commands: {}, system: [], open: { web: [], apps: [], files: false }, copy: false, media: false };
    if (raw === undefined) return out;
    const P = 'permissions';
    if (!isObject(raw)) { bad(P, '"permissions" must be an object'); return out; }
    known(raw, P, ['web', 'keys', 'commands', 'system', 'open', 'copy', 'media']);
    const list = (v, path, max) => {
        if (v === undefined) return [];
        if (!Array.isArray(v) || v.length > max) { bad(path, `"${path.split('.').pop()}" must be a list with at most ${max} entries`); return []; }
        return v;
    };
    list(raw.web, `${P}.web`, 20).forEach((w, i) => {
        const at = `${P}.web[${i}]`;
        const e = typeof w === 'string' ? { host: w } : w;
        if (!isObject(e)) { bad(at, 'Use a host such as "api.example.com"'); return; }
        known(e, at, ['host', 'setting', 'write', 'local']);
        for (const k of ['write', 'local']) if (e[k] !== undefined && typeof e[k] !== 'boolean') bad(`${at}.${k}`, `"${k}" must be true or false`);
        const flags = { write: e.write === true, local: e.local === true };
        if (e.setting !== undefined) {
            const s = settings.find((x) => x.key === e.setting && x.type === 'url');
            if (!s) bad(`${at}.setting`, `There is no setting "${e.setting}" of the type "url"`);
            // The user says yes to the address the user fills in, so the widget cannot bring one.
            else if (s.default !== undefined && s.default !== '') bad(`${at}.setting`, `The address in "${e.setting}" comes from the user. Leave out its "default", or name the host in permissions.web`);
            else out.web.push({ setting: e.setting, ...flags });
            return;
        }
        if (/[*]/.test(e.host ?? '')) bad(at, 'Name every host in full. A star is not allowed');
        else if (!splitHost(e.host)) bad(at, `"${e.host}" is not a host. Write only the name, such as "api.example.com", without https:// or a path`);
        else out.web.push({ host: e.host.toLowerCase(), ...flags });
    });
    const named = (v, path, read) => {
        if (v === undefined) return;
        if (!isObject(v) || Object.keys(v).length > 10) { bad(path, `"${path.split('.').pop()}" must be an object with at most 10 entries`); return; }
        for (const [k, e] of Object.entries(v)) {
            if (!KEY.test(k)) bad(`${path}.${k}`, `"${k}" must be a short name in letters and digits that starts with a small letter`);
            else if (!isObject(e)) bad(`${path}.${k}`, `"${k}" must be an object`);
            else read(k, e, `${path}.${k}`);
        }
    };
    named(raw.keys, `${P}.keys`, (k, e, at) => {
        known(e, at, ['label', 'host', 'header', 'query', 'format', 'help']);
        if (!isText(e.label, 60)) bad(`${at}.label`, '"label" must say which key the user has to fill in');
        if (e.help !== undefined && !isText(e.help, 200)) bad(`${at}.help`, '"help" must be a text of at most 200 characters');
        const host = out.web.find((w) => w.host === String(e.host).toLowerCase());
        if (!host) bad(`${at}.host`, '"host" must be one of the hosts in permissions.web');
        if ((e.header === undefined) === (e.query === undefined)) bad(at, 'Say where the key goes: either "header" or "query"');
        const name = e.header ?? e.query;
        if (name !== undefined && (typeof name !== 'string' || !/^[A-Za-z0-9_-]{1,64}$/.test(name))) bad(at, `"${name}" is not a header or query name`);
        if (e.header !== undefined && /^(host|cookie|connection|content-length|transfer-encoding)$/i.test(e.header)) bad(`${at}.header`, `A key cannot go in the header "${e.header}"`);
        const format = e.format ?? '{key}';
        if (typeof format !== 'string' || format.length > 100 || format.split('{key}').length !== 2 || /[\r\n\x00]/.test(format)) bad(`${at}.format`, '"format" must contain {key} once, such as "Bearer {key}"');
        out.keys[k] = { label: e.label, help: e.help ?? null, host: String(e.host).toLowerCase(), header: e.header ?? null, query: e.query ?? null, format };
    });
    named(raw.commands, `${P}.commands`, (k, e, at) => {
        known(e, at, ['run', 'when']);
        if (!Array.isArray(e.run) || e.run.length < 1 || e.run.length > 40
            // Tabs and long runs of spaces push the rest of a command out of sight in the question.
            || !e.run.every((a) => typeof a === 'string' && a.length <= 1000 && plain(a) && !/ {3}/.test(a))) {
            bad(`${at}.run`, '"run" must be a list of texts without tabs, control or format characters, spaces other than the plain one, or more than two spaces in a row: the program and each of its arguments');
            return;
        }
        const program = e.run[0];
        if (!/^(?:\/[^/]+)+$|^[\w.+-]+$/.test(program)) bad(`${at}.run`, 'The program must be a name such as "gh" or a full path');
        if (NOT_COMMANDS.includes(program.split('/').pop())) bad(`${at}.run`, `"${program}" starts another program. Name that program itself`);
        if (!['refresh', 'click'].includes(e.when)) bad(`${at}.when`, '"when" must be "refresh" (it only reads) or "click" (it changes something)');
        out.commands[k] = { run: e.run, when: e.when };
    });
    list(raw.system, `${P}.system`, SYSTEM.length).forEach((s, i) => {
        if (!SYSTEM.includes(s)) bad(`${P}.system[${i}]`, `"${s}" must be one of: ${SYSTEM.join(', ')}`);
        else if (!out.system.includes(s)) out.system.push(s);
    });
    if (raw.open !== undefined) {
        const at = `${P}.open`;
        if (!isObject(raw.open)) bad(at, '"open" must look like { "web": ["github.com"], "apps": ["org.gnome.Calculator"] }');
        else {
            known(raw.open, at, ['web', 'apps', 'files']);
            for (const k of ['web', 'apps']) {
                const v = raw.open[k];
                if (v === 'any') { out.open[k] = 'any'; continue; }
                list(v, `${at}.${k}`, 30).forEach((x, i) => {
                    if (k === 'web' ? !splitHost(x) : typeof x !== 'string' || !/^[\w.+-]{1,200}$/.test(x)) bad(`${at}.${k}[${i}]`, k === 'web' ? `"${x}" is not a host such as "github.com"` : `"${x}" is not an app id such as "org.mozilla.firefox"`);
                    else out.open[k].push(k === 'web' ? x.toLowerCase() : x.replace(/\.desktop$/, ''));
                });
            }
            if (raw.open.files !== undefined && typeof raw.open.files !== 'boolean') bad(`${at}.files`, '"files" must be true or false');
            out.open.files = raw.open.files === true;
        }
    }
    for (const k of ['copy', 'media']) {
        if (raw[k] !== undefined && typeof raw[k] !== 'boolean') bad(`${P}.${k}`, `"${k}" must be true or false`);
        out[k] = raw[k] === true;
    }
    // A host can hand the key back in any form, so a widget with a key may send
    // what it learns only to the hosts of its keys.
    const keyHosts = Object.values(out.keys).map((k) => k.host);
    if (keyHosts.length > 0) {
        const why = 'A widget with a key may reach only the hosts of its keys';
        out.web.forEach((w, i) => {
            if (w.setting) bad(`${P}.web[${i}]`, `${why}, not an address from a setting. Make a second widget for it`);
            else if (!keyHosts.includes(w.host)) bad(`${P}.web[${i}]`, `${why}, and "${w.host}" is not one. Make a second widget for it`);
        });
        if (out.open.web === 'any') bad(`${P}.open.web`, `${why}. Name them in place of "any"`);
        else out.open.web.forEach((h, i) => { if (!keyHosts.includes(h)) bad(`${P}.open.web[${i}]`, `${why}, and "${h}" is not one`); });
        if (Object.keys(out.commands).length > 0) bad(`${P}.commands`, `${why}. A command could send the key anywhere, so a widget with a key has no commands`);
        if (out.copy) bad(`${P}.copy`, `${why}. A copied text could take the key anywhere, so a widget with a key cannot copy`);
    }
    return out;
}

/** `value` as the setting `s` may hold it, or undefined when it does not fit. */
export function settingValue(s, value) {
    switch (s.type) {
    case 'switch': return typeof value === 'boolean' ? value : undefined;
    case 'number':
        return Number.isFinite(value) && value >= (s.min ?? -1e15) && value <= (s.max ?? 1e15) ? value : undefined;
    case 'choice': return s.choices.some((c) => c.value === value) ? value : undefined;
    case 'links':
        return Array.isArray(value) && value.length <= 30 && value.every((l) => isObject(l) && isText(l.label, 60)
            && ((typeof l.url === 'string' && splitUrl(l.url)) || (typeof l.app === 'string' && /^[\w.+-]{1,200}$/.test(l.app)))) ? value : undefined;
    case 'url': return value === '' || splitUrl(value) ? value : undefined;
    case 'file': case 'folder': return typeof value === 'string' && value.startsWith('/') && value.length < 4096 ? value : undefined;
    default: return typeof value === 'string' && value.length <= 2000 ? value : undefined;
    }
}

/** Every setting of the widget with the user's value, the default or an empty value. */
export function settingValues(manifest, stored) {
    const empty = { switch: false, number: 0, links: [], choice: null };
    // A value stays only for a setting of the type it was stored for. Otherwise a
    // choice the widget offered could become the "address you fill in" of a new version.
    const kept = (s) => (stored?.[TYPES]?.[s.key] === s.type ? stored[s.key] : undefined);
    return Object.fromEntries(manifest.settings.map((s) => [s.key,
        settingValue(s, kept(s)) ?? s.default ?? (s.type === 'choice' ? s.choices[0].value : empty[s.type] ?? '')]));
}

/** The settings as they are stored: the values and the type of each. */
export const TYPES = '$types';
export const storedSettings = (manifest, values) => ({ ...values, [TYPES]: Object.fromEntries(manifest.settings.map((s) => [s.key, s.type])) });

/** The hosts this widget may reach with these settings: [{ host, port, write, local }]. */
export function webHosts(manifest, settings) {
    return manifest.permissions.web.flatMap((w) => {
        const at = w.setting ? splitUrl(settings[w.setting]) : splitHost(w.host);
        return at ? [{ host: at.host, port: at.port, write: w.write, local: w.local, named: !w.setting }] : [];
    });
}

/**
 * The permissions as one text that changes when, and only when, the widget may do
 * something else. The user's yes is kept with this text.
 */
export function permissionKey(manifest) {
    const p = manifest.permissions;
    const sorted = (l) => (Array.isArray(l) ? l.map((x) => JSON.stringify(x)).sort() : l);
    // Every field that changes what may happen, by name. Only the help texts are left out.
    const byName = (o, pick) => Object.keys(o).sort().map((k) => [k, pick(o[k])]);
    return JSON.stringify({
        web: sorted(p.web.map(({ host, setting, write, local }) => ({ host: host ?? null, setting: setting ?? null, write, local }))),
        keys: byName(p.keys, ({ label, host, header, query, format }) => [label, host, header, query, format]),
        commands: byName(p.commands, ({ run, when }) => [run, when]),
        system: sorted(p.system), open: { web: sorted(p.open.web), apps: sorted(p.open.apps), files: p.open.files }, copy: p.copy, media: p.media,
    });
}

/** Does the widget ask for anything at all? */
export const asksNothing = (manifest) => permissionSentences(manifest).length === 0;

/** A command the way the user would type it. Arguments with spaces get quotes. */
export const commandText = (argv) => argv.map((a) => (/^[\w@%+=:,./-]+$/.test(a) ? a : `'${a.replaceAll("'", "'\\''")}'`)).join(' ');

/** The last sentence of the question: what the widget cannot do, and only what is true. */
export const limitSentence = (manifest) => (Object.keys(manifest.permissions.commands).length > 0
    ? 'It runs commands as you. They can read and change your files and use the network.'
    : 'It cannot see your files or reach anything else.');

/** The whole question. With commands, what they can do comes before everything else. */
export function questionText(manifest) {
    const list = permissionSentences(manifest).map((s) => `•  ${s}`).join('\n');
    return Object.keys(manifest.permissions.commands).length > 0
        ? `${manifest.description}\n\n${limitSentence(manifest)}\n\nIt will be able to:\n\n${list}`
        : `${manifest.description}\n\nIt will be able to:\n\n${list}\n\n${limitSentence(manifest)}`;
}

/** What the widget may reach and do, one plain sentence each. */
export function permissionSentences(manifest) {
    const p = manifest.permissions;
    const label = (key) => manifest.settings.find((s) => s.key === key)?.label ?? key;
    const join = (l) => (l.length < 2 ? l.join('') : `${l.slice(0, -1).join(', ')} and ${l.at(-1)}`);
    const out = [];
    // Commands first: they can do the most, and they must not end up below the fold.
    for (const c of Object.values(p.commands)) out.push(`Run this command ${c.when === 'click' ? 'when you click' : 'each time it refreshes'}:\n${commandText(c.run)}`);
    for (const [local, where] of [[false, ''], [true, ', also in your own network']]) {
        const read = p.web.filter((w) => w.local === local && w.host).map((w) => w.host);
        if (read.length > 0) out.push(local ? `Read from ${join(read)} in your own network.` : `Read from ${join(read)}.`);
        for (const w of p.web.filter((x) => x.local === local && x.setting)) out.push(`Read from the address you fill in under "${label(w.setting)}"${where}.`);
    }
    const write = p.web.filter((w) => w.write).map((w) => w.host ?? `the address under "${label(w.setting)}"`);
    if (write.length > 0) out.push(`Send changes to ${join(write)} when you click.`);
    for (const k of Object.values(p.keys)) {
        const open = p.web.some((w) => w.local && w.host === k.host) ? ' It may cross your own network without encryption.' : '';
        out.push(`Use your ${k.label} for ${k.host}. Workspace adds it to each request for ${k.host}.${open}`);
    }
    const keyHosts = [...new Set(Object.values(p.keys).map((k) => k.host))];
    if (keyHosts.length > 0) out.push(`It can reach no other address than ${join(keyHosts)}, and ${join(keyHosts)} receives what it sends.`);
    const names = { battery: 'the battery', load: 'how busy the computer is', memory: 'the memory in use', media: 'what is playing' };
    if (p.system.length > 0) out.push(`See ${join(p.system.map((s) => names[s]))}.`);
    if (p.open.web === 'any') out.push('Open websites when you click.');
    else if (p.open.web.length > 0) out.push(`Open ${join(p.open.web)} when you click.`);
    if (p.open.apps === 'any') out.push('Open apps when you click.');
    else if (p.open.apps.length > 0) out.push(`Open the ${p.open.apps.length === 1 ? 'app' : 'apps'} ${join(p.open.apps)} when you click.`);
    if (p.open.files) out.push('Open the files and folders you choose in its settings when you click.');
    if (p.copy) out.push('Copy a text when you click.');
    if (p.media) out.push('Play, pause and skip when you click.');
    return out;
}
