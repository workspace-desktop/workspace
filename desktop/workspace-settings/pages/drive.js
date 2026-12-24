// One drive of the Storage page: health, wear, self-tests and trim.
import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import { group, row, dim, buttonRow, addRow, clearCard, copyText, setRowVisible } from '../lib/widgets.js';
import * as real from '../lib/drive-health.js';
import { allowTrimCommand, verdict } from '../lib/drive-health.js';

const size = (n) => GLib.format_size(Math.round(n));
const LEVELS = {
    good: ['object-select-symbolic', 'Healthy', 'The drive reports no problems.'],
    watch: ['dialog-warning-symbolic', 'Keep an eye on it', ''],
    bad: ['dialog-error-symbolic', 'Save your files now', ''],
    unknown: ['dialog-question-symbolic', 'No health data', 'This drive does not say how it is doing. USB adapters often hide it.'],
};
const TESTS = {
    '': 'This drive has no record of self-tests.',
    success: 'No self-test has found a fault.',
    inprogress: 'A self-test is running.',
    aborted: 'The last self-test was stopped before it finished.',
    interrupted: 'The last self-test was interrupted.',
    ctrl_reset: 'A restart of the drive ended the last self-test.',
    aborted_unknown: 'The last self-test ended early.',
    ns_removed: 'The last self-test ended early.',
    aborted_format: 'Formatting the drive ended the last self-test.',
    aborted_sanitize: 'Erasing the drive ended the last self-test.',
};

const day = (ms) => GLib.DateTime.new_from_unix_local(Math.floor(ms / 1000)).format('%A, %-d %B at %H:%M');

/** 7698 hours as "320 days". */
export function hours(n) {
    if (n < 48) return `${n} ${n === 1 ? 'hour' : 'hours'}`;
    const days = Math.round(n / 24);
    if (days < 730) return `${days} days`;
    return `${(days / 365.25).toFixed(1)} years`;
}

/** What the page says about trim: [title, text, action]. */
function trimText({ state, timer, layer }) {
    const weekly = timer.last ? `Last run ${day(timer.last)}.` : 'It has not run yet.';
    const next = timer.next ? ` Next run ${day(timer.next)}.` : '';
    switch (state) {
    case 'disk': return ['Not needed', 'This is a hard disk. Only SSDs need trim.', null];
    case 'never': return ['Not supported', 'This drive does not take trim. USB adapters often hide it.', null];
    case 'instant': return ['On, after each delete', 'Linux tells the drive about free space as soon as files are deleted.', null];
    case 'weekly': return ['On, once a week', `${weekly}${next}`, 'trim'];
    case 'left-out': return ['Left out', 'A weekly trim is on, but it only takes drives from /etc/fstab, and this one is not in it.', null];
    case 'off': return ['Off', 'Nothing tells this drive which space is free. It can get slower and wear out sooner.', timer.exists ? 'weekly' : null];
    default: return ['Blocked', layer?.encrypted
        ? 'Trim runs, but the encryption does not pass it on to the drive. Over time the drive can get slower and wear out sooner.'
        : 'Trim runs, but a layer between the files and the drive does not pass it on.', layer?.luks2 ? 'allow' : null];
    }
}

/** A reading is a drive as lib/drive-health.js `read` returns it. `io` is that module, or a stand-in. */
export function buildDrive(ctx, disk, title, back, io = real) {
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
    const cancel = new Gio.Cancellable();
    let timer = 0;
    const backBox = new Gtk.Box({ spacing: 6 });
    backBox.append(new Gtk.Image({ icon_name: 'go-previous-symbolic' }));
    backBox.append(new Gtk.Label({ label: 'Storage' }));
    const previous = new Gtk.Button({ child: backBox, halign: Gtk.Align.START, css_classes: ['flat'] });
    previous.connect('clicked', back);
    box.append(previous);
    const body = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
    body.append(dim('Asking the drive…'));
    box.append(body);

    const views = new Map(); // drive name -> { update }
    const value = (label) => new Gtk.Label({ label, css_classes: ['restore-time'], valign: Gtk.Align.CENTER });

    function driveView(first) {
        const view = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 14 });
        const heading = new Gtk.Label({ label: first.model, xalign: 0, wrap: true, css_classes: ['settings-page-title'] });
        const kind = first.bus === 'nvme' ? 'NVMe SSD' : first.rotational ? 'hard disk' : 'SSD';
        const about = dim(`${size(first.size)} ${kind}${first.bus === 'usb' ? ' on USB' : ''} · ${title}`);
        view.append(heading);
        view.append(about);

        const icon = new Gtk.Image({ pixel_size: 22, valign: Gtk.Align.CENTER });
        const state = row('', ' ');
        state.prepend(icon);
        const card = group(null, [state]);
        view.append(card);
        const facts = group(null);
        view.append(facts);

        const tests = group('Self-test', [], 'The drive checks itself. Your files are not touched.');
        const result = row('Result', ' ');
        const stop = new Gtk.Button({ label: 'Stop', valign: Gtk.Align.CENTER, visible: false });
        const progress = new Gtk.ProgressBar({ valign: Gtk.Align.CENTER, width_request: 120, visible: false });
        result.append(progress);
        result.append(stop);
        const act = async (button, work, failed) => {
            button.sensitive = false;
            try { await work(); } catch (e) {
                const refused = /NotAuthorized|AccessDenied|dismissed/i.test(`${e.message}`);
                if (!cancel.is_cancelled() && !refused) {
                    ctx.oops(/no support|not support/i.test(e.message) ? 'This drive has no self-test.' : failed);
                }
            }
            if (cancel.is_cancelled()) return;
            button.sensitive = true;
            refresh(true);
        };
        const start = (type) => (b) => { act(b, () => io.startTest(current, type), 'The self-test did not start.'); };
        const short = buttonRow('Short test', 'Takes about two minutes.', 'Start', start('short'));
        const long = buttonRow('Long test', 'Checks the whole drive, for half an hour to many hours. The drive can be slow meanwhile, so leave big downloads, copies and builds for later.', 'Start', start('extended'));
        for (const r of [result, short, long]) addRow(tests._card, r);
        stop.connect('clicked', () => act(stop, () => io.stopTest(current), 'The self-test did not stop.'));
        view.append(tests);

        const trims = group('Trim', [], 'Trim tells an SSD which space is free again. That keeps it fast and makes it last longer.');
        view.append(trims);

        const all = new Gtk.Expander({ label: 'All SMART values' });
        const table = group(null);
        all.set_child(table);
        view.append(all);

        let current = first;
        let shownTrim = '';
        let latestValues = null;
        let renderedValues = null;
        const syncValues = () => {
            if (!all.expanded || renderedValues === latestValues) return;
            renderedValues = latestValues;
            clearCard(table._card);
            for (const v of latestValues ?? []) addRow(table._card, row(v.name, v.detail ?? null, value(v.value)));
        };
        all.connect('notify::expanded', syncValues);
        function update(d) {
            current = d;
            const { level, reasons } = verdict(d);
            const [name, words, normal] = LEVELS[level];
            icon.icon_name = name;
            for (const l of Object.keys(LEVELS)) l === level ? icon.add_css_class(`drive-${l}`) : icon.remove_css_class(`drive-${l}`);
            state._title.label = words;
            state._subtitle.label = !d.service ? 'Install the udisks2 package to see how this drive is doing.'
                : [...reasons, ...(level === 'bad' ? ['Copy what you want to keep to another drive, then replace this one.'] : [])].join(' ') || normal;
            const h = d.health;
            facts.visible = tests.visible = all.visible = !!h;
            if (h) {
                clearCard(facts._card);
                if (h.used !== null) {
                    const left = Math.max(0, 100 - h.used);
                    const bar = new Gtk.ProgressBar({ fraction: left / 100, width_request: 140, valign: Gtk.Align.CENTER });
                    const end = new Gtk.Box({ spacing: 10 });
                    end.append(bar);
                    end.append(value(`${left}%`));
                    addRow(facts._card, row('Life left', 'How much writing the maker planned for, minus what is used up.', end));
                }
                if (h.temperature !== null) {
                    addRow(facts._card, row('Temperature', h.hot ? `Above ${h.hot} °C is too hot for this drive.` : null, value(`${h.temperature} °C`)));
                }
                if (h.written !== null) {
                    const rate = h.hours ? `About ${size(h.written / h.hours)} for each hour it was on.` : null;
                    addRow(facts._card, row('Data written', rate, value(size(h.written))));
                }
                if (h.read !== null) addRow(facts._card, row('Data read', null, value(size(h.read))));
                if (h.hours !== null) addRow(facts._card, row('Switched on for', null, value(hours(h.hours))));
                facts.visible = !!facts._card.get_first_child();

                const running = h.test === 'inprogress';
                progress.visible = stop.visible = running;
                progress.fraction = Math.max(0, Math.min(1, (100 - h.left) / 100));
                result._title.label = running ? 'Testing' : 'Result';
                result._subtitle.label = running && h.left >= 0 ? `${100 - h.left}% done. You can close Settings.`
                    : TESTS[h.test] ?? 'The last self-test found a fault.';
                for (const r of [short, long]) setRowVisible(r, !running);
                latestValues = h.values;
                if (all.expanded) syncValues();
            }
            const key = JSON.stringify([d.trim.state, d.trim.timer, d.trim.layer, d.trim.bytes]);
            if (key !== shownTrim) {
                shownTrim = key;
                showTrim(d.trim);
            }
        }

        function showTrim(trim) {
            clearCard(trims._card);
            const [words, about, action] = trimText(trim);
            addRow(trims._card, row(words, about));
            if (trim.bytes) addRow(trims._card, row('Trimmed since the computer started', null, value(size(trim.bytes))));
            if (action === 'trim') {
                addRow(trims._card, buttonRow('Trim now', 'Goes through all drives in /etc/fstab. Asks for your password.', 'Trim', (b) => {
                    b.label = 'Trimming…';
                    act(b, () => io.trimNow(cancel), 'The trim did not finish.').then(() => { b.label = 'Trim'; });
                }));
            } else if (action === 'weekly') {
                addRow(trims._card, buttonRow('Trim once a week', 'Asks for your password.', 'Turn on', (b) => {
                    act(b, () => io.trimWeekly(), 'Could not turn on the weekly trim.');
                }));
            } else if (action === 'allow') {
                const command = allowTrimCommand(trim.layer.name);
                if (!command) return;
                const copy = buttonRow('Let trim through', 'Run this command once in a terminal. Afterwards somebody who has the drive '
                    + 'could see which parts of it are empty, but not what is in the rest.', 'Copy command', (b) => {
                    if (copyText(command, b)) b.label = 'Copied';
                });
                copy.set_tooltip_text(command);
                addRow(trims._card, copy);
            }
        }
        update(first);
        return { view, update };
    }

    let testing = false;
    function again(seconds) {
        timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, seconds, () => { timer = 0; refresh(true); return GLib.SOURCE_REMOVE; });
    }
    async function refresh(fresh) {
        if (timer) GLib.source_remove(timer);
        timer = 0;
        let found;
        try { found = await io.read(disk.path, { fresh, cancel }); } catch { found = null; }
        if (cancel.is_cancelled()) return;
        if (!found?.length) {
            if (!views.size) {
                body.remove(body.get_first_child());
                body.append(dim('Settings could not find the drive behind this folder.'));
            }
            // One failed read does not end the progress of a test.
            if (testing) again(10);
            return;
        }
        if (!views.size) body.remove(body.get_first_child());
        for (const d of found) {
            const seen = views.get(d.name);
            if (seen) seen.update(d);
            else {
                const made = driveView(d);
                views.set(d.name, made);
                body.append(made.view);
            }
        }
        // Only a running test changes while somebody looks.
        testing = found.some((d) => d.health?.test === 'inprogress');
        if (testing) again(3);
    }
    refresh(true);
    box._close = () => {
        cancel.cancel();
        if (timer) GLib.source_remove(timer);
        timer = 0;
    };
    return box;
}
