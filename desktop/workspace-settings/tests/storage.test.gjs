// Run from workspace-settings with python3 tests/private-buses.py --broadway gjs -m tests/storage.test.gjs
import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import { Session, command, ollamaItems } from '../lib/storage.js';
import { Stop } from '../lib/ollama.js';
import { breakdown, projects, buildStorage } from '../pages/storage.js';
import { verdict } from '../lib/drive-health.js';

function check(result, name) {
    if (!result) throw new Error(name);
    print('ok - ' + name);
}

const wait = ms => new Promise(resolve => GLib.timeout_add(0, ms, () => {
    resolve();
    return GLib.SOURCE_REMOVE;
}));

const models = ollamaItems(JSON.stringify({ models: [
    { name: 'one', digest: 'shared', size: 50 },
    { name: 'alias', digest: 'shared', size: 50 },
    { name: 'remote-cloud', size: 200 },
    { name: '<unsafe>', size: 500 },
] }));
check(models.length === 1 && models[0].bytes === 50, 'Exclude cloud models and duplicate digests');
const disk = { path: '/', total: 100, free: 10, report: { models, done: true, categories: {
    code: { bytes: 30, items: [] }, other: { bytes: 5, items: [] },
} } };
const parts = breakdown([disk]);
check(parts[0].key === 'models' && parts[0].upper && parts[0].bytes === 50,
    'Model tags give an upper bound when weights may be shared');
check(parts.find(p => p.key === 'other').bytes === 5 && parts.find(p => p.key === 'unmeasured').bytes === 5,
    'Keep unmeasured usage separate from measured uncategorized files');
disk.report.categories.ollama = { bytes: 60, items: [] };
disk.report.categories.other.bytes = 90;
const adjusted = breakdown([disk]);
const measuredModels = adjusted.find(p => p.key === 'models');
check(adjusted.reduce((n, p) => n + p.bytes, 0) === 180 && disk.scale === 0.5 &&
    measuredModels.bytes === 60 && !measuredModels.upper && !adjusted.some(p => p.key === 'unmeasured'),
    'Scale only the bar and count readable Ollama files once');
disk.report.categories.vms = { bytes: 0, denied: ['/var/lib/docker'], items: [] };
disk.report.categories.temporary = { bytes: 12, items: [] };
const denied = breakdown([disk]);
check(denied.find(p => p.key === 'vms').denied[0] === '/var/lib/docker' &&
    denied.find(p => p.key === 'temporary').bytes === 12, 'Keep inaccessible categories and temporary files visible');
const group = projects([{ project: '__proto__', bytes: 10, build: 4 }, { project: '__proto__', bytes: 7, build: 3 }]);
check(group.length === 1 && group[0].bytes === 17 && group[0].build === 7, 'Group hostile project names without adding build files twice');

const output = [];
await command(new Stop(), ['%s\\n', '{"done":false}', '{"done":true}'], v => output.push(v.done), 3000, '/usr/bin/printf');
check(output.join(',') === 'false,true', 'Read partial and final results in order');
for (const cancel of [true, false]) {
    const stop = new Stop();
    const start = GLib.get_monotonic_time();
    const result = command(stop, ['30'], undefined, cancel ? 0 : 80, '/usr/bin/sleep').catch(() => null);
    if (cancel) stop.stop();
    check(await result === null && GLib.get_monotonic_time() - start < 2000000 && stop.ends.size === 0,
        cancel ? 'Closing the page cancels a real child' : 'A blocked filesystem probe has a deadline');
}

const scans = [];
let release, finishProbe;
const gate = new Promise(resolve => { release = resolve; });
const offline = new Promise(resolve => { finishProbe = resolve; });
let saved = 0;
const io = {
    async command(stop, [mode, id, flag], update) {
        if (mode === 'list') return [
            { id: 1, path: '/', remote: false }, { id: 2, path: '/nas', remote: true },
            { id: 3, path: '/offline', remote: true }, { id: 4, path: '/cached', remote: false },
        ];
        if (id === '3') { await offline; throw new Error('offline'); }
        if (mode === 'space') return { total: 100, free: 20 };
        scans.push([id, flag]);
        update({ categories: {}, done: false });
        await gate;
        return { categories: {}, done: true };
    },
    models: async () => models,
    load: async disk => disk.id === 4 ? { time: 1, done: true, categories: {} } : null,
    save: () => saved++,
};
let draws = 0;
const session = new Session(() => draws++, io);
const ready = session.start(false);
await new Promise(resolve => GLib.idle_add(GLib.PRIORITY_LOW, () => { resolve(); return GLib.SOURCE_REMOVE; }));
check(draws > 0 && session.disks[0].busy && session.disks[0].total === 100, 'Local totals arrive before an unreachable network drive');
release();
finishProbe();
await ready;
check(scans.length === 1 && saved === 1 && session.disks.find(d => d.id === 3).error, 'Skip cached and network scans by default');
session.measure(session.disks.find(d => d.id === 2));
check(scans[1].join(' ') === '2 --network', 'Only the requested network drive is scanned');
session.close();
const before = draws;
await wait(50);
check(draws === before && saved === 1, 'A stale callback cannot paint or save after closing');

function find(widget, title) {
    if (widget instanceof Gtk.Button && (widget.child?._title?.label === title || widget.label === title ||
        widget.child?.get_last_child()?.label === title))
        return widget;
    for (let child = widget.get_first_child(); child; child = child.get_next_sibling()) {
        const match = find(child, title);
        if (match) return match;
    }
    return null;
}

if (GLib.getenv('GDK_BACKEND') === 'broadway') {
    Gtk.init();
    const win = new Gtk.Window({ default_width: 450, default_height: 700 });
    let teardown, opened, scratch = false, stopped = 0;
    const widget = buildStorage({
        onTeardown: fn => { teardown = fn; },
        hasPage: id => scratch && id === 'scratch',
        openPage: id => { opened = id; },
    }, {
        ...io,
        async command(stop, [mode], update) {
            if (mode === 'list') return [{ id: 1, path: '/', kind: 'btrfs', remote: false }];
            if (mode === 'space') return { total: 1000, free: 400 };
            const item = { project: 'demo', path: '/demo/fake', branch: '<b>one</b>\n\u202e',
                bytes: 512, modified: 123, build: 10, directory: true };
            update({ categories: {
                code: { bytes: 512, build: 10, items: [item] },
                vms: { bytes: 0, denied: ['/var/lib/docker'], items: [] },
                apps: { bytes: 300, items: [{ path: '/Steam/steamapps', bytes: 20,
                    included: 280, partial: true, directory: true }] },
            } });
            return new Promise((_resolve, reject) => stop.ends.add(() => {
                stopped++;
                reject(new Error('Closed'));
            }));
        },
    });
    const visit = async () => {
        win.child = widget;
        win.present();
        for (let i = 0; i < 50 && !find(widget, 'Code projects and worktrees'); i++) await wait(20);
        find(widget, 'Code projects and worktrees').emit('clicked');
    };
    await visit();
    check(!find(widget, 'Scratch space'), 'Hide the link when Scratch is missing');
    find(widget, 'demo').emit('clicked');
    check(find(widget, '<b>one</b>��'), 'Control characters are replaced and markup stays plain text');
    win.child = null;
    check(stopped === 1, 'Leaving the page cancels running work');
    scratch = true;
    await visit();
    find(widget, 'Storage').emit('clicked');
    check(find(widget, 'Virtual machines and containers').child._subtitle.label === 'Docker could not be measured.',
        'Name an inaccessible service even without a size');
    find(widget, 'Apps and games').emit('clicked');
    const steam = find(widget, 'steamapps');
    check(steam._size.label === GLib.format_size(300) && steam.child._title.get_parent().get_last_child().label.includes('listed separately'),
        'Show the full Steam folder size and explain that games appear separately');
    find(widget, 'Storage').emit('clicked');
    find(widget, 'Code projects and worktrees').emit('clicked');
    find(widget, 'Scratch space').emit('clicked');
    check(opened === 'scratch', 'Open Scratch when present');
    teardown();
    check(stopped === 2, 'Closing Settings cancels the next scan too');
    win.child = null;

    // A drive that fails, with a self-test that runs while somebody looks.
    const labels = (w, out = []) => {
        if (w instanceof Gtk.Label && w.get_mapped()) out.push(w.label);
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) labels(c, out);
        return out;
    };
    const until = async (done, name) => {
        for (let i = 0; i < 400; i++) { if (done()) { check(true, name); return; } await wait(20); }
        throw new Error(`${name}: ${labels(page2)}`);
    };
    const health = { warnings: ['spare'], used: 96, spare: 3, spareLimit: 5, temperature: 41, hot: 80, hours: 900, written: 9e12, read: 1e12,
        errors: 0, badSectors: 0, test: 'success', left: -1, values: [{ name: 'Busy', value: '4 minutes' }] };
    const asked = [];
    const drives = {
        verdict,
        read: async (path) => (path === '/' ? [{ name: 'nvme0n1', model: 'Fake SSD', size: 5e11, bus: 'nvme', rotational: false, service: true, health: { ...health },
            trim: { state: 'weekly', timer: { exists: true, on: true, last: 1, next: 2 }, layer: null, bytes: 0 } }] : []),
        startTest: async (d, type) => { asked.push(type); health.test = 'inprogress'; health.left = 70; },
        stopTest: async () => { asked.push('stop'); health.test = 'aborted'; health.left = -1; },
        trimNow: async () => { asked.push('trim'); throw new Error('GDBus.Error:org.freedesktop.DBus.Error.AccessDenied: dismissed'); },
    };
    const errors = [];
    const page2 = buildStorage({ onTeardown: fn => { teardown = fn; }, openPage: () => {}, oops: (m) => errors.push(m) }, {
        ...io, load: async () => ({ time: 1, done: true, categories: {} }),
        async command(stop, [mode]) { return mode === 'list' ? [{ id: 1, path: '/', kind: 'xfs', remote: false }] : { total: 1000, free: 400 }; },
    }, drives);
    win.child = page2;
    const text = (t) => labels(page2).some(l => l.includes(t));
    await until(() => text('This drive can fail'), 'The list names a drive that can fail');
    const driveRow = (w) => {
        if (w instanceof Gtk.Button && w.tooltip_text?.startsWith('Health')) return w;
        for (let c = w.get_first_child(); c; c = c.get_next_sibling()) { const hit = driveRow(c); if (hit) return hit; }
        return null;
    };
    driveRow(page2).emit('clicked');
    await until(() => text('Save your files now') && text('almost out of spare') && text('4%'), 'The drive page says why');
    find(page2, 'Start').emit('clicked');
    await until(() => text('30% done') && !text('Short test'), 'A running self-test shows its progress');
    find(page2, 'Stop').emit('clicked');
    await until(() => text('stopped before it finished') && text('Short test'), 'A self-test can be stopped');
    find(page2, 'Trim').emit('clicked');
    await until(() => asked.includes('trim') && find(page2, 'Trim')?.sensitive, 'Closing the password question is not an error');
    check(asked.join() === 'short,stop,trim' && errors.length === 0, 'Each button does one thing');
    find(page2, 'Storage').emit('clicked');
    check(text('This drive can fail') && !text('Self-test'), 'Back to the list');
    teardown();

    // The /tmp card: nothing changes before the yes, and only what was asked for.
    const ran = [];
    let next = { kind: 'drive', path: '/mnt/x/tmp' }, by = 'fstab', refuse = null;
    const tmpIo = async (args) => {
        if (args[0] !== 'status') {
            ran.push(args.join(' '));
            if (refuse) return { ok: false, stderr: refuse };
            if (args[1] === 'memory') [next, by] = [{ kind: 'memory', percent: Number(args[2]) }, 'workspace'];
            return { ok: true, stdout: '' };
        }
        return { ok: true, stdout: JSON.stringify({ now: { kind: 'drive', path: '/mnt/x/tmp' }, next, by, restart: by === 'workspace', clean: 10,
            space: { total: 100, free: 40 }, drives: [{ path: '/mnt/x', problem: null }], rule: { age: '10d', file: '/usr/lib/tmpfiles.d/tmp.conf' }, ownRule: false }) };
    };
    const page3 = buildStorage({ onTeardown: fn => { teardown = fn; }, openPage: () => {}, getWindow: () => win, oops: (m) => errors.push(m) }, {
        ...io, load: async () => ({ time: 1, done: true, categories: {} }),
        async command(stop, [mode]) { return mode === 'list' ? [] : { total: 1000, free: 400 }; },
    }, drives, tmpIo);
    win.child = page3;
    const says = (t) => labels(page3).some(l => l.includes(t));
    const drop = (title) => {
        const walk = (w) => {
            if (w._dropdown && labels(w).includes(title)) return w._dropdown;
            for (let c = w.get_first_child(); c; c = c.get_next_sibling()) { const hit = walk(c); if (hit) return hit; }
            return null;
        };
        return walk(page3);
    };
    const answer = (name) => {
        for (const top of Gtk.Window.list_toplevels()) { const b = top !== win && find(top, name); if (b) return b.emit('clicked'); }
        throw new Error(`no ${name}`);
    };
    const asks = () => Gtk.Window.list_toplevels().some((top) => top !== win && top.get_mapped() && find(top, 'Move'));
    await until(() => says('A line in /etc/fstab sets this'), 'The card says where /tmp is and who decided');
    check(drop('Where it is').selected_item.string === 'On /mnt/x', 'The present drive is the chosen one');
    drop('Where it is').selected = 1;
    await until(asks, 'A move asks first');
    answer('Cancel');
    await until(() => !asks() && drop('Where it is').selected === 2, 'No keeps the old choice');
    check(!ran.length, 'No changes nothing');
    drop('Where it is').selected = 1;
    await until(asks, 'A move asks again');
    answer('Move');
    await until(() => says('Restart to finish'), 'A move says that it needs a restart');
    drop('Delete old files').selected = 4;
    await until(() => ran.length === 2, 'A cleaning time is saved');
    check(ran.join() === 'place memory 50,clean never', `Only what was asked for: ${ran}`);
    refuse = 'Error executing command as another user: Request dismissed';
    await until(() => drop('Delete old files')?.is_sensitive() && drop('Delete old files').selected === 2, 'The card shows what the computer says');
    drop('Delete old files').selected = 0;
    await until(() => ran.length === 3 && drop('Delete old files').selected === 2, 'Closing the password question puts the choice back');
    check(!errors.length, 'and is not an error');
    teardown();
    win.destroy();
}
