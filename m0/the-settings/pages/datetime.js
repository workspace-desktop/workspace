// Date & Time — live clock, time zone and NTP over systemd-timedated, plus the
// bar clock's 12/24-hour format.
//
// Setting the time zone and toggling NTP are polkit-gated. That used to be the
// blocker on this page; it isn't anymore — the-portal registers the session's
// polkit authentication agent (S3), so the authorization prompt comes up on the
// shell's own un-spoofable system modal. We just run timedatectl and report
// what it says; the password never comes near this process.
//
// The format control writes `settings.format` onto every clock@theshell
// placement in config.json (the bar hot-reloads an extension whose settings
// blob changed) and clears the clock's own local override, because a per-widget
// toggle in the clock popover must not silently win over a system-wide choice.

import Gtk from 'gi://Gtk?version=4.0';
import GLib from 'gi://GLib';

import {
    page, group, comboRow, infoRow, dim, runCmd, row,
    readConfig, defaultConfig, mutateConfig,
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
        transient_for: parent, modal: true, title: 'Time Zone',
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
    const tzRow = row('Time zone', 'Changing it asks for authorization on the shell’s secure prompt', tzControls);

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
    const ntpRow = row('Automatic time', 'Keep the clock synchronized over the network (NTP)', ntpControls);

    box.append(group(null, [clockRow, dateRow, tzRow, ntpRow]));

    const tick = () => {
        const now = GLib.DateTime.new_now_local();
        clockRow._value.set_label(now.format('%H:%M:%S'));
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
        // One `-p` PER property: systemd does not accept a comma-separated list
        // in a single --property=, it just prints nothing and exits 0 — which
        // is why this row used to read "unknown" on every machine.
        const res = await runCmd(['timedatectl', 'show',
            '-p', 'Timezone', '-p', 'NTP', '-p', 'NTPSynchronized'],
            { timeoutMs: READ_TIMEOUT_MS });
        if (destroyed) return;
        if (res.ok) {
            const tz = ((res.stdout.match(/Timezone=(.+)/) || [])[1] || '').trim();
            const ntp = /NTP=yes/.test(res.stdout);
            const sync = /NTPSynchronized=yes/.test(res.stdout);
            currentTz = TZ_NAME.test(tz) ? tz : null;
            tzValue.set_label(currentTz || 'unknown');
            ntpValue.set_label(ntp ? (sync ? 'synchronized' : 'not synchronized') : 'off');
            ntpSyncing = true;
            ntpSwitch.set_active(ntp);
            ntpSyncing = false;
        } else {
            tzValue.set_label(GLib.DateTime.new_now_local().get_timezone_abbreviation());
            ntpValue.set_label('unknown');
        }
    };

    // With no user config.json the bar runs config.default.json, which DOES
    // place a clock — reading only the (absent) user file would disable a
    // control that has something to act on. mutateConfig seeds from the same
    // defaults when it writes, so the two agree.
    const onDisk = readConfig();
    const config = onDisk === 'corrupt' ? 'corrupt'
        : (Object.keys(onDisk).length ? onDisk : defaultConfig());
    const targets = config === 'corrupt' ? [] : clockTargets(config);
    const fmtRow = comboRow('Clock format',
        targets.length
            ? 'Applies to every clock in the bar'
            : 'No clock widget is placed on a bar right now',
        ['24-hour', '12-hour'],
        config === 'corrupt' ? 0 : (currentFormat(config) === '12h' ? 1 : 0),
        (idx) => {
            const format = idx === 1 ? '12h' : '24h';
            // The bars array is edited IN PLACE inside the race guard. Reading
            // it first and writing it back afterwards would silently discard
            // any bar-editor change that landed in between — the whole
            // arrangement, not just the clock.
            const ok = mutateConfig((cfg) => {
                if (!Array.isArray(cfg.bars)) return false; // no bars to place a clock on
                for (const { bar, item } of clockTargets(cfg)) {
                    if (item) item.settings = { ...(item.settings || {}), format };
                    else {
                        bar.items = Array.isArray(bar.items) ? bar.items : [];
                        // An items[] entry is an ADDITIVE per-uuid override, so
                        // this only sets the format — the clock keeps its
                        // auto-mounted slot and order.
                        bar.items.push({ uuid: CLOCK_UUID, settings: { format } });
                    }
                }
                return true;
            });
            if (!ok) {
                ctx.oops('Could not save the clock format — config.json is unwritable, unparseable, or changed under us. Try again.');
                return;
            }
            // Only now drop the clock popover's own override, so a failed write
            // can't cost the user a preference it didn't replace. The bar's file
            // watcher is debounced, so this lands before the clock re-reads.
            clearClockFormatOverride();
        });
    fmtRow._dropdown.set_sensitive(targets.length > 0 && config !== 'corrupt');
    box.append(group('Clock', [fmtRow]));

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
    title: 'Date & Time',
    icon: 'alarm-symbolic',
    group: 'System',
    keywords: ['time', 'date', 'clock', 'timezone', 'ntp'],
    sections: [
        { title: "Time zone", keywords: ["timezone", "region", "city", "change"] },
        { title: "Automatic time", keywords: ["ntp", "sync", "network time"] },
        { title: "Clock format", keywords: ["12 hour", "24 hour"] },
    ],
    build,
};
