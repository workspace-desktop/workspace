// Date & Time — live clock + timezone/NTP status from systemd-timedated, plus
// the bar clock's 12/24-hour format. Setting the time zone stays read-only:
// timedated is polkit-gated and the shell has no polkit agent yet (S3).
//
// The format control writes `settings.format` onto every clock@theshell
// placement in config.json (the bar hot-reloads an extension whose settings
// blob changed) and clears the clock's own local override, because a per-widget
// toggle in the clock popover must not silently win over a system-wide choice.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import {
    page, group, comboRow, infoRow, dim, runCmd, plannedRow,
    readConfig, writeConfigPatch,
} from '../lib/widgets.js';

const CLOCK_UUID = 'clock@theshell';
// Where the clock extension keeps the popover's per-widget overrides.
const clockPrefsPath = () => GLib.build_filenamev(
    [GLib.get_user_state_dir(), 'theshell', 'bar', CLOCK_UUID, 'clock-prefs.json']);

function readClockPrefs() {
    try {
        const [ok, bytes] = GLib.file_get_contents(clockPrefsPath());
        if (!ok) return {};
        const p = JSON.parse(new TextDecoder().decode(bytes));
        return p && typeof p === 'object' ? p : {};
    } catch (e) {
        return {}; // absent or unreadable: no override
    }
}

// Drop the popover's 12/24-hour override so the config-wide choice takes
// effect. Everything else the popover owns (seconds, week numbers) is left
// alone — this page isn't setting those.
function clearClockFormatOverride() {
    const prefs = readClockPrefs();
    if (!('twelveHour' in prefs)) return;
    delete prefs.twelveHour;
    try {
        GLib.mkdir_with_parents(GLib.path_get_dirname(clockPrefsPath()), 0o755);
        GLib.file_set_contents(clockPrefsPath(), `${JSON.stringify(prefs, null, 2)}\n`);
    } catch (e) {
        logError(e, 'the-settings: could not clear the clock format override');
    }
}

// Every bar we may set a clock format on, and whether it already carries an
// explicit clock item. A bar with `autoMount:false` and no clock item is an
// opt-in dock that deliberately has no clock — adding an item there would MOUNT
// one, so those are skipped.
function clockTargets(config) {
    const out = [];
    for (const bar of (Array.isArray(config.bars) ? config.bars : [])) {
        if (!bar || typeof bar !== 'object') continue;
        const items = Array.isArray(bar.items) ? bar.items : null;
        const item = items?.find((i) => i && i.uuid === CLOCK_UUID);
        if (!item && bar.autoMount === false) continue;
        if (item && item.enabled === false) continue;
        out.push({ bar, item });
    }
    return out;
}

// The format the clock is actually showing: the popover override first (it
// wins today), then whatever the first clock placement configures, then 24h.
function currentFormat(config) {
    const override = readClockPrefs().twelveHour;
    if (typeof override === 'boolean') return override ? '12h' : '24h';
    for (const { item } of clockTargets(config)) {
        if (item?.settings?.format === '12h') return '12h';
        if (item?.settings?.format === '24h') return '24h';
    }
    return '24h';
}

function build(ctx) {
    const { widget, box } = page('Date & Time');

    const clockRow = infoRow('Current time', '…');
    const dateRow = infoRow('Date', '…');
    const tzRow = infoRow('Time zone', '…');
    const ntpRow = infoRow('Automatic time (NTP)', '…');
    box.append(group(null, [clockRow, dateRow, tzRow, ntpRow]));

    const tick = () => {
        const now = GLib.DateTime.new_now_local();
        clockRow._value.set_label(now.format('%H:%M:%S'));
        dateRow._value.set_label(now.format('%A, %e %B %Y'));
        return GLib.SOURCE_CONTINUE;
    };
    tick();
    const timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 1, tick);
    widget.connect('destroy', () => GLib.source_remove(timer));

    (async () => {
        // One `-p` PER property: systemd does not accept a comma-separated list
        // in a single --property=, it just prints nothing and exits 0 — which
        // is why this row used to read "unknown" on every machine.
        const res = await runCmd(['timedatectl', 'show',
            '-p', 'Timezone', '-p', 'NTP', '-p', 'NTPSynchronized']);
        if (res.ok) {
            const tz = (res.stdout.match(/Timezone=(.+)/) || [])[1] || 'unknown';
            const ntp = /NTP=yes/.test(res.stdout);
            const sync = /NTPSynchronized=yes/.test(res.stdout);
            tzRow._value.set_label(tz.trim());
            ntpRow._value.set_label(ntp ? (sync ? 'On, synchronized' : 'On, not synchronized') : 'Off');
        } else {
            tzRow._value.set_label(GLib.DateTime.new_now_local().get_timezone_abbreviation());
            ntpRow._value.set_label('unknown');
        }
    })();

    const config = readConfig();
    const targets = config === 'corrupt' ? [] : clockTargets(config);
    const fmtRow = comboRow('Clock format',
        targets.length
            ? 'Applies to every clock in the bar'
            : 'No clock widget is placed on a bar right now',
        ['24-hour', '12-hour'],
        config === 'corrupt' ? 0 : (currentFormat(config) === '12h' ? 1 : 0),
        (idx) => {
            const format = idx === 1 ? '12h' : '24h';
            const fresh = readConfig();
            if (fresh === 'corrupt') {
                ctx.oops('config.json is unparseable — fix or move it aside before changing the clock format.');
                return;
            }
            if (!Array.isArray(fresh.bars)) return; // no bars to place a clock on
            // Clear the popover override BEFORE the write: the write is what
            // makes the bar hot-reload the clock, and the clock reads its
            // override file on enable. Clearing after would race the reload.
            clearClockFormatOverride();
            for (const { bar, item } of clockTargets(fresh)) {
                if (item) item.settings = { ...(item.settings || {}), format };
                else {
                    bar.items = Array.isArray(bar.items) ? bar.items : [];
                    // An items[] entry is an ADDITIVE per-uuid override, so this
                    // only sets the format — the clock keeps its auto-mounted
                    // slot and order.
                    bar.items.push({ uuid: CLOCK_UUID, settings: { format } });
                }
            }
            if (!writeConfigPatch({ bars: fresh.bars })) {
                ctx.oops('Could not save the clock format — config.json is unwritable or changed under us. Try again.');
            }
        });
    fmtRow._dropdown.set_sensitive(targets.length > 0 && config !== 'corrupt');
    box.append(group('Clock', [fmtRow]));

    const tzBtn = new Gtk.Button({ label: 'Change…' });
    box.append(group('Coming soon', [
        plannedRow('Set time zone', 'timedated needs a polkit agent; the shell has none yet (S3)', tzBtn),
    ]));
    box.append(dim('Until then: `timedatectl set-timezone <Region/City>` from a terminal.'));
    return widget;
}

export default {
    id: 'datetime',
    title: 'Date & Time',
    icon: 'alarm-symbolic',
    group: 'System',
    keywords: ['time', 'date', 'clock', 'timezone', 'ntp'],
    sections: [
        { title: "Time zone", keywords: ["timezone", "region"] },
        { title: "Automatic time", keywords: ["ntp", "sync"] },
        { title: "Clock format", keywords: ["12 hour", "24 hour"] },
    ],
    build,
};
