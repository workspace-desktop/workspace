// The tree a widget returns: which nodes there are and what each may hold.
// Pure: node and gjs both load this file. It names no toolkit, so bar items and
// another toolkit can use the same format.
import { splitUrl } from './rules.js';

export const LIMITS = Object.freeze({ nodes: 400, depth: 12, text: 2000, bytes: 262144, values: 400, children: 100, pictures: 20 });

const isObject = (v) => v !== null && typeof v === 'object' && !Array.isArray(v);
const TONES = ['normal', 'dim', 'accent', 'good', 'warning', 'bad'];

// A check returns the clean value, or throws a text that starts after the name.
const no = (message) => { throw new Error(message); };
const text = (max = LIMITS.text) => (v) => {
    if (typeof v === 'number' && Number.isFinite(v)) return String(v);
    if (typeof v !== 'string') no('must be a text');
    if (v.length > max) no(`is longer than ${max} characters`);
    return v.replace(/[\x00-\x08\x0b-\x1f\x7f‪-‮⁦-⁩]/g, '');
};
const number = (min = -Infinity, max = Infinity) => (v) => {
    if (typeof v !== 'number' || !Number.isFinite(v)) no(`must be a number, not ${v === null ? 'null' : typeof v === 'number' ? v : `a ${Array.isArray(v) ? 'list' : typeof v}`}`);
    if (v < min || v > max) no(`must be from ${min} to ${max}`);
    return v;
};
const whole = (min, max) => (v) => (Number.isInteger(number(min, max)(v)) ? v : no('must be a whole number'));
const flag = (v) => (typeof v === 'boolean' ? v : no('must be true or false'));
const one = (...names) => (v) => (names.includes(v) ? v : no(`must be one of: ${names.join(', ')}`));
const listOf = (check, max) => (v) => {
    if (!Array.isArray(v)) no('must be a list');
    if (v.length > max) no(`has more than ${max} entries`);
    return v.map((x, i) => {
        try { return check(x); } catch (e) { return no(`[${i}] ${e.message}`); }
    });
};
const name = (v) => (typeof v === 'string' && /^[\w.:-]{1,64}$/.test(v) ? v : no('must be a short name in letters, digits, dots and dashes'));
const small = (v) => (JSON.stringify(v ?? null).length <= 2000 ? v : no('is larger than 2 KB'));
const web = (v) => (splitUrl(v) ? v : no('must be a full web address such as "https://example.com/page"'));
const when = (v) => {
    const t = typeof v === 'number' ? v : Date.parse(v);
    return Number.isFinite(t) ? t : no('must be a date such as "2027-01-01T00:00" or a number of milliseconds');
};
const picture = (v) => {
    if (typeof v !== 'string' || v.length > 4096) no('must be a file name in the widget folder or an https address');
    if (/^https?:/i.test(v)) return web(v);
    return /^(?!\.)[\w.-]+(?:\/(?!\.)[\w.-]+)*$/.test(v) ? v : no('must be a file name in the widget folder, such as "sun.svg"');
};

const ACTIONS = {
    open: web, app: (v) => (typeof v === 'string' && /^[\w.+-]{1,200}$/.test(v) ? v.replace(/\.desktop$/, '') : no('must be an app id such as "org.mozilla.firefox"')),
    path: name, command: name, copy: text(), media: one('play-pause', 'next', 'previous'), event: name, refresh: flag,
};

function action(v) {
    if (!isObject(v)) no(`must be an object such as { event: 'done' } or { open: 'https://example.com' }`);
    const kind = Object.keys(v).find((k) => Object.hasOwn(ACTIONS, k));
    if (!kind) no(`must have one of: ${Object.keys(ACTIONS).join(', ')}`);
    const extra = { event: 'value', app: 'appAction' }[kind];
    const other = Object.keys(v).find((k) => k !== kind && k !== extra);
    if (other) no(`has "${other}", which does not go with "${kind}"`);
    try {
        return { [kind]: ACTIONS[kind](v[kind]), ...(extra && v[extra] !== undefined ? { [extra]: extra === 'value' ? small(v[extra]) : name(v[extra]) } : {}) };
    } catch (e) {
        return no(`.${kind} ${e.message}`);
    }
}

const COMMON = { grow: flag, align: one('start', 'center', 'end'), tone: one(...TONES), describe: text(300), tooltip: text(300) };
const BOX = { children: 'nodes', gap: one('none', 'small', 'normal', 'large'), spread: flag, action };

/** Per node: its fields. A field with "!" in NEEDS must be there. */
export const NODES = {
    column: BOX,
    row: BOX,
    grid: { children: 'nodes', columns: whole(1, 12), gap: BOX.gap },
    list: { children: 'nodes', empty: text(200) },
    text: { text: text(), size: one('small', 'normal', 'large', 'title'), bold: flag, lines: whole(1, 20) },
    number: { value: text(40), unit: text(20), size: one('normal', 'large') },
    icon: { name: (v) => (typeof v === 'string' && /^[\w.+-]{1,100}$/.test(v) ? v : no('must be an icon name such as "alarm-symbolic"')), app: ACTIONS.app, letter: text(40), size: one('small', 'normal', 'large', 'huge') },
    image: { src: picture, height: whole(8, 1000), width: whole(8, 1000), fit: one('contain', 'cover'), round: flag },
    chart: { kind: one('line', 'area', 'bar'), values: listOf(number(), LIMITS.values), labels: listOf(text(20), LIMITS.values), min: number(), max: number(), highlight: whole(-1, LIMITS.values) },
    ring: { value: number(), max: number(0), text: text(12), size: one('small', 'normal', 'large'), from: when, to: when, seconds: flag },
    progress: { value: number(), max: number(0), from: when, to: when },
    dots: { items: listOf((v) => {
        if (!isObject(v)) no(`must be an object such as { label: 'M', state: 'on', text: '2' }`);
        const bad = Object.keys(v).find((k) => !['label', 'state', 'text'].includes(k));
        if (bad) no(`has "${bad}", which a dot does not have`);
        return { label: text(6)(v.label ?? ''), text: text(4)(v.text ?? ''), state: one('on', 'off', 'future')(v.state ?? 'off') };
    }, 31) },
    button: { label: text(60), icon: undefined, style: one('normal', 'accent', 'flat'), action, disabled: text(200) },
    link: { text: text(300), url: web },
    switch: { id: name, label: text(300), on: flag, look: one('switch', 'tick', 'task') },
    input: { id: name, label: text(100), value: text(), button: text(30) },
    divider: {},
    clock: { show: one('time', 'date', 'weekday', 'day'), zone: (v) => (typeof v === 'string' && /^[\w+-]{1,40}(?:\/[\w+-]{1,40}){0,2}$/.test(v) ? v : no('must be a time zone such as "Europe/Copenhagen"')), size: one('small', 'normal', 'large', 'huge'), seconds: flag, bold: flag },
    countdown: { to: when, done: text(60), size: one('small', 'normal', 'large', 'huge'), seconds: flag, event: name },
};
NODES.button.icon = NODES.icon.name;

const NEEDS = {
    column: ['children'], row: ['children'], grid: ['children', 'columns'], list: ['children'], text: ['text'], number: ['value'],
    image: ['src', 'describe'], chart: ['kind', 'values', 'describe'], ring: ['describe'], progress: ['describe'],
    dots: ['items', 'describe'], button: ['action'], link: ['text', 'url'], switch: ['id', 'label', 'on'], input: ['id', 'label'],
    countdown: ['to'],
};
// Words agents reach for, and the one to use.
const MEANT = {
    type: { box: 'column', vbox: 'column', hbox: 'row', stack: 'column', div: 'column', label: 'text', heading: 'text', title: 'text', img: 'image', picture: 'image', bars: 'chart', bar: 'chart', line: 'chart', sparkline: 'chart', graph: 'chart', gauge: 'ring', toggle: 'switch', checkbox: 'switch', textinput: 'input', entry: 'input', separator: 'divider', spacer: 'column', bignumber: 'number', timer: 'countdown' },
    field: { content: 'text', label: 'text', title: 'text', items: 'children', alt: 'describe', ariaLabel: 'describe', description: 'describe', onClick: 'action', click: 'action', href: 'url', data: 'values', points: 'values', color: 'tone', variant: 'style', weight: 'bold', cols: 'columns', spacing: 'gap', checked: 'on', value: 'text', checkedId: 'id', target: 'to', format: 'show', timezone: 'zone', flex: 'grow', url: 'src', strike: 'look' },
};

// Every object also answers to names such as "constructor". Those are no fields.
const own = (map, key) => (Object.hasOwn(map, key) ? map[key] : undefined);

/**
 * Check a tree. Returns `{ tree, problems }`: `tree` is a clean copy, or null when
 * there is a problem. Each problem names the place, such as "column > row[1] > text".
 * `allowed(action)` may return a text that says why an action is not declared.
 */
export function checkTree(raw, { allowed = null } = {}) {
    const problems = [];
    let nodes = 0;
    const pictures = new Set();
    const bad = (where, message) => { if (problems.length < 20) problems.push(`${where}: ${message}`); };
    const visit = (node, where, depth) => {
        if (typeof node === 'string' || typeof node === 'number') node = { type: 'text', text: node };
        if (!isObject(node)) {
            bad(where, node === undefined || node === null
                ? 'is empty. Leave out a node that is not there, for example with list.filter(Boolean)'
                : `must be a node such as { type: 'text', text: 'Hello' }`);
            return null;
        }
        if (++nodes > LIMITS.nodes) {
            if (nodes === LIMITS.nodes + 1) bad(where, `the tree has more than ${LIMITS.nodes} nodes`);
            return null;
        }
        if (depth > LIMITS.depth) { bad(where, `is more than ${LIMITS.depth} levels deep`); return null; }
        // Only a text may be looked up: an object can throw when it is made into one.
        if (node.type !== undefined && typeof node.type !== 'string') { bad(where, '"type" must be a text'); return null; }
        const fields = Object.hasOwn(NODES, node.type) ? NODES[node.type] : null;
        if (!fields) {
            const meant = own(MEANT.type, String(node.type).toLowerCase().replace(/[^a-z]/g, ''));
            bad(where, node.type === undefined ? 'has no "type"' : `"${String(node.type).slice(0, 40)}" is not a node${meant ? `. Use "${meant}"` : `. Use one of: ${Object.keys(NODES).join(', ')}`}`);
            return null;
        }
        const here = where === 'the tree' ? node.type : where;
        const out = { type: node.type };
        for (const [k, v] of Object.entries(node)) {
            if (k === 'type' || v === undefined || v === null) continue;
            const check = own(fields, k) ?? own(COMMON, k);
            if (!check) {
                const m = own(MEANT.field, k);
                bad(here, `${node.type} has no "${k.slice(0, 40)}"${m && (fields[m] || COMMON[m]) ? `. Use "${m}"` : ''}`);
                continue;
            }
            if (check === 'nodes') {
                if (!Array.isArray(v)) { bad(here, `"${k}" must be a list of nodes`); continue; }
                if (v.length > LIMITS.children) { bad(here, `"${k}" has more than ${LIMITS.children} nodes`); continue; }
                out[k] = v.map((c, i) => visit(c, `${here} > ${isObject(c) && typeof c.type === 'string' ? c.type.slice(0, 20) : 'node'}[${i}]`, depth + 1)).filter(Boolean);
                continue;
            }
            try {
                out[k] = check(v);
            } catch (e) {
                bad(here, `"${k}"${e.message.startsWith('.') || e.message.startsWith('[') ? '' : ' '}${e.message}`);
                continue;
            }
            const wish = k === 'action' ? out[k] : k === 'url' ? { open: out[k] } : null;
            const refused = wish && allowed?.(wish);
            if (refused) bad(here, refused);
        }
        for (const k of NEEDS[node.type] ?? []) {
            if (node[k] === undefined || node[k] === null) {
                bad(here, k === 'describe'
                    ? `${node.type} needs "describe", a short text for people who cannot see it`
                    : `${node.type} needs "${k}"`);
            }
        }
        // Each picture is a sandbox run, so a card has a few.
        // The same picture at another size is loaded again, so it counts again.
        if (node.type === 'image' && typeof out.src === 'string' && pictures.add(`${out.src} ${out.width} ${out.height} ${out.fit}`).size === LIMITS.pictures + 1) {
            bad(here, `a widget can show at most ${LIMITS.pictures} different pictures. The same picture at another size counts again`);
        }
        // A ring or a bar shows a value, or moves by itself from one time to another.
        if ((node.type === 'ring' || node.type === 'progress')) {
            const timed = node.from !== undefined || node.to !== undefined;
            if (timed && !(out.from < out.to)) bad(here, `${node.type} needs "from" before "to" to move by itself`);
            if (!timed && (node.value === undefined || node.value === null)) bad(here, `${node.type} needs "value", or "from" and "to"`);
        }
        if (node.type === 'icon' && [node.name, node.app, node.letter].filter((x) => x !== undefined && x !== null).length !== 1) bad(here, 'icon needs exactly one of "name", "app" or "letter"');
        if (node.type === 'button' && !node.label && !(node.icon && node.describe)) bad(here, 'button needs a "label", or an "icon" with "describe"');
        return out;
    };
    let size = 0;
    try {
        size = JSON.stringify(raw)?.length ?? 0;
    } catch (e) {
        bad('the tree', 'is not plain data');
    }
    if (size > LIMITS.bytes) bad('the tree', `is larger than ${LIMITS.bytes / 1024} KB`);
    const tree = problems.length === 0 ? visit(raw, 'the tree', 0) : null;
    return { tree: problems.length === 0 ? tree : null, problems, nodes };
}

/** Every node of a clean tree, parents first. */
export function* walk(node) {
    yield node;
    for (const c of node.children ?? []) yield* walk(c);
}
