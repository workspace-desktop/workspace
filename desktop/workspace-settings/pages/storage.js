import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import { page, row, group, addRow, clearCard, dim } from '../lib/widgets.js';
import { Session } from '../lib/storage.js';
import * as driveHealth from '../lib/drive-health.js';
import { tmpCard } from '../lib/tmp-card.js';
import { wrapTip } from '../../workspace-theme/tooltip.js';

let driveModule = null;
const loadDrive = () => driveModule ??= import('./drive.js');

// Okabe and Ito colours for the large groups. The labels follow the bar order.
const categories = {
    apps: ['Apps and games', '#459dd6', 'Apps'],
    code: ['Code projects and worktrees', '#e69f00', 'Code'],
    models: ['AI models', '#bf77b0'],
    vms: ['Virtual machines and containers', '#009e73', 'Virtual machines'],
    pictures: ['Pictures', '#8776d0'],
    videos: ['Videos', '#d55e00'],
    music: ['Music', '#53b9b7'],
    downloads: ['Downloads', '#b69b4a'],
    documents: ['Documents', '#6495ed'],
    caches: ['Caches', '#69859b'],
    system: ['System', '#9d866c'],
    snapshots: ['Snapshots', '#7ea352'],
    trash: ['Trash', '#c56b67'],
    temporary: ['Temporary files', '#5aafac'],
    other: ['Other files', '#92959f'],
    unmeasured: ['Not measured', '#aa927b'],
    pending: ['Measuring', '#92959f'],
    used: ['Used', '#88898d'],
};
const size = n => GLib.format_size(Math.round(n));
const clean = text => Array.from(String(text).replace(/[\p{Cc}\p{Cf}\u2028\u2029]/gu, '�')).slice(0, 256).join('');
const bySize = (a, b) => b.bytes - a.bytes;
const vertical = (spacing = 0) => new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing });

function ago(time) {
    const mins = Math.floor((Date.now() - time) / 60000);
    if (mins < 1) return 'just now';
    const [value, unit] = mins < 60 ? [mins, 'minute'] : mins < 1440 ?
        [Math.floor(mins / 60), 'hour'] : [Math.floor(mins / 1440), 'day'];
    return `${value} ${unit}${value === 1 ? '' : 's'} ago`;
}

const fullSize = item => item.bytes + (item.included ?? 0);
function amountText(part, inline = false) {
    if (!part.upper) return size(part.bytes);
    return `${inline ? 'up to' : 'Up to'} ${size(part.bytes)}`;
}

function deniedText(paths) {
    if (!paths.length) return '';
    const names = paths.map(path => ({
        '/var/lib/docker': 'Docker',
        '/var/lib/containerd': 'containerd',
        '/var/lib/libvirt/images': 'libvirt',
        '/var/lib/containers': 'Podman',
        '/boot': 'Boot partition',
        '/usr/share/ollama/.ollama/models': 'The Ollama folder',
        '/var/lib/ollama/models': 'The Ollama folder',
    })[path] ?? clean(path));
    const subject = names.length === 2 ? names.join(' and ') : names.join(', ');
    return `${subject} could not be measured.`;
}

export function breakdown(disks) {
    const tags = disks.find(d => d.path === '/')?.report?.models ?? [];
    const location = disks.find(d => d.report?.categories.ollama?.bytes) ?? disks.find(d => d.path === '/');
    const combined = new Map();
    for (const disk of disks) {
        const used = disk.total - disk.free;
        const data = disk.report?.categories;
        disk.scale = 1;
        if (!data) {
            disk.parts = [{ key: 'used', bytes: used }];
            continue;
        }
        const parts = [];
        for (const key of Object.keys(categories)) {
            const source = data[key];
            const part = { key, bytes: source?.bytes ?? 0, build: source?.build ?? 0,
                items: source?.items ?? [], denied: source?.denied ?? [] };
            if (key === 'snapshots' && disk.report.snapper) {
                part.bytes += disk.report.snapper.bytes;
                part.items = [...part.items, ...disk.report.snapper.items];
            }
            if (key === 'models') {
                const names = location === disk ? tags : [];
                part.upper = !!names.length && !data.ollama?.bytes;
                part.bytes += data.ollama?.bytes || names.reduce((n, m) => n + m.bytes, 0);
                part.items = [...part.items, ...(names.length ? names : data.ollama?.items ?? [])];
                part.denied = [...part.denied, ...(data.ollama?.denied ?? [])];
            }
            if (part.bytes || part.denied.length) parts.push(part);
        }
        // Only the drawing fits the reported usage. Compression varies per file.
        const measured = parts.reduce((n, p) => n + p.bytes, 0);
        if (measured > used) disk.scale = used / measured;
        if (measured < used) {
            const bytes = used - measured;
            parts.push({ key: disk.report.done ? 'unmeasured' : 'pending', bytes,
                items: [{ disk: disk.path, bytes }] });
        }
        disk.parts = parts.sort(bySize);
        for (const part of parts) {
            if (part.key === 'pending') continue;
            const total = combined.get(part.key) ?? { key: part.key, bytes: 0, build: 0, items: [], denied: [] };
            total.bytes += part.bytes;
            total.upper ||= part.upper;
            total.build += part.build ?? 0;
            total.items.push(...part.items);
            total.denied.push(...part.denied ?? []);
            combined.set(part.key, total);
        }
    }
    return [...combined.values()].sort(bySize);
}

function button(label, fn) {
    const b = new Gtk.Button({ label });
    b.connect('clicked', fn);
    return b;
}

function link(title, subtitle, text, action, color = null, warning = '') {
    const end = new Gtk.Box({ spacing: 10 });
    const amount = text === null ? null : new Gtk.Label({ label: text, css_classes: ['restore-time'] });
    if (amount) end.append(amount);
    if (action) end.append(new Gtk.Image({ icon_name: 'go-next-symbolic', css_classes: ['dim-label'] }));
    const r = row(title, subtitle, end);
    r._title.set_wrap_mode(Pango.WrapMode.WORD_CHAR);
    r._title.set_lines(2);
    r._title.set_ellipsize(Pango.EllipsizeMode.MIDDLE);
    if (r._subtitle) {
        r._subtitle.set_wrap_mode(Pango.WrapMode.WORD_CHAR);
        r._subtitle.set_lines(2);
        r._subtitle.set_ellipsize(Pango.EllipsizeMode.MIDDLE);
    }
    if (warning) {
        const note = dim(warning);
        note.add_css_class('settings-row-subtitle');
        r._title.get_parent().append(note);
    }
    if (color) r.prepend(new Gtk.Label({ label: `<span foreground="${color}">●</span>`, use_markup: true }));
    if (!action) return r;
    const b = new Gtk.Button({ child: r, css_classes: ['flat', 'storage-link'], hexpand: true });
    b._size = amount;
    b.connect('clicked', action);
    return b;
}

function chart(disk) {
    const bar = new Gtk.DrawingArea({ content_height: 16, hexpand: true });
    bar.set_draw_func((area, cr, width, height) => {
        const r = height / 2;
        cr.arc(r, r, r, Math.PI / 2, 3 * Math.PI / 2);
        cr.arc(width - r, r, r, -Math.PI / 2, Math.PI / 2);
        cr.closePath();
        cr.clip();
        const fg = area.get_color();
        cr.setSourceRGBA(fg.red, fg.green, fg.blue, 0.13);
        cr.paint();
        let pos = 0;
        for (const part of disk.parts) {
            const end = pos + part.bytes * disk.scale / disk.total * width;
            const rgb = categories[part.key][1].slice(1).match(/../g).map(h => parseInt(h, 16) / 255);
            cr.setSourceRGB(...rgb);
            const span = part.key === 'used' && part.bytes ? Math.max(1, Math.round(end)) :
                Math.max(0, Math.round(end) - Math.round(pos) - 1);
            cr.rectangle(Math.round(pos), 0, span, height);
            cr.fill();
            pos = end;
        }
        cr.$dispose();
    });
    return bar;
}

const diskTitle = disk => disk.path === '/' ? 'System disk' : disk.path === '/boot' ? 'Boot partition' : clean(disk.path);

function diskRow(disk, session, open) {
    const box = vertical(8);
    box.add_css_class('settings-row');
    const title = diskTitle(disk);
    const head = new Gtk.Box({ spacing: 8 });
    head.append(new Gtk.Image({ icon_name: disk.remote ? 'folder-remote-symbolic' : 'drive-harddisk-symbolic' }));
    head.append(new Gtk.Label({ label: title, css_classes: ['settings-row-strong'], xalign: 0, hexpand: true,
        ellipsize: Pango.EllipsizeMode.MIDDLE, tooltip_text: wrapTip(clean(disk.path)) }));
    if (disk.total) head.append(new Gtk.Label({ label: `${size(disk.free)} free` }));
    if (open) head.append(new Gtk.Image({ icon_name: 'go-next-symbolic', css_classes: ['dim-label'] }));
    box.append(head);
    if (disk.health) {
        const warning = new Gtk.Label({ label: disk.health.level === 'bad' ? 'This drive can fail. Click to see why.' : 'This drive needs a look. Click to see why.',
            xalign: 0, wrap: true, css_classes: ['settings-row-subtitle', `drive-${disk.health.level}`] });
        box.append(warning);
    }
    if (disk.total) {
        box.append(chart(disk));
        const separate = p => p.bytes >= disk.total / 100 || p.key === 'unmeasured' || p.upper;
        const legend = disk.parts.filter(separate).map(p => {
            const [label, color, short] = categories[p.key];
            return `<span foreground="${color}">●</span> ${(short ?? label).replaceAll(' ', ' ')} ${amountText(p, true).replaceAll(' ', ' ')}`;
        });
        const count = disk.parts.filter(p => !separate(p)).reduce((n, p) => n + p.bytes, 0);
        if (count) legend.push(`Smaller items ${size(count).replaceAll(' ', ' ')}`);
        const caption = dim(`${size(disk.total - disk.free)} of ${size(disk.total)} used`);
        caption.add_css_class('settings-row-subtitle');
        const footer = new Gtk.Box({ spacing: 6 });
        caption.hexpand = true;
        footer.append(caption);
        if (disk.remote && !disk.busy) footer.append(button(disk.report ? 'Measure again' : 'Measure folders', () => session.measure(disk)));
        box.append(footer);
        if (disk.report && legend.length) {
            const labels = new Gtk.Label({ label: legend.join('     '), use_markup: true, xalign: 0, wrap: true });
            labels.add_css_class('settings-row-subtitle');
            box.append(labels);
        }
        if (disk.remote && disk.busy) box.append(dim('Measuring folders on this drive…'));
        if (disk.remote && disk.report?.time) box.append(dim(`Measured ${ago(disk.report.time)}`));
    } else if (!disk.error) box.append(dim('Checking space…'));
    if (disk.error) box.append(dim(disk.error));
    if (!open) return box;
    const b = new Gtk.Button({ child: box, css_classes: ['flat', 'storage-link'], hexpand: true, tooltip_text: 'Health, wear, self-tests and trim' });
    b.update_property([Gtk.AccessibleProperty.LABEL], [`${title}, drive health`]);
    b.connect('clicked', open);
    return b;
}

function openFolder(ctx, path) {
    const uri = path === 'trash:///' ? path : Gio.File.new_for_path(path).get_uri();
    Gio.DBus.session.call('org.freedesktop.FileManager1', '/org/freedesktop/FileManager1',
        'org.freedesktop.FileManager1', 'ShowFolders', new GLib.Variant('(ass)', [[uri], '']),
        null, Gio.DBusCallFlags.NONE, 5000, null, (bus, res) => {
            try { bus.call_finish(res); } catch { ctx.oops('Could not open this folder.'); }
        });
}

export function projects(items) {
    const groups = new Map();
    for (const item of items) {
        const name = item.project || GLib.path_get_basename(item.path);
        const group = groups.get(name) ?? { name, bytes: 0, build: 0, checkouts: 0, items: [] };
        if (item.branch) group.checkouts++;
        group.bytes += item.bytes;
        group.build += item.build;
        group.items.push(item);
        groups.set(name, group);
    }
    return [...groups.values()].sort(bySize);
}

function details(ctx, category, back, show, project = null) {
    const { key } = category;
    const title = project ? clean(project.name) : categories[key][0];
    const box = vertical(14);
    const backBox = new Gtk.Box({ spacing: 6 });
    backBox.append(new Gtk.Image({ icon_name: 'go-previous-symbolic' }));
    backBox.append(new Gtk.Label({ label: project ? categories.code[0] : 'Storage' }));
    const previous = new Gtk.Button({ child: backBox, halign: Gtk.Align.START, css_classes: ['flat'] });
    previous.connect('clicked', back);
    box.append(previous);
    const header = new Gtk.Box({ spacing: 10 });
    header.append(new Gtk.Label({ label: title, xalign: 0, hexpand: true, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR,
        css_classes: ['settings-page-title'] }));
    if ((project ?? category).bytes) header.append(new Gtk.Label({ label: amountText(project ?? category) }));
    box.append(header);
    if (category.denied.length && !project) box.append(dim(deniedText(category.denied)));
    const actions = [];
    const go = (text, id) => actions.push(link(text, null, null, () => ctx.openPage(id)));
    if (key === 'models') {
        go('Local models', 'local-models');
        if (category.upper) box.append(dim('Ollama reports a size for each model. Models can share files, so they may use less space in total.'));
    }
    if (key === 'apps') go('Apps', 'apps');
    if (key === 'snapshots' || key === 'system' || key === 'other') go('System snapshots', 'system-snapshots');
    if (key === 'trash') actions.push(link('Open Trash', null, null, () => openFolder(ctx, 'trash:///')));
    if (key === 'snapshots') box.append(dim('Snapper reports only the space each system snapshot uses on its own.'));
    if (key === 'other') box.append(dim('The total excludes files counted in other categories. Folder sizes include them.'));
    if (key === 'unmeasured') box.append(dim('This is the difference between used space and the files Settings could measure.'));
    if (key === 'code') {
        if (ctx.hasPage?.('scratch')) go('Scratch space', 'scratch');
        const build = (project ?? category).build;
        if (build) actions.push(row('Build files', 'Includes Rust target folders with build markers, node_modules and .venv.', new Gtk.Label({ label: size(build) })));
        if (project) box.append(dim('The latest file change is an estimate of when you last used a worktree.'));
    }
    if (actions.length) box.append(group(null, actions));
    const grouped = key === 'code' && !project;
    const items = grouped ? projects(category.items) : (project ?? category).items
        .filter(item => key !== 'other' || item.bytes)
        .sort((a, b) => fullSize(b) - fullSize(a));
    if (items.some(item => item.partial && !item.included && !item.unreadable))
        box.append(dim('Shared files count once, in the first folder measured.'));
    const list = group(key === 'unmeasured' ? 'By drive' : grouped ? 'Largest projects' :
        project ? 'Worktrees and project files' : 'Largest items');
    let index = 0;
    const more = button('Show more', append);
    function append() {
        for (const item of items.slice(index, index + 12)) {
            let name = item.disk ?? (item.snapshot ? `System snapshot ${item.snapshot}` : item.name ?? GLib.path_get_basename(item.path));
            let subtitle = null;
            let action = null;
            if (item.disk) {
                name = item.disk === '/' ? 'System disk' : item.disk;
            } else if (grouped) {
                subtitle = item.checkouts ? `${item.checkouts} Git ${item.checkouts === 1 ? 'worktree' : 'worktrees'}` : 'Project files';
                if (item.build) subtitle += ` · ${size(item.build)} in build files`;
                action = () => show(category, item);
            } else if (item.snapshot) {
                subtitle = 'Snapper';
                action = () => ctx.openPage('system-snapshots');
            } else if (item.path) {
                subtitle = clean(item.path);
                if (project) {
                    name = item.branch || name;
                    const folder = item.branch ? clean(GLib.path_get_basename(item.path)) : 'Project files';
                    subtitle = `${folder} · Last changed ${ago(item.modified * 1000)}`;
                    if (item.build) subtitle += ` · ${size(item.build)} in build files`;
                } else if (key === 'apps' && item.path.startsWith('/usr/')) {
                    name = 'System packages';
                } else if (key === 'models') name = name.replace(/^models--/, '').replaceAll('--', '/');
                action = () => openFolder(ctx, item.directory ? item.path : GLib.path_get_dirname(item.path));
            } else {
                subtitle = 'Ollama';
                action = () => ctx.openPage('local-models');
            }
            const warnings = [];
            if (item.included) warnings.push(`Includes ${size(item.included)} listed separately.`);
            if (item.unreadable) warnings.push('Some contents could not be measured.');
            const entry = link(clean(name), subtitle, size(fullSize(item)), action, null, warnings.join(' '));
            if (item.path) entry.set_tooltip_text(wrapTip(clean(item.path)));
            addRow(list._card, entry);
            index++;
        }
        more.visible = index < items.length;
    }
    append();
    if (items.length) box.append(list);
    else box.append(dim('Settings could not read individual sizes here.'));
    box.append(more);
    return box;
}

export function buildStorage(ctx, io, health = driveHealth, tmpIo = undefined) {
    const refresh = button('Measure again', () => start(true));
    const { widget, box, subtitle } = page('Storage', 'Checking drives…', { headerEnd: refresh });
    const overviewHeader = box.get_first_child();
    const main = vertical(10);
    const drives = group('Drives', [], 'Click a drive to see its health.');
    const list = group('Storage by category');
    const note = dim('');
    note.add_css_class('settings-row-subtitle');
    note.visible = list.visible = false;
    main.append(drives);
    main.append(note);
    const tmp = tmpCard(ctx, tmpIo);
    main.append(tmp.widget);
    main.append(list);
    box.append(main);
    let session, detail;
    let previousDisks = null;
    let previousOrder = '';
    const entries = new Map();
    const diskRows = new Map();
    let showSeq = 0;
    function show(category, project = null, disk = null) {
        const mine = ++showSeq;
        detail?._close?.();
        if (detail) box.remove(detail);
        detail = null;
        main.visible = overviewHeader.visible = !category && !disk;
        if (disk) {
            const slot = vertical(0);
            detail = slot;
            box.append(slot);
            loadDrive().then(({ buildDrive }) => {
                if (mine !== showSeq || detail !== slot) return;
                const built = buildDrive(ctx, disk, diskTitle(disk), () => show(null), health);
                slot.append(built);
                slot._close = built._close;
            }).catch((e) => {
                if (mine !== showSeq || detail !== slot) return;
                logError(e, 'workspace-settings: drive page failed to load');
                const back = new Gtk.Button({ label: 'Back to Storage', halign: Gtk.Align.START });
                back.connect('clicked', () => show(null));
                slot.append(dim('Could not open drive health.'));
                slot.append(back);
            });
        } else if (category) {
            detail = details(ctx, category, () => show(project ? category : null), show, project);
            box.append(detail);
        }
        widget.get_vadjustment().value = 0;
    }
    function render(disks) {
        const busy = disks.some(d => d.busy);
        const times = disks.filter(d => !d.remote && d.report?.time).map(d => d.report.time);
        subtitle.label = busy ? 'Measuring folders…' : times.length ? `Measured ${ago(Math.min(...times))}` :
            disks.some(d => d.error) ? 'Some drives could not be measured.' :
            disks.length ? 'Checking drives…' : 'No drives found.';
        refresh.label = busy ? 'Stop measuring' : 'Measure again';
        const parts = breakdown(disks);
        if (previousDisks !== disks) {
            clearCard(drives._card);
            diskRows.clear();
            previousDisks = disks;
        }
        for (const disk of disks) {
            const state = JSON.stringify([disk.total, disk.free, disk.error, disk.busy, disk.report?.time, disk.health,
                disk.parts.map(p => [p.key, p.bytes, p.upper])]);
            const old = diskRows.get(disk);
            if (old?.state === state) continue;
            const next = diskRow(disk, session, disk.remote ? null : () => show(null, null, disk));
            if (old) {
                drives._card.insert_child_after(next, old.row);
                drives._card.remove(old.row);
            } else addRow(drives._card, next);
            diskRows.set(disk, { state, row: next });
        }
        const notes = [];
        if (disks.some(d => d.report?.denied)) notes.push('Some folders need administrator access.');
        if (disks.some(d => d.report?.incomplete)) notes.push('Settings could not measure every file.');
        if (disks.some(d => d.kind === 'btrfs' || d.scale < 1))
            notes.push('Compression and shared snapshots can make files take less space on disk than the sizes shown.');
        note.label = notes.join(' ');
        note.visible = !!notes.length;
        const order = JSON.stringify(parts.map(p => [p.key, p.denied]));
        if (order !== previousOrder) clearCard(list._card);
        list.visible = !!parts.length;
        for (const part of parts) {
            let entry = entries.get(part.key);
            const warning = deniedText(part.denied);
            if (!entry || entry.warning !== warning) {
                const [title, color] = categories[part.key];
                entry = { warning, button: link(title, warning, '', () => show(entry.part), color) };
                entries.set(part.key, entry);
            }
            entry.part = part;
            entry.button._size.label = part.bytes ? amountText(part) : '';
            if (previousOrder !== order) addRow(list._card, entry.button);
        }
        previousOrder = order;
    }
    function stop() {
        session?.close();
        session = null;
    }
    function start(refreshAll) {
        const previous = session?.disks;
        stop();
        const current = new Session(render, io);
        session = current;
        if (refreshAll && previous?.some(d => d.busy)) {
            current.disks = previous.map(d => ({ ...d, busy: false }));
            render(current.disks);
            subtitle.label = 'Measurement stopped. Sizes are partial.';
            return;
        }
        current.start(refreshAll).then(() => checkHealth(current)).catch(() => {
            if (session === current) subtitle.label = 'Could not list drives. Check that the Workspace storage helper is installed.';
        });
    }
    /** Mark the drives that report a problem. udisks answers from its last look, so this wakes no drive. */
    async function checkHealth(current) {
        const cancel = new Gio.Cancellable();
        const abort = () => cancel.cancel();
        current.stop.ends.add(abort);
        const cache = new Map();
        try {
            await Promise.all(current.disks.filter(d => !d.remote).map(async (disk) => {
                if (current.stop.stopped) return;
                const levels = (await health.read(disk.path, { trim: false, cancel, cache }).catch(() => []))
                    .map(d => health.verdict(d).level);
                const level = ['bad', 'watch'].find(l => levels.includes(l));
                if (level) disk.health = { level };
            }));
        } finally {
            current.stop.ends.delete(abort);
        }
        if (!current.stop.stopped) current.render();
    }
    widget.connect('map', () => { start(false); tmp.load(); });
    widget.connect('unmap', () => {
        stop();
        show(null);
        previousDisks = null;
        previousOrder = '';
        entries.clear();
        diskRows.clear();
        clearCard(drives._card);
        clearCard(list._card);
        list.visible = note.visible = false;
        subtitle.label = 'Checking drives…';
        refresh.label = 'Measure again';
    });
    ctx.onTeardown(stop);
    return widget;
}

export default {
    id: 'storage',
    title: 'Storage',
    icon: 'drive-harddisk-symbolic',
    group: 'Hardware',
    keywords: ['disk', 'space', 'free', 'used', 'drives', 'folders', 'network', 'Ollama', 'Steam', 'target', 'node_modules'],
    sections: [
        ...Object.entries(categories).filter(([id]) => !['pending', 'used'].includes(id)).map(([, [title]]) => ({ title })),
        { title: 'The /tmp folder', keywords: ['tmp', 'tmpfs', 'temporary', 'ram', 'memory', 'cleanup', 'delete old files', 'fstab'] },
        { title: 'Drive health', label: 'Drives', keywords: ['smart', 'ssd', 'nvme', 'wear', 'lifetime', 'temperature', 'self-test', 'failing', 'broken', 'trim', 'tbw'] },
    ],
    build: buildStorage,
};
