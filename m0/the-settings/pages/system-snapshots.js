// Btrfs snapshots of the system with snapper. Workspace's own restore points, which
// keep only the desktop's settings, are on the Shell profiles page.

import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { page, dim, addRow, clearCard, readFile } from '../lib/widgets.js';
import * as Snap from '../lib/security/snapper.js';
import { errorName, explainError, readUnit, setUnit, watchUnits } from '../lib/security/units.js';
import {
    commandRow, liveSwitch, missingTool, plain, refresher, section, talkingRow, workButton,
} from '../lib/security/rows.js';

const WHAT = 'Snapper takes and manages snapshots of a Btrfs disk.';
const when = (seconds) => GLib.DateTime.new_from_unix_local(seconds)?.format('%e %b %Y, %H:%M').trim() || '';

const CALL = { '/': 'System', [GLib.get_home_dir()]: 'Home folder', '/home': 'Home folders' };
const label = (config) => (CALL[config.subvolume] ? CALL[config.subvolume] : plain(config.subvolume));
const PERIOD = { hourly: 'hour', daily: 'day', weekly: 'week', monthly: 'month', yearly: 'year' };

/** What the limits of a configuration keep, as a sentence. */
export function describeLimits(config) {
    const kept = config.limits.map(([unit, n]) => `${n} from the last ${PERIOD[unit]}s`);
    const parts = [];
    if (config.timelineCleanup && kept.length) parts.push(`Of the hourly snapshots it keeps ${kept.join(', ')}.`);
    if (config.numberCleanup && config.numberLimit) parts.push(`Of the others it keeps the newest ${config.numberLimit}.`);
    return parts.length ? parts.join(' ') : 'No limit is set, so old snapshots stay until somebody deletes them.';
}

const describe = (s) => (s.description === 'timeline' ? 'Hourly snapshot'
    : s.description ? plain(s.description).slice(0, 120) : 'Without a description');

/** The card of one snapper configuration. */
function configCard(config, system, refresh) {
    const g = section(`${label(config)} snapshots`, config.subvolume === '/' ? 'These keep the system and its programs. A home folder on its own volume is not in them.'
        : `These keep the files in ${plain(config.subvolume)}.`);
    const newest = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    const name = new Gtk.Entry({ placeholder_text: 'Name (optional)', max_length: 80, width_chars: 16 });
    const create = talkingRow('Create a snapshot now', null, new Gtk.Box({ spacing: 6 }));
    const go = workButton('Create', () => create, async () => {
        await Snap.createSnapshot(system, config.name, name.get_text().trim() || 'Created in Settings');
        name.set_text('');
        refresh();
    }, { suggested: true });
    const controls = create.get_last_child();
    controls.append(name);
    controls.append(go);

    g.show = (next, state) => {
        clearCard(g._card);
        if (state.denied) {
            addRow(g._card, commandRow('Give yourself access',
                'Only the administrator can see and create these snapshots now. This command adds your account. After that you can also delete snapshots without a password.',
                Snap.accessCommand(next, GLib.get_user_name())));
        } else if (state.problem) {
            addRow(g._card, talkingRow('The snapshots could not be read', state.problem));
        } else {
            create.tell(next.numberCleanup && next.numberLimit
                ? `It stays until there are ${next.numberLimit} newer ones.` : 'It stays until somebody deletes it.');
            addRow(g._card, create);
            clearCard(newest);
            for (const s of state.newest) {
                addRow(newest, talkingRow(describe(s),
                    `${when(s.date)} · number ${s.num}${s.type && s.type !== 'single' ? `, ${s.type}` : ''}`));
            }
            if (!state.newest.length) addRow(newest, talkingRow('There are no snapshots yet', null));
            else if (state.total > state.newest.length)
                addRow(newest, talkingRow(`${state.total - state.newest.length} older snapshots`, 'Only the newest are listed here.'));
            addRow(g._card, newest);
        }
        addRow(g._card, talkingRow('What is kept', describeLimits(next)));
    };
    return g;
}

function build(ctx) {
    const { widget, box } = page('System snapshots',
        'A snapshot remembers how all files on a disk were at one moment. It helps after a bad update or a deleted file. It is on the same disk, so it is not a backup.');
    const { system } = Gio.DBus;
    const mounts = ctx.mountinfo ?? readFile('/proc/self/mountinfo');
    const places = [['root', '/'], ['home', GLib.get_home_dir()]]
        .map(([name, path]) => ({ name, path, fs: Snap.fileSystemOf(path, mounts) }));
    const btrfs = places.filter((p) => p.fs.type === 'btrfs');

    const support = section('Can this computer do it', 'Snapshots need the file system Btrfs.');
    for (const p of places) {
        addRow(support._card, talkingRow(p.path === '/' ? 'System' : 'Home folder', p.fs.type === 'btrfs'
            ? 'Yes, it is on Btrfs.' : `No, it is on ${plain(p.fs.type || 'an unknown file system')}. This can only change with a new installation.`));
    }
    box.append(support);
    if (btrfs.length) addSnapper(ctx, box, system, btrfs);

    const other = section('Good to know', 'What this page does not do.');
    addRow(other._card, talkingRow('Going back to a snapshot', 'Settings does not do this. On openSUSE, choose a read-only snapshot in the boot menu. '
        + 'On other systems, some boot menus list snapshots too, and the program Btrfs Assistant can restore them.'));
    addRow(other._card, talkingRow('Restore points of Workspace', 'Workspace also saves its own settings, such as your bars, screens and theme. '
        + 'That is separate and works on every file system. You find it under Shell profiles.'));
    box.append(other);
    return widget;
}

function addSnapper(ctx, box, system, btrfs) {
    const auto = section('Automatic snapshots', 'Protects against changes you notice too late.');
    auto.set_visible(false);
    const cards = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14, visible: false });
    const reading = dim('Checking snapper…');
    for (const w of [reading, auto, cards]) box.append(w);

    const timer = (title, unit) => liveSwitch(title, 'Reading…',
        (want) => setUnit(system, unit, want).finally(reader.ask));
    const timeline = timer('Take a snapshot every hour', Snap.TIMELINE_TIMER);
    const cleanup = timer('Remove old snapshots', Snap.CLEANUP_TIMER);
    const shown = new Map();
    let autoKey = '';
    const autoRows = (key, list) => {
        auto.set_visible(true);
        if (key === autoKey) return;
        autoKey = key;
        clearCard(auto._card);
        for (const r of list()) addRow(auto._card, r);
    };

    const readSnapshots = async (config) => {
        try { return { ...await Snap.listSnapshots(system, config.name) }; } catch (e) {
            return /no_permissions/.test(errorName(e)) ? { denied: true } : { problem: explainError(e) };
        }
    };

    const reader = refresher(ctx, reading, async (closed) => {
        let configs = null;
        let problem = '';
        if (GLib.find_program_in_path('snapper')) {
            try { configs = await Snap.listConfigs(system); } catch (e) { problem = explainError(e); }
        }
        const [takes, removes] = await Promise.all([
            readUnit(system, Snap.TIMELINE_TIMER), readUnit(system, Snap.CLEANUP_TIMER),
        ]);
        const states = await Promise.all((configs || []).map(readSnapshots));
        if (closed()) return;
        if (!configs) {
            autoRows(`none ${problem}`, () => [problem
                ? talkingRow('Snapper does not answer', problem) : missingTool('Snapper', WHAT, 'snapper')]);
            return;
        }

        const uncovered = btrfs.filter((p) => !configs.some((c) => c.subvolume === p.fs.point || c.subvolume === p.path))
            .filter((p, i, all) => all.findIndex((o) => o.fs.point === p.fs.point) === i);
        const noTimeline = configs.filter((c) => !c.timeline);
        const anyTimeline = noTimeline.length < configs.length;
        autoRows(JSON.stringify([configs.length > 0, uncovered.map((p) => p.name), noTimeline.map((c) => c.name)]), () => [
            ...(configs.length ? [timeline, ...noTimeline.map((c) => commandRow(`Include: ${label(c)}`,
                `Hourly snapshots are off for ${plain(c.subvolume)} in snapper's own settings. This command turns them on there:`,
                Snap.timelineCommand(c))), cleanup] : []),
            ...uncovered.map((p) => commandRow(`Set up: ${p.path === '/' ? 'System' : 'Home folder'}`,
                `Snapper does not know ${plain(p.fs.point)} yet. This command adds it:`, Snap.createConfigCommand(p.name, p.fs.point))),
        ]);
        timeline.set({
            on: takes.active && anyTimeline,
            usable: takes.exists && anyTimeline,
            text: !takes.exists ? 'This snapper package has no timer for it.'
                : !anyTimeline ? 'Off. Run the command below first.'
                    : takes.active ? 'On.' : 'Off. Only updates and you create snapshots.',
        });
        cleanup.set({
            on: removes.active,
            usable: removes.exists,
            text: !removes.exists ? 'This snapper package has no timer for it.'
                : removes.active ? 'On. It follows the limits shown below.' : 'Off. Snapshots add up and can fill the disk.',
        });

        for (const [i, config] of configs.entries()) {
            if (!shown.has(config.name)) {
                const card = configCard(config, system, reader.ask);
                shown.set(config.name, { card, key: '' });
                cards.append(card);
            }
            const entry = shown.get(config.name);
            const key = JSON.stringify([config, states[i]]);
            if (key !== entry.key) entry.card.show(config, states[i]);
            entry.key = key;
        }
        cards.set_visible(configs.length > 0);
        for (const [gone, { card }] of [...shown]) {
            if (configs.some((c) => c.name === gone)) continue;
            cards.remove(card);
            shown.delete(gone);
        }
    });

    const stops = [
        watchUnits(system, [Snap.TIMELINE_TIMER, Snap.CLEANUP_TIMER], reader.ask),
        Snap.watchSnapshots(system, reader.ask),
    ];
    ctx.onTeardown(() => stops.forEach((stop) => stop()));
    reader.run();
}

export default {
    id: 'system-snapshots',
    title: 'System snapshots',
    icon: 'document-open-recent-symbolic',
    group: 'Security',
    keywords: ['snapshot', 'btrfs', 'snapper', 'restore', 'rollback', 'backup', 'security'],
    sections: [
        { title: 'Take a snapshot every hour', keywords: ['timeline', 'automatic', 'snapper'] },
        { title: 'Create a snapshot now', keywords: ['btrfs', 'manual'] },
        { title: 'Remove old snapshots', keywords: ['cleanup', 'limit', 'space'] },
        { title: 'Going back to a snapshot', keywords: ['restore', 'rollback', 'undo'] },
    ],
    build,
};
