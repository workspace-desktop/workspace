import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { dim, group, addRow, clearCard, readFile } from '../lib/widgets.js';
import * as Snap from '../lib/security/snapper.js';
import { errorName, explainError, watchUnits } from '../lib/security/units.js';
import {
    commandRow, missingTool, plain, refresher, talkingRow, workButton,
} from '../lib/security/rows.js';

const WHAT = 'Snapper saves earlier versions of your system files on Btrfs.';
const when = (seconds) => GLib.DateTime.new_from_unix_local(seconds)?.format('%e %b %Y, %H:%M').trim() || '';

const CALL = { '/': 'System', [GLib.get_home_dir()]: 'Home folder', '/home': 'Home folders' };
const label = (config) => (CALL[config.subvolume] ? CALL[config.subvolume] : plain(config.subvolume));
const describeLimits = (config, schedule, hook) => {
    if (config.cleanupOff) return 'Snapper has no automatic limits for these snapshots. They can fill the disk.';
    if (config.name === 'root' && config.subvolume === '/' && (hook || schedule.boot) && !config.numberCleanup) {
        const source = hook && schedule.boot ? 'updates and startup' : hook ? 'updates' : 'startup';
        return `Snapper does not automatically remove old snapshots from ${source}. They can fill the disk.`;
    }
    if (config.timeline && !config.timelineCleanup)
        return 'Snapper does not clean up scheduled snapshots. They can fill the disk.';
    const { cleanup } = schedule;
    const parts = [cleanup ? 'Snapper removes old snapshots automatically.'
        : cleanup === false ? 'The Snapper cleanup timer is inactive.' : 'Settings could not check the cleanup timer.'];
    if (config.timeline && config.timelineCleanup && config.limits.length)
        parts.push(`The schedule keeps ${config.limits.map(([unit, n]) => `${n} ${unit}`).join(', ')}.`);
    if (config.numberCleanup && config.numberLimit) {
        const important = config.importantLimit ? ` and up to ${config.importantLimit} marked important` : '';
        parts.push(`Snapper aims to keep ${config.numberLimit} recent snapshots${important}.`);
    }
    return parts.join(' ');
};

const describe = (s, hourly) => (s.description === 'timeline' ? (hourly ? 'Hourly snapshot' : 'Scheduled snapshot')
    : s.description ? plain(s.description).slice(0, 120) : 'Without a description');

function configCard(config, system, refresh, launch) {
    const g = group(config.subvolume === '/' ? 'Snapper' : `${label(config)} snapshots`);
    const newest = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
    let create;
    const createRow = () => {
        const name = new Gtk.Entry({ placeholder_text: 'Name (optional)', max_length: 80, width_chars: 16 });
        const row = talkingRow('Create a snapshot now', null, new Gtk.Box({ spacing: 6 }));
        const go = workButton('Create', () => row, async () => {
            await Snap.createSnapshot(system, config.name, name.get_text().trim() || 'Created in Settings');
            name.set_text('');
            refresh();
        }, { suggested: true });
        const controls = row.get_last_child();
        controls.append(name);
        controls.append(go);
        return row;
    };

    g.show = (next, state, schedule, optional, tools) => {
        clearCard(g._card);
        if (next.timeline && schedule.timeline) {
            addRow(g._card, talkingRow('Automatic snapshots', schedule.hourly
                ? 'Snapper takes a snapshot every hour.' : 'Snapper follows the system timer.'));
        }
        addRow(g._card, talkingRow('Cleanup limits', describeLimits(next, schedule, tools.hook)));
        if (state.denied) {
            const note = 'Settings can show the cleanup limits. You need administrator permission to see the list.';
            if (tools.manager) {
                addRow(g._card, appRow('View snapshots', note, tools.manager, launch));
            } else if (tools.listOnce && /^[a-zA-Z0-9_.-]+$/.test(next.name)) {
                addRow(g._card, commandRow('View snapshots', `${note} Run this in a terminal to see the list once.`,
                    `/usr/bin/pkexec /usr/bin/snapper -c ${GLib.shell_quote(next.name)} list`));
            } else {
                addRow(g._card, talkingRow('View snapshots', `${note} Ask an administrator to show you the list.`));
            }
        } else if (state.problem) {
            addRow(g._card, talkingRow('The snapshots could not be read', state.problem));
        } else {
            create ??= createRow();
            create.tell(next.numberCleanup ? 'Snapper may remove this snapshot during cleanup.' : '');
            addRow(g._card, create);
            clearCard(newest);
            for (const s of state.newest) {
                addRow(newest, talkingRow(describe(s, schedule.hourly),
                    `${when(s.date)} · number ${s.num}${s.type && s.type !== 'single' ? `, ${s.type}` : ''}`));
            }
            if (!state.newest.length) addRow(newest, talkingRow('There are no snapshots yet', null));
            else if (state.total > state.newest.length)
                addRow(newest, talkingRow(`${state.total - state.newest.length} older snapshots`, 'Only the newest are listed here.'));
            addRow(g._card, newest);
        }
        if (optional) {
            const extra = new Gtk.Expander({ label: 'Optional hourly snapshots' });
            extra.add_css_class('settings-row');
            const enable = 'sudo systemctl enable --now snapper-timeline.timer';
            extra.set_child(commandRow('Take a snapshot every hour',
                'Snapshots keep old versions of changed files. Frequent changes can use more disk space.',
                next.timeline ? enable : `sudo snapper -c 'root' set-config TIMELINE_CREATE=yes && ${enable}`));
            addRow(g._card, extra);
        }
    };
    return g;
}

async function launchApp(app) {
    // Use the system entry even if the user's applications folder has the same ID.
    const DesktopAppInfo = (await import('gi://GioUnix').catch(() => null))?.default.DesktopAppInfo ?? Gio.DesktopAppInfo;
    const info = DesktopAppInfo.new_from_filename(app.path);
    if (!info) throw new Error(`Could not open ${app.name}.`);
    const { spawnOnCore } = await import('../../workspace-launcher/apps.js');
    spawnOnCore(info);
}

function appRow(title, note, app, launch) {
    const row = talkingRow(title, note, app ? workButton(`Open ${app.name}`, () => row, () => launch(app)) : null);
    return row;
}

function otherTools(tools, schedule, launch) {
    const rows = [];
    if (tools.timeshift) {
        const { config, app } = tools.timeshift;
        const join = (list) => list.length < 2 ? list.join('') : `${list.slice(0, -1).join(', ')} and ${list.at(-1)}`;
        const jobs = schedule.timeshift;
        const interval = (key) => key === 'boot' ? 'at startup' : key;
        const times = join(jobs.map(([key]) => interval(key)));
        const counts = join(jobs.filter(([, count]) => count !== null).map(([key, count]) => `${count} ${interval(key)}`));
        let summary = 'Settings found a Timeshift configuration but could not read its schedule.';
        if (config) {
            summary = times ? `Timeshift is set to take ${config.mode} snapshots ${times}.`
                : `Timeshift is set up in ${config.mode} mode.`;
            if (jobs.length < config.schedule.length)
                summary += times ? ' Only part of the schedule is running.' : ' The schedule is not running.';
        }
        rows.push(appRow(summary, 'To go back, select a snapshot in Timeshift and choose Restore.', app, launch));
        if (counts) rows.push(talkingRow('Cleanup limits', `Timeshift is set to keep ${counts}.`));
    }
    if (tools.yabsnap || schedule.yabsnap) {
        const times = [];
        if (tools.yabsnap?.updates) times.push('before package changes');
        if (tools.yabsnap?.scheduled && schedule.yabsnap) times.push('on a schedule');
        rows.push(talkingRow(times.length ? `Yabsnap takes snapshots ${times.join(' and ')}.` : 'Yabsnap manages snapshots.',
            'Yabsnap keeps snapshots according to the limits for each folder. Review the steps in yabsnap rollback before you confirm.'));
    }
    if (tools.btrbk || schedule.btrbk || tools.btrbkCron) {
        const status = schedule.btrbk ? 'The btrbk timer runs automatically.'
            : tools.btrbkCron ? 'A cron job schedules btrbk.' : 'Settings found a btrbk configuration.';
        rows.push(talkingRow(status, 'btrbk has separate cleanup rules for snapshots and backups. Use btrbk list to find a copy to restore.'));
    }
    return rows;
}

function overview(intro, details, configs, states, tools, schedule, places, problem, options) {
    const { launch = launchApp, family, name = GLib.get_os_info('PRETTY_NAME') } = options;
    const root = configs.find((c) => c.subvolume === '/');
    const standard = root?.name === 'root';
    const hook = standard && tools.hook;
    const others = otherTools(tools, schedule, launch);
    const btrfs = places.filter((p) => p.fs.type === 'btrfs');
    const add = (row) => addRow(intro._card, row);
    if (hook) {
        add(talkingRow(`${plain(name || 'This system')} takes snapshots before and after package updates.`,
            `${hook} asks Snapper to save both versions.`));
    } else if (root && !(root.timeline && schedule.timeline)) {
        add(talkingRow('Snapper is set up for the system.', 'It saves the files on the root subvolume.'));
    }
    if (standard && schedule.boot) add(talkingRow('Snapper takes a snapshot at startup.'));
    for (const row of others) add(row);
    if (problem) add(talkingRow('Settings could not read the Snapper configuration', problem));
    if (!configs.length && !others.length && !problem) {
        if (places[0].fs.type !== 'btrfs') {
            for (const p of places) {
                if (p.fs.type !== 'btrfs') add(talkingRow(p.path === '/' ? 'System' : 'Home folder',
                    `Btrfs snapshots are unavailable on ${plain(p.fs.type || 'this file system')}.`));
            }
        } else if (!tools.snapper) {
            add(missingTool('Set up system snapshots', WHAT, 'snapper', family));
        } else {
            add(commandRow('Set up system snapshots', 'Snapper has no configuration yet. Run this in a terminal to add one.',
                Snap.createConfigCommand('root', '/')));
        }
    }

    const restore = group('Going back to a snapshot');
    const explain = (text) => addRow(restore._card, text);
    if (root && tools.manager && !states[configs.indexOf(root)]?.denied)
        explain(appRow('Manage snapshots', 'Compare versions or recover files.', tools.manager, launch));
    if (root && (schedule.limine || tools.restore)) {
        const note = schedule.limine ? 'Choose a snapshot in the Limine boot menu to try it. ' : '';
        explain(appRow('Limine', note + (tools.restore ? 'Open Limine Restore and confirm which snapshot to keep.'
            : 'Starting a snapshot does not replace your system.'), tools.restore, launch));
    }
    if (root && tools.suse)
        explain(talkingRow('GRUB', 'Start a read-only snapshot from the boot menu. To keep it, use Snapper rollback and restart.'));
    else if (schedule.grub && (root || tools.timeshift?.config?.mode === 'Btrfs' || tools.yabsnap))
        explain(talkingRow('GRUB', (schedule.grub === 'active' ? 'grub-btrfs updates the boot menu. ' : 'grub-btrfs can add snapshots to the boot menu. ')
            + 'Starting a snapshot lets you try it before you restore it.'));
    if (root && !restore._card.get_first_child()) {
        const manager = tools.manager?.name || 'Snapper';
        explain(talkingRow('Recover files', `Use ${manager} to compare a snapshot with the current files and undo selected changes.`));
    }
    if (restore._card.get_first_child()) details.append(restore);

    const home = btrfs.find((p) => p.name === 'home' && p.fs.point !== '/');
    if (!problem && !others.length && home && !configs.some((c) =>
        c.name === 'home' || [home.fs.point, home.path, home.fs.path].includes(c.subvolume))) {
        const extra = new Gtk.Expander({ label: 'Home folder' });
        extra.connect('notify::expanded', () => {
            if (extra.expanded && !extra.get_child()) {
                extra.set_child(tools.snapper ? commandRow('Set up home snapshots', 'Your home folder is on a separate Btrfs mount.',
                    Snap.createConfigCommand('home', home.fs.point)) : missingTool('Set up home snapshots', WHAT, 'snapper', family));
            }
        });
        details.append(extra);
    }
    return standard && !hook && !others.length && !schedule.boot && schedule.optional && schedule.hourly
        && schedule.cleanup && root.timelineCleanup && root.limits.length && configs.length === 1;
}

export function mount(ctx, widget, box) {
    const options = ctx.snapshots || {};
    const mounts = ctx.mountinfo ?? readFile('/proc/self/mountinfo');
    const places = [['root', '/'], ['home', GLib.get_home_dir()]]
        .map(([name, path]) => ({ name, path, fs: Snap.fileSystemOf(path, mounts) }));
    const btrfs = places.some((p) => p.fs.type === 'btrfs');
    const reading = dim('Checking for snapshots…');
    const intro = group(null);
    const details = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
    const cards = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
    const note = dim(btrfs ? 'Btrfs snapshots stay on the same disk. They skip nested subvolumes. Keep a separate backup.'
        : 'You can still save Workspace settings under Shell profiles.');
    for (const w of [reading, intro, cards, details, note]) {
        w.visible = w === reading;
        box.append(w);
    }

    const shown = new Map();
    const stops = [];
    // Settings keeps pages alive in a stack. Recheck installed tools on return.
    let tools;
    let visit = 0;
    let system;
    let previous = '';
    let optional = false;
    const reader = refresher(ctx, reading, async (closed) => {
        if (!widget.get_mapped()) return;
        if (!tools) {
            const mine = visit;
            const found = await Snap.discover(btrfs, options.root);
            if (closed() || !widget.get_mapped() || mine !== visit) return;
            tools = found;
            if (tools.units?.length) {
                system = Gio.DBus.system;
                stops.push(watchUnits(system, tools.units, reader.ask));
                if (tools.snapper) stops.push(Snap.watchSnapshots(system, reader.ask));
            }
        }
        let problem = '';
        const [configs, schedule] = await Promise.all([
            tools.snapper ? Snap.listConfigs(system).catch((e) => { problem = explainError(e); return []; }) : [],
            Snap.schedules(system, tools),
        ]);
        if (closed() || !tools) return;
        const states = await Promise.all(configs.map((c) => Snap.listSnapshots(system, c.name).catch((e) =>
            /no_permissions|AccessDenied/.test(errorName(e)) ? { denied: true } : { problem: explainError(e) })));
        if (closed() || !tools) return;
        const key = JSON.stringify([tools, configs, schedule, problem, states.map((s) => s.denied)]);
        if (key !== previous) {
            clearCard(intro._card);
            clearCard(details);
            optional = overview(intro, details, configs, states, tools, schedule, places, problem, options);
            intro.visible = !!intro._card.get_first_child();
            details.visible = !!details.get_first_child();
            cards.visible = !!configs.length;
            note.visible = !tools.timeshift || !!configs.length || tools.timeshift.config?.mode === 'Btrfs';
            previous = key;
        }
        for (const [i, config] of configs.entries()) {
            if (!shown.has(config.name)) {
                const card = configCard(config, system, reader.ask, options.launch || launchApp);
                shown.set(config.name, { card, key: '' });
                cards.append(card);
            }
            const entry = shown.get(config.name);
            const cardKey = JSON.stringify([config, states[i], schedule, optional, tools.manager, tools.listOnce, tools.hook]);
            if (cardKey !== entry.key) entry.card.show(config, states[i], schedule, optional, tools);
            entry.key = cardKey;
        }
        for (const [gone, { card }] of shown) {
            if (configs.some((c) => c.name === gone)) continue;
            cards.remove(card);
            shown.delete(gone);
        }
    });
    const stop = () => {
        for (const unsubscribe of stops.splice(0)) unsubscribe();
        tools = null;
        visit++;
    };
    const map = widget.connect('map', () => reader.run());
    const unmap = widget.connect('unmap', stop);
    ctx.onTeardown(() => {
        widget.disconnect(map);
        widget.disconnect(unmap);
        stop();
    });
    if (widget.get_mapped()) reader.run();
}
