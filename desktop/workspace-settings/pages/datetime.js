// Date & Time: live clock, time zone and NTP over timedatectl (polkit auth goes
// through workspace-portal), plus bar clock and calendar settings.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';

import { CLOCK_UUID, clockPrefs } from '../../workspace-bar/clock-prefs.js';
import { holdClicks } from '../../workspace-theme/clicks.js';
import { watchConfig } from '../../workspace-theme/config-path.js';
import { barStatuses } from './bars.js';

import {
    page, group, switchRow, infoRow, runCmd, row, activeConfig, ROOT,
    READ_TIMEOUT_MS, PRIVILEGED_TIMEOUT_MS,
} from '../lib/widgets.js';

// A time zone is `Area/Location` (some have a third component, e.g.
// America/Argentina/Salta; a few are bare, e.g. UTC). Everything we offer comes
// from timedatectl's own list, but it is still validated before going back to
// timedatectl — a parse slip must never become an argument we didn't intend.
const TZ_NAME = /^[A-Za-z][A-Za-z0-9+_-]*(\/[A-Za-z0-9+_-]+){0,2}$/;

// Modal time-zone picker: the full tzdata list, filtered as you type.
function pickTimezone(parent, current, onPick) {
    const win = new Gtk.Window({
        css_classes: ['workspace-settings', 'settings-dialog'],
        transient_for: parent, modal: true, title: 'Time zone',
        default_width: 380, default_height: 480,
    });
    const v = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL, spacing: 12,
        margin_top: 18, margin_bottom: 18, margin_start: 18, margin_end: 18,
    });
    const search = new Gtk.SearchEntry({ placeholder_text: 'Search time zones' });
    v.append(search);
    const list = new Gtk.ListBox({ selection_mode: Gtk.SelectionMode.SINGLE });
    list.add_css_class('settings-card');
    holdClicks(Gtk, list);
    const scroller = new Gtk.ScrolledWindow({ hexpand: true, vexpand: true });
    scroller.set_child(list);
    v.append(scroller);

    const btns = new Gtk.Box({ spacing: 8, halign: Gtk.Align.END });
    const cancel = new Gtk.Button({ label: 'Cancel' });
    const ok = new Gtk.Button({ label: 'Set', sensitive: false });
    ok.add_css_class('suggested-action');
    btns.append(cancel);
    btns.append(ok);
    v.append(btns);
    win.set_child(v);

    let selected = null;
    list.connect('row-selected', (_l, r) => {
        selected = r?._tz ?? null;
        ok.set_sensitive(!!selected);
    });
    list.set_filter_func((r) => {
        // The "could not read the list" row is a bare label, which ListBox wraps
        // in an implicit row carrying no _tz — typing would throw on it.
        if (!r._tz) return true;
        const q = search.get_text().trim().toLowerCase();
        return !q || r._tz.toLowerCase().includes(q);
    });
    search.connect('search-changed', () => list.invalidate_filter());

    const submit = () => {
        const tz = selected;
        win.destroy();
        if (tz) onPick(tz);
    };
    ok.connect('clicked', submit);
    list.connect('row-activated', submit);
    cancel.connect('clicked', () => win.destroy());

    runCmd(['timedatectl', 'list-timezones'], { timeoutMs: READ_TIMEOUT_MS }).then((res) => {
        const zones = (res.ok ? res.stdout : '').split('\n')
            .map((z) => z.trim()).filter((z) => TZ_NAME.test(z));
        if (!zones.length) {
            list.append(new Gtk.Label({ label: 'Could not read the time-zone list.', margin_top: 12, margin_bottom: 12 }));
            return;
        }
        for (const tz of zones) {
            const r = new Gtk.ListBoxRow();
            r._tz = tz;
            const l = new Gtk.Label({ label: tz, xalign: 0 });
            l.add_css_class('settings-row');
            r.set_child(l);
            list.append(r);
            if (tz === current) {
                list.select_row(r);
                // Defer: the row has no allocation until the list is laid out.
                GLib.idle_add(GLib.PRIORITY_DEFAULT_IDLE, () => {
                    r.grab_focus();
                    return GLib.SOURCE_REMOVE;
                });
            }
        }
    });
    win.present();
}

// When placements differ, show the first active clock until the user
// chooses a shared value. The bar uses the last item for each UUID.
function firstClock(config) {
    const bars = config.bars;
    const statuses = barStatuses(bars);
    for (const [i, status] of statuses.entries()) {
        const bar = bars[i];
        if (status !== 'active' || bar.enabled === false) continue;
        const item = Array.isArray(bar.items)
            ? bar.items.findLast((it) => it?.type !== 'spacer' && it?.uuid === CLOCK_UUID) : null;
        if (item ? item.enabled !== false : bar.autoMount !== false) return item?.settings ?? {};
    }
    return null;
}

function clockGroup(ctx, onShown) {
    const dir = GLib.build_filenamev([GLib.get_user_state_dir(), 'workspace', 'bar', CLOCK_UUID]);
    const store = clockPrefs({ GLib, Gio }, dir);
    let defaults = null;
    // GTK can deliver the rollback notification after set_active returns.
    let shown = {};
    const save = (key) => (active) => {
        if (!defaults || shown[key] === active) return;
        try {
            store.set(key, active);
            shown[key] = active;
            onShown();
        } catch {
            sync();
            ctx.oops('Could not save the clock setting.');
        }
    };
    const rows = {
        twelveHour: switchRow('12-hour clock', null, false, save('twelveHour')),
        seconds: switchRow('Show seconds', null, false, save('seconds')),
        weeks: switchRow('Week numbers', 'Show week numbers in the calendar that opens from the clock.',
            false, save('weeks')),
    };
    const card = group('Clock', Object.values(rows), 'No bar has a clock.');
    const sync = () => {
        shown = store.load(defaults ?? {});
        for (const [key, r] of Object.entries(rows)) {
            r._switch.set_sensitive(!!defaults);
            r._switch.set_active(shown[key]);
        }
        onShown();
    };
    const reload = () => {
        const config = activeConfig();
        defaults = config === 'corrupt' ? null : firstClock(config);
        card._description.set_label(config === 'corrupt' ? 'Cannot read config.json.' : 'No bar has a clock.');
        card._description.set_visible(!defaults);
        sync();
    };
    let unwatch = null;
    let configWatch = null;
    const stop = () => {
        unwatch?.();
        unwatch = null;
        configWatch?.cancel();
        configWatch = null;
    };
    card.twelveHour = () => shown.twelveHour === true;
    card.connect('map', () => {
        configWatch = watchConfig(reload, { inTree: GLib.build_filenamev([ROOT, 'config', 'config.default.json']) });
        try {
            unwatch = store.watch(sync);
        } catch (e) {
            logError(e, 'workspace-settings: could not watch clock preferences');
        }
        reload();
    });
    card.connect('unmap', stop);
    ctx.onTeardown(stop);
    return card;
}

function build(ctx) {
    const { widget, box } = page('Date & time');

    // timedatectl can block for a while on the polkit prompt; the page may be
    // gone by the time it returns.
    let destroyed = false;

    const clockRow = infoRow('Current time', '…');
    const dateRow = infoRow('Date', '…');

    // The time zone and NTP rows carry BOTH the current value and the control
    // that changes it — one row per fact, rather than a read-only row up top
    // and a second row further down repeating its name.
    const tzValue = new Gtk.Label({ label: '…', xalign: 1 });
    tzValue.add_css_class('dim-label');
    const tzBtn = new Gtk.Button({ label: 'Change…' });
    const tzControls = new Gtk.Box({ spacing: 10 });
    tzControls.append(tzValue);
    tzControls.append(tzBtn);
    const tzRow = row('Time zone', 'Asks for administrator permission', tzControls);

    const ntpValue = new Gtk.Label({ label: '…', xalign: 1 });
    ntpValue.add_css_class('dim-label');
    const ntpSwitch = new Gtk.Switch({ valign: Gtk.Align.CENTER });
    const ntpControls = new Gtk.Box({ spacing: 10 });
    ntpControls.append(ntpValue);
    ntpControls.append(ntpSwitch);
    ntpSwitch.connect('notify::active', () => {
        if (ntpSyncing) return;
        const on = ntpSwitch.get_active();
        runPrivileged(['timedatectl', 'set-ntp', on ? 'true' : 'false'],
            on ? 'Could not turn automatic time on' : 'Could not turn automatic time off');
    });
    const ntpRow = row('Automatic time', 'Sync the clock over the network with NTP', ntpControls);

    box.append(group(null, [clockRow, dateRow, tzRow, ntpRow]));

    const clock = clockGroup(ctx, () => tick());
    const tick = () => {
        const now = GLib.DateTime.new_now_local();
        clockRow._value.set_label(now.format(clock.twelveHour() ? '%l:%M:%S %p' : '%H:%M:%S').trim());
        dateRow._value.set_label(now.format('%A, %e %B %Y'));
        return GLib.SOURCE_CONTINUE;
    };
    // Tick only while the page is on screen: the stack unmaps the pages it is
    // not showing, and closing the window unmaps them all.
    let timer = 0;
    const stopTicking = () => {
        if (timer) GLib.source_remove(timer);
        timer = 0;
    };
    widget.connect('map', () => {
        tick();
        if (!timer) timer = GLib.timeout_add_seconds(GLib.PRIORITY_DEFAULT, 1, tick);
    });
    widget.connect('unmap', stopTicking);
    ctx.onTeardown(stopTicking);

    let currentTz = null;
    let ntpSyncing = false;

    const readTimedate = async () => {
        // One `-p` per property: systemd ignores a comma-separated list in
        // --property= and prints nothing with exit status 0.
        const res = await runCmd(['timedatectl', 'show',
            '-p', 'Timezone', '-p', 'NTP', '-p', 'NTPSynchronized'],
            { timeoutMs: READ_TIMEOUT_MS });
        if (destroyed) return;
        if (res.ok) {
            const tz = ((res.stdout.match(/Timezone=(.+)/) || [])[1] || '').trim();
            const ntp = /NTP=yes/.test(res.stdout);
            const sync = /NTPSynchronized=yes/.test(res.stdout);
            currentTz = TZ_NAME.test(tz) ? tz : null;
            tzValue.set_label(currentTz || 'Unknown');
            ntpValue.set_label(ntp ? (sync ? 'Synchronized' : 'Not synchronized') : 'Off');
            ntpSyncing = true;
            ntpSwitch.set_active(ntp);
            ntpSyncing = false;
        } else {
            tzValue.set_label(GLib.DateTime.new_now_local().get_timezone_abbreviation());
            ntpValue.set_label('Unknown');
        }
    };

    box.append(clock);

    // Both of these are polkit-gated: timedatectl blocks until the shell's
    // system modal resolves the authorization, and we report whatever it says.
    const runPrivileged = async (argv, failLabel) => {
        // Long deadline on purpose: this blocks on the secure modal while a
        // person types a password. It exists to catch a wedged timedatectl, not
        // to hurry the user.
        const res = await runCmd(argv, { timeoutMs: PRIVILEGED_TIMEOUT_MS });
        if (destroyed) return false;
        if (!res.ok) {
            const why = res.timedOut
                ? 'the authorization prompt never resolved'
                : (res.stderr || res.stdout).trim().split('\n').filter(Boolean).pop()
                || 'authorization was refused';
            ctx.oops(`${failLabel}: ${why}`);
        }
        await readTimedate();
        return res.ok;
    };

    tzBtn.connect('clicked', () => pickTimezone(ctx.getWindow(), currentTz, (tz) => {
        if (!TZ_NAME.test(tz)) return;
        runPrivileged(['timedatectl', 'set-timezone', tz], `Could not set the time zone to ${tz}`);
    }));

    readTimedate();
    ctx.onTeardown(() => { destroyed = true; });
    return widget;
}

export default {
    id: 'datetime',
    title: 'Date & time',
    icon: 'alarm-symbolic',
    group: 'System',
    keywords: ['time', 'date', 'clock', 'timezone', 'ntp'],
    sections: [
        { title: "Time zone", keywords: ["timezone", "region", "city", "change"] },
        { title: "Automatic time", keywords: ["ntp", "sync", "network time"] },
        { title: '12-hour clock', keywords: ['clock format', '12 hour', '24 hour', '24-hour', 'AM', 'PM'] },
        { title: 'Show seconds', keywords: ['clock', 'time', 'bar'] },
        { title: 'Week numbers', keywords: ['calendar', 'calendar weeks', 'clock'] },
    ],
    build,
};
