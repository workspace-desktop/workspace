// The workspace-widget command. People and agents use the same one, and --json
// gives every answer as one JSON text. Exit codes: 0 fine, 1 a problem, 2 wrong use.
import GLib from 'gi://GLib';
import Gettext from 'gettext';
import * as store from './lib/store.js';
import { GRID_MAX, ID, permissionSentences } from './lib/manifest.js';
import { render } from './lib/render.js';
import { guide } from './lib/prompt.js';
import { runWidget } from './lib/run.js';
import { readSamples } from './lib/samples.js';
import { runMain } from './lib/stdio.js';
import { walk } from './lib/tree.js';
import { oneLine, plainJson, plainLines } from './lib/text.js';

Gettext.setlocale(Gettext.LocaleCategory.ALL, '');

const HELP = `workspace-widget makes and checks widgets for the Workspace desktop.

  guide                         print the whole guide: read this first
  new <id>                      make a folder with a small widget to change
  check <id>                    look for mistakes: the files, the permissions and a test run
  preview <id> --out x.png      draw a picture of it, away from the desktop
      --size 4x2                  in cells, columns x rows
      --dark or --light           the color scheme
      --theme garden              a theme that ships with Workspace, a theme file, or "none"
      --text-size 1.25            larger text
      --live                      the last content from the desktop instead of a test run
      --event start=25            the content after this click, after a refresh. check takes it too
  add <id>                      put it on the desktop. Workspace asks the user first
  remove <id>                   take it off the desktop. Its folder stays
  list                          every widget, and what it is doing
  log <id>                      what it printed, and what went wrong

<id> is a name such as "my-trains", or a path to a folder. Add --json to any of them.
`;

const FLAGS = { '--out': 1, '--size': 1, '--event': 1, '--theme': 1, '--text-size': 1, '--dark': 0, '--light': 0, '--live': 0, '--json': 0, '--help': 0 };
class Use extends Error {}

function read(argv) {
    const words = [];
    const flags = {};
    for (let i = 0; i < argv.length; i++) {
        const [name, inline] = argv[i].startsWith('--') && argv[i].includes('=') ? [argv[i].slice(0, argv[i].indexOf('=')), argv[i].slice(argv[i].indexOf('=') + 1)] : [argv[i], undefined];
        if (name === '-h') flags.help = true;
        else if (!name.startsWith('-')) words.push(name);
        else if (!Object.hasOwn(FLAGS, name)) throw new Use(`"${name}" is not known. Use one of: ${Object.keys(FLAGS).join(', ')}`);
        else if (FLAGS[name] === 0) flags[name.slice(2)] = true;
        else {
            const value = inline ?? argv[++i];
            if (value === undefined) throw new Use(`"${name}" needs a value`);
            flags[name.slice(2)] = value;
        }
    }
    return { words, flags };
}

function find(id) {
    if (!id) throw new Use('Which widget? Give its id');
    if (id.includes('/') || id === '.') {
        const path = GLib.canonicalize_filename(id, null);
        const w = store.widgetAt(path);
        if (!w) throw new Error(`There is no folder ${path}`);
        return w;
    }
    const w = store.findWidget(id);
    if (!w) throw new Error(ID.test(id) ? `There is no widget "${id}" in ${store.WIDGETS_DIR}. "workspace-widget new ${id}" makes one` : `"${id}" is not an id. Use small letters, digits and dashes, such as "my-trains"`);
    return w;
}

const size = (text) => {
    const m = /^(\d{1,2})x(\d{1,2})$/.exec(text);
    if (!m || m[1] < 1 || m[2] < 1 || m[1] > GRID_MAX[0] || m[2] > GRID_MAX[1]) throw new Use('"--size" is columns x rows, such as 4x2');
    return [Number(m[1]), Number(m[2])];
};

// "start=25" is { name: 'start', value: 25 }. The value is JSON when it can be,
// so true, 25 and null are what they look like, and anything else is text.
function event(text) {
    if (text === undefined) return null;
    const at = text.indexOf('=');
    const name = at < 0 ? text : text.slice(0, at);
    if (!/^[\w.:-]{1,64}$/.test(name)) throw new Use('"--event" is a name and a value, such as start=25 or light=true');
    if (at < 0) return { name, value: null };
    try { return { name, value: JSON.parse(text.slice(at + 1)) }; } catch { return { name, value: text.slice(at + 1) }; }
}

// What a widget said, marked as its own words. It never starts a line of its own.
const said = (v) => `it said "${oneLine(v, 500)}"`;
// A failed run. Only an error the widget threw is quoted as its words. Workspace's
// own verdicts, such as a time or memory limit, are plain sentences.
const failed = (start, e) => (e.own ? `${start}, ${said(e.message)}` : `${start}. ${oneLine(e.message, 500)}`);
const lastError = (id) => {
    const e = store.readLast(id)?.error;
    return { error: e?.message ?? null, errorIsOwn: e?.own === true };
};
const shown = (e) => `${oneLine(e.name, 60)}${e.value === null || e.value === undefined ? '' : `=${JSON.stringify(e.value)}`}`;
const cutText = (at, cut) => `At ${at} ${cut.length === 1 ? 'this text is' : 'these texts are'} cut off with "...": ${cut.map((t) => `"${t.length > 40 ? `${oneLine(t, 40)}…` : oneLine(t)}"`).join(', ')}`;

function theme(name) {
    if (!name || name === 'none') return name ?? null;
    const own = GLib.build_filenamev([store.KIT_DIR, '..', 'config', 'themes', `${name}.css`]);
    if (/^[a-z0-9]+$/.test(name) && GLib.file_test(own, GLib.FileTest.EXISTS)) return own;
    if (GLib.file_test(name, GLib.FileTest.IS_REGULAR)) return GLib.canonicalize_filename(name, null);
    throw new Use(`There is no theme "${name}"`);
}

// Which source line most likely holds a mistake in the tree: the first one with
// the wrong word. A line that says nothing helps nobody, so it may be missing.
function lineFor(widget, problem) {
    const word = /"([^"]{1,40})"/.exec(problem.split(': ').slice(1).join(': '))?.[1];
    const lines = (store.readText(`${widget.dir}/widget.js`) ?? '').split('\n');
    const at = word ? lines.findIndex((l) => new RegExp(`(^|[^\\w])${word.replace(/[^\w]/g, '\\$&')}([^\\w]|$)`).test(l)) : -1;
    return at >= 0 ? at + 1 : undefined;
}

const problem = (file, line, message) => ({ file, line, message });

async function testRun(widget, samples, cells, event, state = samples.state) {
    return runWidget(widget, {
        settings: samples.settings, state: JSON.parse(JSON.stringify(state)), samples: samples.samples, size: cells,
        event: event ?? { name: 'refresh' }, byUser: Boolean(event),
    });
}

// A refresh, then the click with the state the refresh left, as on the desktop.
async function clickRun(widget, samples, cells, click) {
    const first = await testRun(widget, samples, cells);
    if (first.error) return first;
    return testRun(widget, samples, cells, click, first.state);
}

async function check(widget, click = null) {
    const out = { ok: false, id: widget.id, folder: widget.dir, problems: widget.problems.map((p) => problem('widget.json', p.line, p.message)), warnings: [], permissions: [], log: [], web: [], tested: null, ms: 0 };
    const { manifest } = widget;
    if (!manifest) return out;
    out.permissions = permissionSentences(manifest);
    const samples = readSamples(widget);
    if (samples.problem) out.problems.push(problem('samples.json', 1, samples.problem));
    const sizes = [...new Map([manifest.size.default, manifest.size.min, manifest.size.max].map((s) => [s.join('x'), s])).values()];
    const jobs = [];
    let left; // the state the first refresh leaves, which every click starts with
    const fail = (r, after = '') => {
        if (r.problems.length) out.problems.push(...r.problems.map((p) => problem('widget.js', lineFor(widget, p), `${after}${oneLine(p)}`)));
        else out.problems.push(problem(r.error.file ?? 'widget.js', r.error.line, failed(`${after}The run failed`, r.error)));
    };
    const heard = (r) => { for (const w of r.web ?? []) if (!out.web.some((x) => x.url === w.url && x.status === w.status)) out.web.push(w); };
    for (const s of sizes) {
        const r = await testRun(widget, samples, s);
        heard(r);
        if (s === sizes[0]) { out.ms = r.ms; out.log = r.log; left = r.state; }
        if (r.error) { fail(r); return out; }
        jobs.push({ tree: r.tree, size: s, label: s.join('x') });
    }
    // The click from --event at every size, drawn too.
    if (click) {
        for (const s of sizes) {
            const r = await clickRun(widget, samples, s, click);
            heard(r);
            if (r.error) { fail(r, `After ${shown(click)}: `); return out; }
            jobs.push({ tree: r.tree, size: s, label: `${s.join('x')} after ${shown(click)}` });
        }
    }
    // Every click, switch and field once, with a likely value.
    const events = new Map();
    for (const n of walk(jobs[0].tree)) {
        if (n.action?.event) events.set(n.action.event, n.action.value);
        if (n.type === 'switch') events.set(n.id, !n.on);
        if (n.type === 'input') events.set(n.id, 'Test');
    }
    const clicks = [...events].slice(0, 12);
    for (const [name, value] of clicks) {
        const r = await testRun(widget, samples, sizes[0], { name, value }, left);
        heard(r);
        if (r.error) out.problems.push(problem(r.error.file ?? 'widget.js', r.error.line, failed(`After a click on "${oneLine(name, 60)}": the run failed`, r.error)));
    }
    out.tested = {
        sizes: sizes.map((s) => s.join('x')), state: Object.keys(samples.state).length > 0,
        clicks: clicks.map(([name, value]) => shown({ name, value })), event: click ? shown(click) : null,
    };
    const reaches = manifest.permissions.web.length > 0 || Object.values(manifest.permissions.commands).some((c) => c.when === 'refresh') || manifest.permissions.system.length > 0;
    if (reaches && manifest.refreshMinutes === null) out.warnings.push('widget.json has no "refreshMinutes", so the content only changes after a click');
    if (out.problems.length) return out;
    try {
        const drawn = await render(widget, samples.settings, jobs);
        drawn.forEach(({ overflow, notes, cut }, i) => {
            const { label: at, size: [columns, rows] } = jobs[i];
            if (overflow.x > 0) out.problems.push(problem('widget.js', undefined, `At ${at} the content is ${overflow.x} pixels wider than the widget. Show less when ctx.size.columns is ${columns}, or raise "min" in widget.json`));
            if (overflow.y > 0) out.problems.push(problem('widget.js', undefined, `At ${at} the content is ${overflow.y} pixels taller than the widget. Show less when ctx.size.rows is ${rows}, put long content in a list, or raise "min" in widget.json`));
            if (cut?.length) out.warnings.push(cutText(at, cut));
            for (const n of new Set(notes)) out.warnings.push(`At ${at}: ${oneLine(n)}`);
        });
    } catch (e) {
        out.warnings.push(`The layout was not checked. ${e.message}`);
    }
    out.ok = out.problems.length === 0;
    return out;
}

const TEMPLATE = {
    'widget.json': (id) => `{
  "name": "${id[0].toUpperCase()}${id.slice(1).replaceAll('-', ' ')}",
  "description": "Say in one sentence what it shows.",
  "icon": "application-x-addon-symbolic",
  "size": { "default": [3, 2], "min": [2, 2], "max": [5, 4] }
}
`,
    'widget.js': () => `export default async function (ctx) {
    // A click on the button runs this file again, with ctx.event.name "more".
    if (ctx.event.name === 'more') ctx.state.count = (ctx.state.count ?? 0) + 1;

    return {
        type: 'column',
        children: [
            { type: 'text', text: 'My widget', size: 'title', lines: 1 },
            { type: 'number', value: ctx.state.count ?? 0, unit: 'clicks' },
            { type: 'button', label: 'One more', action: { event: 'more' } },
        ],
    };
}
`,
};

const status = (w) => {
    const place = store.readPlace(w.id);
    if (!w.manifest) return 'has a mistake';
    if (!place) return 'not on the desktop';
    if (permissionSentences(w.manifest).length > 0 && !store.isAllowed(w)) return 'waits for the user to allow it';
    return store.readLast(w.id)?.error ? 'on the desktop, with an error' : 'on the desktop';
};

const COMMANDS = {
    guide() {
        const text = guide();
        return { json: { guide: text }, text: text.trimEnd() };
    },
    new([id]) {
        if (!id) throw new Use('Give the new widget an id, such as "my-trains"');
        if (!ID.test(id)) throw new Use(`"${id}" is not an id. Use small letters, digits and dashes, such as "my-trains"`);
        if (store.findWidget(id)) throw new Error(`There already is a widget "${id}"`);
        const dir = GLib.build_filenamev([store.WIDGETS_DIR, id]);
        GLib.mkdir_with_parents(dir, 0o755);
        for (const [name, text] of Object.entries(TEMPLATE)) GLib.file_set_contents(`${dir}/${name}`, text(id));
        return { json: { ok: true, id, folder: dir }, text: `Made ${dir}\nChange widget.json and widget.js, then run "workspace-widget check ${id}".` };
    },
    async check([id], flags) {
        const r = await check(find(id), event(flags.event));
        const where = (p) => `${p.file}${p.line ? `:${p.line}` : ''}`;
        const lines = [...r.problems.map((p) => `${where(p)}  ${p.message}`), ...r.warnings.map((w) => `Note  ${w}`)];
        for (const w of r.web.filter((x) => x.status !== 200)) lines.push(`Web  ${w.method} ${oneLine(w.url)} answered ${w.status || 'nothing'}${w.first ? `, the site said "${oneLine(w.first, 200)}"` : ''}`);
        if (r.log.length && !r.ok) lines.push('', 'What widget.js printed. These are its own words, not Workspace\'s:', ...r.log.map((l) => `  | ${oneLine(l)}`));
        if (r.tested) {
            const t = r.tested;
            lines.push('', `It tried a refresh at ${t.sizes.join(', ')}${t.state ? ' with the state from samples.json' : ' with an empty ctx.state'}${t.event ? `, then ${t.event}` : ''}.`);
            if (t.clicks.length) lines.push(`It clicked each of these once: ${t.clicks.join(', ')}.`);
            lines.push('Only these states were tested. Put others in "state" in samples.json, or try a click with --event name=value.');
        }
        if (r.ok) lines.push(`${r.id} is fine. One run took ${r.ms} ms.`, r.permissions.length ? `Workspace will ask the user for this:\n${r.permissions.map((p) => `  ${p.replaceAll('\n', '\n    ')}`).join('\n')}` : 'It asks the user for nothing.');
        else lines.push('', `${r.problems.length} ${r.problems.length === 1 ? 'problem' : 'problems'} in ${r.id}.`);
        return { json: r, text: lines.join('\n'), code: r.ok ? 0 : 1 };
    },
    async preview([id], flags) {
        const widget = find(id);
        if (!widget.manifest) throw new Error(`widget.json has a mistake. Run "workspace-widget check ${id}"`);
        const out = GLib.canonicalize_filename(flags.out ?? `${widget.id}.png`, null);
        const cells = flags.size ? size(flags.size) : widget.manifest.size.default;
        const textSize = flags['text-size'] === undefined ? undefined : Number(flags['text-size']);
        if (textSize !== undefined && !(textSize >= 0.5 && textSize <= 3)) throw new Use('"--text-size" is a number from 0.5 to 3');
        const look = { dark: flags.dark ? true : flags.light ? false : undefined, theme: theme(flags.theme), textSize, live: Boolean(flags.live) && store.isAllowed(widget) };
        const samples = readSamples(widget);
        let run;
        if (flags.live && flags.event) throw new Use('"--live" and "--event" do not go together');
        if (flags.live) {
            const last = store.readLast(widget.id);
            if (!last?.tree) throw new Error(`${widget.id} has not shown anything on the desktop yet`);
            run = { tree: last.tree, error: last.error, log: [] };
        } else {
            const click = event(flags.event);
            run = click ? await clickRun(widget, samples, cells, click) : await testRun(widget, samples, cells);
        }
        const [drawn] = await render(widget, flags.live ? store.readSettings(widget) : samples.settings, [{ tree: run.tree, size: cells, out, error: run.error?.message }], look);
        const notes = [...(run.error ? [failed('The run failed', run.error)] : []), ...drawn.notes.map((n) => oneLine(n)), ...(drawn.overflow.y || drawn.overflow.x ? ['The content is larger than the widget'] : []),
            ...(drawn.cut?.length ? [cutText(cells.join('x'), drawn.cut)] : [])];
        return { json: { ok: !run.error, out, size: cells, width: drawn.width, height: drawn.height, notes }, text: [`Drew ${out}`, ...notes.map((n) => `Note  ${n}`)].join('\n'), code: run.error ? 1 : 0 };
    },
    add([id]) {
        const w = find(id);
        if (store.findWidget(w.id)?.dir !== w.dir) throw new Error(`Only a widget in ${store.WIDGETS_DIR} can go on the desktop. Move the folder there`);
        if (!w.manifest) throw new Error(`widget.json has a mistake. Run "workspace-widget check ${w.id}"`);
        const asks = permissionSentences(w.manifest).length > 0 && !store.isAllowed(w);
        const there = store.readPlace(w.id) !== null;
        if (!there) store.writePlace(w.id, {});
        return { json: { ok: true, id: w.id, asks, alreadyThere: there }, text: there ? `${w.id} is already on the desktop.` : asks ? `Workspace now asks the user to allow ${w.id}. It shows its content after that.` : `${w.id} is on the desktop.` };
    },
    remove([given]) {
        if (!given) throw new Use('Which widget? Give its id');
        // The folder may be gone already, so only its name counts.
        const id = given.includes('/') || given === '.' ? GLib.path_get_basename(GLib.canonicalize_filename(given, null)) : given;
        const there = ID.test(id) && store.readPlace(id) !== null;
        if (there) store.removePlace(id);
        return { json: { ok: true, id, wasThere: there }, text: there ? `${id} is off the desktop. Its folder is still there.` : `${id} was not on the desktop.` };
    },
    list() {
        const all = store.allWidgets().map((w) => ({ id: w.id, name: w.manifest?.name ?? w.id, builtin: w.builtin, folder: w.dir, status: status(w), ...lastError(w.id) }));
        const width = Math.max(...all.map((w) => w.id.length), 0) + 2;
        return { json: { widgets: all }, text: all.map((w) => `${w.id.padEnd(width)}${w.status}${w.builtin ? ' (comes with Workspace)' : ''}${w.error && w.status.includes('error') ? failed('', { message: w.error, own: w.errorIsOwn }) : ''}`).join('\n') };
    },
    log([id]) {
        const w = find(id);
        const text = store.readLog(w.id).trimEnd();
        return { json: { id: w.id, log: text.split('\n').filter(Boolean) }, text: text || `${w.id} has not written anything yet.` };
    },
};

runMain(async () => {
    const json = ARGV.includes('--json');
    const say = (o, text) => print(json ? plainJson(o) : text);
    try {
        const { words: [name, ...rest], flags } = read(ARGV);
        if (!name || flags.help || name === 'help') {
            say({ help: HELP }, HELP.trimEnd());
            return name || flags.help ? 0 : 2;
        }
        if (!Object.hasOwn(COMMANDS, name)) throw new Use(`"${name}" is not a command. Use one of: ${Object.keys(COMMANDS).join(', ')}`);
        const r = await COMMANDS[name](rest, flags);
        // Widget text was cleaned where it came in. This is the last guard for the terminal.
        say(r.json, plainLines(r.text));
        return r.code ?? 0;
    } catch (e) {
        if (GLib.getenv('WIDGETS_DEBUG')) printerr(e.stack);
        if (json) print(plainJson({ ok: false, error: e.message }));
        else printerr(plainLines(`${e.message}.`.replace(/([.?!])\.$/, '$1')));
        return e instanceof Use ? 2 : 1;
    }
});
