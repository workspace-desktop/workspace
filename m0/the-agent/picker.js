import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GObject from 'gi://GObject';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import { websites } from './destinations.js';
import { listAgents } from './registry.js';
import { fold } from './transcript.js';
import { settings } from './magic-agent.js';
import { prunePictures } from './magic-store.js';
import { t3Connection, offlineMessage } from './t3.js';

export const box = (vertical = false, spacing = 8) => new Gtk.Box({
    orientation: vertical ? Gtk.Orientation.VERTICAL : Gtk.Orientation.HORIZONTAL, spacing });
export const label = (text, attrs = {}) => new Gtk.Label({ label: text, xalign: 0, wrap: true,
    wrap_mode: Pango.WrapMode.WORD_CHAR, ...attrs });
export function button(text, fn, cls) {
    const btn = new Gtk.Button({ label: text });
    if (cls) btn.add_css_class(cls);
    btn.connect('clicked', fn);
    return btn;
}
export function clear(widget) {
    while (widget.get_first_child()) widget.remove(widget.get_first_child());
}
export function line(title, detail, click, stack = false) {
    const row = box(stack, stack ? 1 : 8);
    const btn = button('', click, 'flat');
    btn.add_css_class('row');
    btn.set_child(row);
    row.append(label(title, { hexpand: true, single_line_mode: !stack, lines: 2, ellipsize: Pango.EllipsizeMode.END }));
    if (detail) row.append(label(detail, { css_classes: ['dim-label', 'small'], wrap: false, lines: 1,
        max_width_chars: stack ? 40 : 24, ellipsize: Pango.EllipsizeMode.MIDDLE }));
    btn.tooltip_text = [title, detail].filter(Boolean).join('\n');
    return btn;
}
/** Rows that belong together, in one framed list. */
export const listing = () => {
    const list = box(true, 0);
    list.add_css_class('rows');
    list.overflow = Gtk.Overflow.HIDDEN;
    return list;
};
// Children in rows: as many as fit, then the next row. The widths are taken at
// layout time, after the theme applies. Measured while building, before the
// theme, the last chip often went onto a row of its own.
const GAP = 6;
const FlowLayout = GObject.registerClass(class FlowLayout extends Gtk.LayoutManager {
    _rows(widget, width) {
        const rows = [];
        let row = [], used = 0;
        for (let c = widget.get_first_child(); c; c = c.get_next_sibling()) {
            if (!c.visible) continue;
            const w = Math.min(width, c.measure(Gtk.Orientation.HORIZONTAL, -1)[1]);
            if (row.length && used + w > width) {
                rows.push(row);
                row = [];
                used = 0;
            }
            row.push([c, w]);
            used += w + GAP;
        }
        if (row.length) rows.push(row);
        return rows;
    }
    vfunc_get_request_mode() { return Gtk.SizeRequestMode.HEIGHT_FOR_WIDTH; }
    vfunc_measure(widget, orientation, forSize) {
        if (orientation === Gtk.Orientation.HORIZONTAL) {
            let min = 0, nat = -GAP;
            for (let c = widget.get_first_child(); c; c = c.get_next_sibling()) {
                if (!c.visible) continue;
                const [m, n] = c.measure(orientation, -1);
                min = Math.max(min, m);
                nat += n + GAP;
            }
            return [min, Math.max(min, nat), -1, -1];
        }
        let height = -GAP;
        for (const row of this._rows(widget, forSize < 0 ? Infinity : forSize))
            height += Math.max(...row.map(([c]) => c.measure(orientation, -1)[1])) + GAP;
        height = Math.max(0, height);
        return [height, height, -1, -1];
    }
    vfunc_allocate(widget, width) {
        let y = 0;
        for (const row of this._rows(widget, width)) {
            const tall = Math.max(...row.map(([c]) => c.measure(Gtk.Orientation.VERTICAL, -1)[1]));
            let x = 0;
            for (const [c, w] of row) {
                c.size_allocate(new Gdk.Rectangle({ x, y, width: w, height: tall }), -1);
                x += w + GAP;
            }
            y += tall + GAP;
        }
    }
});
export function chips(children) {
    const flow = new Gtk.Box({ layout_manager: new FlowLayout() });
    for (const child of children) flow.append(child);
    return flow;
}

export function when(updated) {
    if (!updated) return '';
    const minutes = Math.max(0, Math.floor((Date.now() - updated) / 60000));
    if (minutes < 1) return 'now';
    if (minutes < 60) return minutes + ' min ago';
    if (minutes < 1440) return Math.floor(minutes / 60) + ' h ago';
    if (minutes < 2880) return 'yesterday';
    return Math.floor(minutes / 1440) + ' days ago';
}

export const projectName = t => t.root ? GLib.path_get_basename(t.root) : 'T3 Code';
export const key = t => t ? t.kind + ':' + (t.route || t.id || t.projectId || t.path) : '';
export const project = (path, projectId) => ({ kind: 'project', path, projectId, title: GLib.path_get_basename(path) });

export function openT3() {
    return button('Open T3 Code', async btn => {
        try {
            const { launch } = await import('./ask.js');
            const app = (await listAgents()).find(a => a.id === 't3-code');
            if (settings().localOnly || !app?.path) throw Error();
            await launch('app', app.path);
        } catch { btn.label = 'Could not open T3 Code'; }
    });
}
export function detail(t) {
    switch (t.kind) {
    case 'thread': return projectName(t);
    case 'preset': return 'Preset';
    case 'project': return 'New thread';
    case 'bot': return 'Grok Bot';
    default: return t.agent.kind === 'web' ? t.agent.host : '';
    }
}

export async function directory(cfg, custom, connection = t3Connection()) {
    const agents = [...await listAgents(), ...websites(custom)].filter(a => a.id !== 't3-code' && a.installed && a.answers &&
        (!cfg.localOnly || !a.sendsAway) && (a.kind !== 'local' || cfg.localModel))
        .map(agent => ({ kind: 'agent', id: agent.id, title: agent.name, agent }));
    const saved = agents.find(a => a.id === cfg.default);
    let started = false;
    const dir = {
        connection, saved, agents, local: cfg.localOnly, paths: [], threads: [], loaded: new Set(), verified: new Map(), failed: new Set(),
        start() {
            if (started) return;
            try { prunePictures(); } catch { /* There may be no folder yet. */ }
            if (cfg.localOnly) return;
            started = true;
            connection.listTargets(data => { Object.assign(dir, data); dir.changed?.(); });
        },
        targets(bots) {
            return [...agents, ...(cfg.localOnly ? [] : bots), ...dir.threads, ...[...dir.verified].map(([path, id]) => project(path, id))];
        },
        hint() {
            if (!started) return 'Looking for threads…';
            if (dir.offline) return offlineMessage;
            if (dir.missing) return 'Install the t3 command to see threads here.';
            if (dir.loading) return 'Looking for threads…';
            if (!dir.paths.length) return 'No Git projects found in ~/Projects.';
            if (!dir.threads.length) return 'Choose a project to look for threads.';
            return '';
        },
    };
    return dir;
}

// Keep the search entry alive as project results arrive. No result is ever
// activated by a refresh, including when a search narrows to a single row.
export function browse(dir, bots, choose, back, { other = false, query = '', choices = null } = {}) {
    const widget = box(true);
    const top = box();
    const title = label(other ? 'Other assistants' : 'All projects and threads', { hexpand: true, css_classes: ['title'] });
    top.append(title);
    top.append(button('Back', back));
    widget.append(top);
    const search = new Gtk.Entry({ placeholder_text: 'Search', text: query, max_length: 256 });
    widget.append(search);
    const rows = listing();
    const scroll = new Gtk.ScrolledWindow({ hscrollbar_policy: Gtk.PolicyType.NEVER, min_content_height: 180,
        propagate_natural_height: true, max_content_height: 320 });
    scroll.set_child(rows);
    widget.append(scroll);
    let limit = 32;
    const foldedTargets = new WeakMap();
    const pathMeta = new Map();
    const rowCache = new Map();
    let dupIds = null;
    let lastSig = null;
    widget.connect('unrealize', () => {
        rowCache.clear();
        lastSig = null;
    });
    const foldedOf = t => {
        const raw = t.title + ' ' + detail(t);
        const hit = foldedTargets.get(t);
        if (hit && hit.raw === raw) return hit.folded;
        const folded = fold(raw);
        foldedTargets.set(t, { raw, folded });
        return folded;
    };
    const pathInfo = p => {
        let hit = pathMeta.get(p);
        if (!hit) {
            const name = GLib.path_get_basename(p);
            hit = { name, folded: fold(name) };
            pathMeta.set(p, hit);
        }
        return hit;
    };
    function buildDupIds() {
        const counts = new Map();
        for (const a of dir.threads) {
            const k = (a.path ?? '') + '\0' + a.title;
            counts.set(k, (counts.get(k) ?? 0) + 1);
        }
        const dups = new Set();
        for (const a of dir.threads) {
            if (counts.get((a.path ?? '') + '\0' + a.title) > 1) dups.add(a.id);
        }
        return dups;
    }
    function targetRow(t, hint) {
        const targetKey = key(t);
        const cacheKey = targetKey + '\0' + t.title + '\0' + hint;
        let row = rowCache.get(cacheKey);
        if (row) {
            row._item = t;
            return row;
        }
        row = line(t.title, hint, () => choose(row._item), t.title.length + hint.length > 35);
        row._target = targetKey;
        row._item = t;
        if (rowCache.size >= 256) rowCache.clear();
        rowCache.set(cacheKey, row);
        return row;
    }
    function draw(fromSearch = false) {
        if (!fromSearch || !dupIds) dupIds = buildDupIds();
        const q = fold(search.text);
        const visible = t => !q || foldedOf(t).includes(q);
        const items = [];
        const sig = [];
        const pushTarget = (t, hint = detail(t)) => {
            if (t.kind === 'thread' && dupIds.has(t.id))
                hint += ', ' + t.id.slice(0, 8);
            const targetKey = key(t);
            items.push({ kind: 'target', t, hint });
            sig.push('T:' + targetKey + '\0' + t.title + '\0' + hint);
        };
        if (choices?.length) {
            items.push({ kind: 'heading', text: 'Did you mean…', small: true });
            sig.push('H:Did you mean…');
            choices.slice(0, 3).forEach(t => pushTarget(t));
        } else if (other) {
            for (const t of [...(dir.local ? [] : bots), ...dir.agents].filter(visible))
                pushTarget(t, t === dir.saved ? 'Default' : detail(t));
        } else {
            if (dir.offline) {
                items.push({ kind: 'heading', text: offlineMessage });
                items.push({ kind: 'openT3' });
                sig.push('O:' + offlineMessage);
            }
            const results = dir.threads.filter(visible);
            for (const t of results.slice(0, limit)) pushTarget(t);
            if (results.length > limit) {
                items.push({ kind: 'button', text: 'More threads', click: () => { limit += 32; draw(true); } });
                sig.push('B:more-threads:' + limit);
            }
            const paths = dir.paths.filter(p => !q || pathInfo(p).folded.includes(q));
            if (paths.length) {
                items.push({ kind: 'heading', text: 'Projects', small: true });
                sig.push('H:Projects');
            }
            const unverified = [];
            for (const path of paths.slice(0, limit)) {
                const info = pathInfo(path);
                const projectId = dir.verified.get(path);
                if (projectId) pushTarget({ kind: 'project', path, projectId, title: info.name });
                else if (dir.loaded.has(path)) unverified.push(info.name);
                else {
                    const status = dir.failed.has(path) ? 'Try again' : 'Find threads';
                    items.push({ kind: 'find', title: info.name, status, path });
                    sig.push('F:' + path + '\0' + status);
                }
            }
            if (unverified.length) {
                const names = unverified.join(', ');
                items.push({ kind: 'heading', text: names });
                items.push({ kind: 'heading', text: 'Open T3 Code to start a thread there', small: true });
                sig.push('U:' + names);
            }
            if (paths.length > limit) {
                items.push({ kind: 'button', text: 'More projects', click: () => { limit += 32; draw(true); } });
                sig.push('B:more-projects:' + limit);
            }
            const unlisted = dir.paths.filter(p => !dir.loaded.has(p) && !dir.failed.has(p));
            if (unlisted.length && !dir.loading) {
                const text = q ? 'Search remaining projects' : 'Look in more projects';
                items.push({ kind: 'button', text, click: () => dir.connection.more(q ? unlisted : unlisted.slice(0, 6)) });
                sig.push('B:unlisted:' + text + ':' + unlisted.length);
            }
            if (!dir.offline && (dir.loading || dir.missing || !dir.paths.length)) {
                const text = dir.hint();
                items.push({ kind: 'heading', text, dim: true });
                sig.push('E:' + text);
            }
        }
        if (!items.length) {
            items.push({ kind: 'heading', text: 'No matches. Try a shorter name.' });
            sig.push('N:empty');
        }
        if (!dir.local) {
            const text = other ? 'All projects and threads' : 'Other assistants';
            items.push({ kind: 'toggle', text });
            sig.push('X:' + text);
        }
        const nextSig = sig.join('\n');
        if (nextSig === lastSig) {
            for (const item of items) {
                if (item.kind === 'target') targetRow(item.t, item.hint);
            }
            return;
        }
        lastSig = nextSig;
        const focused = widget.get_root()?.get_focus();
        const inRows = focused?.is_ancestor(rows), focus = focused?._target;
        clear(rows);
        for (const item of items) {
            let row;
            if (item.kind === 'target') {
                row = targetRow(item.t, item.hint);
            } else if (item.kind === 'heading') {
                const css_classes = item.small ? ['dim-label', 'small', 'heading']
                    : item.dim ? ['dim-label', 'heading'] : ['heading'];
                row = label(item.text, { css_classes });
            } else if (item.kind === 'openT3') {
                row = openT3();
            } else if (item.kind === 'button') {
                row = button(item.text, item.click);
            } else if (item.kind === 'find') {
                row = line(item.title, item.status, () => {
                    search.text = item.title;
                    dir.connection.more([item.path]);
                });
            } else if (item.kind === 'toggle') {
                row = line(item.text, '', () => {
                    choices = null;
                    other = !other;
                    title.label = other ? 'Other assistants' : 'All projects and threads';
                    search.text = '';
                    draw(true);
                    search.grab_focus();
                });
            }
            rows.append(row);
            if (focus && row._target === focus) row.grab_focus();
        }
        // "More threads" is gone after a press on it.
        if (inRows && !rows.get_focus_child()) search.grab_focus();
    }
    search.connect('changed', () => { limit = 32; choices = null; draw(true); });
    if (!other) dir.start();
    draw();
    return { widget, draw: () => draw(false), search, back };
}
