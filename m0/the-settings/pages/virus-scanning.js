// Virus scanning with ClamAV: its definitions, scans now and on a schedule, what a
// scan found, and watching folders all the time. The finds are in virus-finds.js and
// the watching is in virus-monitoring.js.

import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

import { page, group, dim, addRow, clearCard, comboRow } from '../lib/widgets.js';
import * as Clam from '../lib/security/clamav.js';
import * as Scan from '../lib/security/scan.js';
import * as Service from '../lib/security/scan-service.js';
import { installCommand } from '../lib/security/distro.js';
import { setUnit, watchUnits } from '../lib/security/units.js';
import {
    commandRow, fileRow, liveSwitch, missingTool, pickFolder, refresher, section, talkingRow, workButton,
} from '../lib/security/rows.js';
import { findsSection } from './virus-finds.js';
import { monitoringSection } from './virus-monitoring.js';

const WHAT = 'ClamAV compares files with a list of known viruses.';

const when = (seconds) => GLib.DateTime.new_from_unix_local(seconds)?.format('%e %b, %H:%M').trim() || '';
const files = (n) => (n === 1 ? '1 file' : `${n.toLocaleString('en-US')} files`);

/** One sentence on a finished scan. */
export function describeResult(r) {
    if (!r) return 'No scan has run yet.';
    const at = when(r.finished);
    if (r.state === 'failed') return `The scan on ${at} did not finish. ${r.error}`;
    if (r.state === 'cancelled') return `You stopped the scan on ${at} after ${files(r.scanned)}.`;
    const parts = [`Last scan on ${at}: ${files(r.scanned)}, ${r.found ? `${r.found} reported` : 'nothing found'}.`];
    if (r.unreadable) parts.push(`${files(r.unreadable)} could not be read.`);
    if (r.oddNames) parts.push(`${files(r.oddNames)} with a line break in the name ${r.oddNames === 1 ? 'was' : 'were'} skipped, which is unusual.`);
    return parts.join(' ');
}

function definitionsRow() {
    const r = talkingRow('Virus definitions', 'Reading…');
    r.show = (defs, updates) => {
        const advice = !updates ? 'A newer list needs the update service.'
            : updates.active ? 'Automatic updates are on, so check your internet connection.' : 'Turn on automatic updates.';
        if (!defs) {
            r.tell(`There are none yet, so a scan cannot run. ${!updates ? 'They come with the update service.' : updates.active ? 'The first download takes a few minutes.' : advice}`);
            r.say('');
            return;
        }
        const age = Clam.definitionsAge(defs);
        r.tell(`The list of known viruses is ${age.text}. Made on ${when(defs.built)}, version ${defs.version}.`);
        r.say(age.old ? `This is too old to know new viruses. ${advice}` : '');
    };
    return r;
}

function scanRow(session, ctx) {
    const bar = new Gtk.ProgressBar({ visible: false, margin_top: 6 });
    const buttons = new Gtk.Box({ spacing: 6 });
    const r = talkingRow('Scan for viruses', ' ', buttons);
    r._subtitle.get_parent().append(bar);
    let scheduled = false;
    const scanNow = workButton('Scan now', () => r, () => Service.startScan(session), { suggested: true });
    const other = workButton('Scan a folder…', () => r, async () => {
        const folder = await pickFolder(ctx.getWindow(), 'Folder or USB disk to scan');
        if (!folder) return;
        if (!Scan.cleanFolders([folder]).length) throw new Error('The name of this folder has characters the scanner cannot take.');
        await Service.startScan(session, [folder]);
    });
    const stop = workButton('Stop', () => r, () => Service.cancelScan(session, scheduled));
    for (const b of [other, scanNow, stop]) buttons.append(b);

    r.show = ({ running, progress, result, installed, definitions }) => {
        scheduled = !!progress?.scheduled;
        stop.set_visible(running);
        scanNow.set_visible(!running);
        other.set_visible(!running);
        bar.set_visible(running);
        const able = installed && !!definitions;
        if (scanNow._able !== able) {
            scanNow._able = able;
            scanNow.set_sensitive(able);
            other.set_sensitive(able);
        }
        if (!running) {
            const crashed = progress && progress.started > (result?.finished || 0);
            r.tell(!able ? 'A scan needs the virus definitions first.'
                : crashed ? 'The last scan ended before it was done. Start it again.' : describeResult(result));
            return;
        }
        r.say('');
        if (!progress || progress.state === 'counting') {
            r.tell('Counting the files…');
            bar.set_fraction(0);
            return;
        }
        const of = Math.max(progress.total, progress.scanned);
        bar.set_fraction(of ? progress.scanned / of : 0);
        const loading = progress.engine === 'program' && !progress.scanned ? ' Loading the definitions first.' : '';
        r.tell(`${progress.scanned.toLocaleString('en-US')} of ${files(of)} checked, ${progress.found} reported.${loading}`);
    };
    return r;
}

/** An editable list of folders. `get` and `set` read and write one part of the choice. */
function folderList(title, explanation, addLabel, ctx, get, set, { keepOne = false } = {}) {
    const g = section(title, explanation);
    const render = () => {
        clearCard(g._card);
        const list = get();
        for (const folder of list) {
            const only = keepOne && list.length === 1;
            const remove = new Gtk.Button({ icon_name: 'list-remove-symbolic', sensitive: !only, tooltip_text: 'Remove from this list' });
            const r = fileRow(folder, only ? 'A scan needs at least one folder, so this one stays.' : null, [remove]);
            remove.connect('clicked', () => change(get().filter((f) => f !== folder), r));
            addRow(g._card, r);
        }
        const add = new Gtk.Button({ label: addLabel });
        const r = talkingRow(list.length ? 'Add another folder' : 'No folder is left out', null, add);
        add.connect('clicked', async () => {
            const folder = await pickFolder(ctx.getWindow(), title);
            if (!folder) return;
            if (!Scan.cleanFolders([folder]).length) r.say('The name of this folder has characters the scanner cannot take.');
            else change([...get(), folder], r);
        });
        addRow(g._card, r);
    };
    const change = (list, r) => {
        try {
            set(list);
            render();
        } catch (e) {
            r.say(`The list could not be saved: ${e.message}`);
        }
    };
    render();
    return g;
}

function scheduleRow(session, refresh) {
    let current = 0;
    let syncing = false;
    const r = comboRow('Scan on a schedule', ' ', ['Off', 'Every day', 'Every week'], 0, async (idx, dd) => {
        if (syncing || idx === current) return;
        const want = idx;
        r.show(null);
        dd.set_sensitive(false);
        let problem = '';
        try { await Service.setSchedule(session, Service.SCHEDULES[want]); } catch (e) { problem = ` It could not be changed: ${e.message}`; }
        dd.set_sensitive(true);
        r._problemText = problem;
        refresh();
    });
    r.show = (s) => {
        if (s) current = Service.SCHEDULES.indexOf(s.schedule);
        syncing = true;
        r._dropdown.set_selected(current);
        syncing = false;
        const text = current === 0 ? 'Scans the folders below by itself.'
            : `${s?.next ? `Next scan on ${when(s.next)}. ` : ''}Runs slowly in the background while you are signed in, and not on battery. A missed scan runs at the next sign-in.`;
        r._subtitle.set_label(`${text}${r._problemText || ''}`);
    };
    return r;
}

function build(ctx) {
    const { widget, box } = page('Virus scanning',
        'Finds known viruses in files, for example in downloads and mail attachments. Few viruses target Linux, but an infected file can still reach you or people you send it to.');
    const { system, session } = Gio.DBus;
    const body = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14, visible: false });
    const missing = group(null, []);
    missing.set_visible(false);
    const reading = dim('Checking ClamAV…');
    for (const w of [reading, missing, body]) box.append(w);

    let clam = null;
    let running = false;
    const reader = refresher(ctx, reading, async (closed) => {
        const [next, schedule] = await Promise.all([
            Clam.readClamav(system, ctx.clamav),
            Service.readSchedule(session).catch(() => ({ schedule: 'off', next: 0 })),
        ]);
        if (closed()) return;
        clam = next;
        render(schedule);
    });

    const updates = liveSwitch('Automatic updates', 'Reading…', (want) => setUnit(system, clam.updates.unit, want).finally(reader.ask));
    const scanner = liveSwitch('Keep the scanner ready', 'Reading…', (want) =>
        setUnit(system, clam.scanner.unit, want, { also: Clam.scannerSockets(clam.scanner.unit) }).finally(reader.ask));
    const definitions = definitionsRow();
    const status = section('ClamAV', `${WHAT} It only finds what is on the list, so keep the list up to date.`);
    for (const r of [definitions, updates, scanner]) addRow(status._card, r);

    const scan = scanRow(session, ctx);
    const schedule = scheduleRow(session, reader.ask);
    const scanGroup = section('Scan', 'Looks through your files once. It reads them and changes nothing.');
    for (const r of [scan, schedule]) addRow(scanGroup._card, r);

    const finds = findsSection(ctx, () => showScan());
    const monitoring = monitoringSection(system, reader.ask);
    const part = (key) => [() => Scan.loadChoice()[key], (list) => Scan.saveChoice({ ...Scan.loadChoice(), [key]: list })];
    for (const w of [
        scanGroup, finds.widget, status,
        folderList('Folders to scan', 'Used by Scan now and by the schedule.', 'Add folder…', ctx, ...part('folders'), { keepOne: true }),
        folderList('Folders to leave out', 'Skip folders you trust, such as large games, to make a scan faster. Nothing in them is checked.',
            'Leave out a folder…', ctx, ...part('exclude')),
        monitoring.widget,
    ]) body.append(w);

    const showScan = () => {
        if (!clam) return;
        const result = Scan.readScan(Scan.RESULT_PATH);
        scan.show({
            running, progress: Scan.readScan(Scan.PROGRESS_PATH), result,
            installed: clam.installed, definitions: clam.definitions,
        });
        if (!running) finds.show(result);
    };

    let socketRow = null;
    let partsRow = null;
    const render = (plan) => {
        body.set_visible(clam.installed);
        missing.set_visible(!clam.installed);
        if (!clam.installed) {
            clearCard(missing._card);
            addRow(missing._card, missingTool('ClamAV', WHAT, 'clamav'));
            return;
        }
        definitions.show(clam.definitions, clam.updates);
        updates.set(clam.updates ? {
            on: clam.updates.active,
            usable: true,
            text: !clam.updates.active ? 'Off. The list gets older every day.'
                : clam.updates.startsAtBoot ? 'Looks for a newer list several times a day.'
                    : 'Looks for a newer list now, but not after the next restart of the computer.',
        } : { on: false, usable: false, text: 'The update service is not installed.' });

        const noSocket = !!clam.conf && !clam.conf.localsocket && !clam.conf.tcpsocket;
        scanner.set(clam.scanner ? {
            on: clam.scanner.active || clam.scanner.busy,
            usable: !noSocket || clam.scanner.active,
            text: noSocket && !clam.scanner.active ? 'Off. It has to be set up once with the command below.'
                : clam.scanner.busy ? 'Loading the definitions. This takes up to a minute.'
                    : clam.scanner.active ? 'On. Scans start at once. It keeps about 1 GB of memory in use.'
                        : clam.scanner.failed ? 'It tried to start and failed. Turn it on to try again.'
                            : 'Off. Each scan then loads the definitions itself, and needs about 1 GB of memory only while it runs.',
        } : { on: false, usable: false, text: 'The scanner service is not installed. Scans work without it.' });
        if (noSocket && !socketRow) {
            socketRow = commandRow('Set up the scanner',
                'Your distribution ships it without a connection. This command turns on the line for it:',
                Clam.socketCommand(clam.confPath));
            addRow(status._card, socketRow);
        } else if (socketRow) {
            socketRow.set_visible(noSocket);
        }
        const incomplete = !clam.updates || !clam.scanner;
        if (incomplete && !partsRow) {
            partsRow = commandRow('Add the missing services', installCommand('clamav')
                ? 'Your distribution has them in separate packages. Run this in a terminal to install them:'
                : 'Your distribution may have them in separate packages. Look for "clamav" in your package manager.',
            installCommand('clamav'));
            addRow(status._card, partsRow);
        }
        partsRow?.set_visible(incomplete);
        schedule.show(plan);
        monitoring.show(clam);
        showScan();
    };

    const stops = [
        watchUnits(system, Clam.ALL_UNITS, reader.ask),
        watchUnits(session, [Service.TIMER_UNIT], reader.ask),
        Scan.watchFile(GLib.build_filenamev([ctx.clamav?.dbDir ?? Clam.DB_DIR, 'daily.cld']), reader.ask),
        Scan.watchFile(Scan.PROGRESS_PATH, () => { if (widget.get_mapped()) showScan(); }),
    ];
    const name = Gio.bus_watch_name_on_connection(session, Scan.BUS_NAME, Gio.BusNameWatcherFlags.NONE,
        () => { running = true; showScan(); }, () => { running = false; showScan(); });
    ctx.onTeardown(() => {
        for (const stopIt of stops) stopIt();
        Gio.bus_unwatch_name(name);
    });
    widget.connect('map', reader.ask);
    reader.run();
    return widget;
}

export default {
    id: 'virus-scanning',
    title: 'Virus scanning',
    icon: 'security-high-symbolic',
    group: 'Security',
    keywords: ['virus', 'malware', 'antivirus', 'clamav', 'scan', 'security', 'quarantine', 'trojan'],
    sections: [
        { title: 'Scan for viruses', keywords: ['scan now', 'malware', 'usb'] },
        { title: 'Scan on a schedule', keywords: ['daily', 'weekly', 'timer'] },
        { title: 'Automatic updates', keywords: ['definitions', 'freshclam', 'signatures'] },
        { title: 'Folders to leave out', keywords: ['exclude', 'ignore'] },
        { title: 'Continuous monitoring', keywords: ['on-access', 'real time', 'clamonacc'] },
        { title: 'Quarantine', keywords: ['infected', 'found'] },
    ],
    build,
};
