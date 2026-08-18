// Date & Time — live clock + timezone/NTP status from systemd-timedated
// (read-only; changing them is a polkit-gated operation that arrives with the
// S3 polkit agent integration).

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import { page, group, infoRow, dim, runCmd, plannedRow } from '../lib/widgets.js';

function build(_ctx) {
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
        const res = await runCmd(['timedatectl', 'show', '--property=Timezone,NTP,NTPSynchronized']);
        if (res.ok) {
            const tz = (res.stdout.match(/Timezone=(.+)/) || [])[1] || 'unknown';
            const ntp = /NTP=yes/.test(res.stdout);
            const sync = /NTPSynchronized=yes/.test(res.stdout);
            tzRow._value.set_label(tz.trim());
            ntpRow._value.set_label(ntp ? (sync ? 'On — synchronized' : 'On — not synchronized') : 'Off');
        } else {
            tzRow._value.set_label(GLib.DateTime.new_now_local().get_timezone_abbreviation());
            ntpRow._value.set_label('unknown');
        }
    })();

    const tzBtn = new Gtk.Button({ label: 'Change…' });
    const fmt = Gtk.DropDown.new_from_strings(['24-hour', '12-hour']);
    box.append(group('Coming soon', [
        plannedRow('Set time zone', 'Needs the polkit agent (S3) for timedated', tzBtn),
        plannedRow('Clock format', 'Affects the bar clock widget', fmt),
    ]));
    box.append(dim('The bar clock already supports a per-instance format in its widget settings.'));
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
