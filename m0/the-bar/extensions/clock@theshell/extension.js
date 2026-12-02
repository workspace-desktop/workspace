// Clock — GNOME-style: "Mon 18 Aug 10:42" in the bar, click for a calendar
// popover (month grid via Gtk.Calendar — locale-aware week start and
// navigation for free — with a long-form today header, a Today button, and an
// inline settings row: seconds, 12-hour, and CALENDAR WEEK numbers (standard
// week-planning in Germany and much of Europe; GTK ships them behind a flag).
//
// Per-placement settings (items[].settings) provide the DEFAULTS:
//   { "format": "12h" | "24h",   // default 24h
//     "seconds": true,           // default false (GNOME shows none)
//     "date": false,             // default true; false = time only
//     "weeks": true,             // default false; calendar week numbers
//     "layout": "stacked" }      // default one line; "stacked" puts the time
//                                // over the short numeric date (the locale's %x)
// The popover toggles override them, persisted per-instance in dataDir
// (clock-prefs.json) — same local-state pattern as the dock's pins.
//
// With seconds shown it ticks every second. Without, it sleeps until just past
// the next minute boundary, so an idle bar wakes once a minute instead of 60
// times. GLib timers run on the monotonic clock, which stops during suspend and
// ignores wall clock changes, so a resume (logind PrepareForSleep) re-renders
// and re-aligns at once. Every tick computes the next delay from the wall clock
// again, so a manual clock change or an NTP step shows within a minute, and at
// once when the calendar opens. GLib has no signal for a wall clock step. A DST
// change needs nothing, because it does not move UTC time, and the tick at the minute
// boundary renders the new local time.
//
// The clock also carries the screencast indicator, a red recording dot left of the
// time while an app shares the screen. The clock is the one item on every
// shipped bar layout, the default top bar included, so the indicator shows
// wherever the user looks for the time.

import { SCREENCAST_ICON, SCREENCAST_TOOLTIP, watchScreencast } from '../../screencast.js';

// Milliseconds from `now` (a GLib.DateTime) to just past the next minute
// boundary. The 50 ms margin keeps a timer that fires a hair early from
// rendering the old minute; a timer is never armed for less than 50 ms.
export function msToNextMinute(now) {
    const secs = now.get_seconds(); // includes the fraction
    const ms = Math.ceil((60 - secs) * 1000) + 50;
    return Math.min(60_050, Math.max(50, ms));
}

export function enable(ctx) {
    const { Gtk, GLib, Gio } = ctx;

    // KNOWN LIMIT: dataDir is per-UUID, so multiple clock placements share one
    // prefs file (last write wins). Proper isolation rides on the per-placement
    // instanceId the host doesn't mint yet (documented in CONFIG.md).
    const prefsPath = GLib.build_filenamev([ctx.dataDir, 'clock-prefs.json']);
    const loadPrefs = () => {
        try {
            const [ok, bytes] = GLib.file_get_contents(prefsPath);
            if (ok) {
                const p = JSON.parse(new TextDecoder().decode(bytes));
                if (p && typeof p === 'object') return p;
            }
        } catch (e) { /* first run / unreadable — defaults below */ }
        return {};
    };
    const saved = loadPrefs();
    const prefs = {
        twelveHour: saved.twelveHour ?? (ctx.settings?.format === '12h'),
        seconds: saved.seconds ?? (ctx.settings?.seconds === true),
        date: saved.date ?? (ctx.settings?.date !== false),
        weeks: saved.weeks ?? (ctx.settings?.weeks === true),
    };
    const savePrefs = () => {
        try {
            GLib.file_set_contents(prefsPath, `${JSON.stringify(prefs, null, 2)}\n`);
        } catch (e) {
            ctx.logError(e, 'clock: could not write clock-prefs.json');
        }
    };

    const timeFmt = () => (prefs.twelveHour
        ? (prefs.seconds ? '%l:%M:%S %p' : '%l:%M %p')
        : (prefs.seconds ? '%H:%M:%S' : '%H:%M'));
    const fmtOf = () => (prefs.date ? `%a %e %b  ${timeFmt()}` : timeFmt());

    // `layout: "stacked"` is fixed per placement (no popover toggle): the bar it
    // sits on was sized for it.
    const stacked = ctx.settings?.layout === 'stacked';
    const label = new Gtk.Label({ label: '' });
    const dateLabel = new Gtk.Label({ label: '', visible: false });
    if (stacked) {
        label.add_css_class('clock-stacked-line');
        dateLabel.add_css_class('clock-stacked-line');
    }
    const castIcon = new Gtk.Image({ icon_name: SCREENCAST_ICON, pixel_size: 14, visible: false });
    castIcon.add_css_class('screencast-indicator');
    castIcon.set_tooltip_text(SCREENCAST_TOOLTIP);
    castIcon.update_property([Gtk.AccessibleProperty.LABEL], [SCREENCAST_TOOLTIP]);
    const row = new Gtk.Box({ spacing: 6 });
    row.append(castIcon);
    if (stacked) {
        const lines = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, valign: Gtk.Align.CENTER });
        lines.append(label);
        lines.append(dateLabel);
        row.append(lines);
    } else {
        row.append(label);
    }
    const button = new Gtk.Button({ child: row });
    button.add_css_class('flat');
    // A button with its own child widget has to name itself (Gtk.Button.set_child):
    // the time, and while a screencast runs, that the screen is being shared.
    let sharing = false;
    let lastLabel = '';
    const describe = () => {
        button.update_property([Gtk.AccessibleProperty.LABEL],
            [sharing ? `${lastLabel}. ${SCREENCAST_TOOLTIP}` : lastLabel]);
        button.set_tooltip_text(sharing ? SCREENCAST_TOOLTIP : null);
    };
    ctx.onCleanup(watchScreencast(Gio, (on) => {
        sharing = on;
        castIcon.set_visible(on);
        describe();
    }, (e) => ctx.logError(e, 'clock: screencast indicator threw')));

    const tidy = (s) => (s || '').replace(/\s+/g, ' ').trim();
    const fmtNow = () => GLib.DateTime.new_now_local().format(fmtOf());
    const render = () => {
        let text;
        if (stacked) {
            const now = GLib.DateTime.new_now_local();
            const time = tidy(now.format(timeFmt()));
            const date = prefs.date ? tidy(now.format('%x')) : '';
            text = date ? `${time} ${date}` : time;
            if (text === lastLabel) return;
            label.set_label(time);
            dateLabel.set_label(date);
            dateLabel.set_visible(!!date);
        } else {
            text = tidy(fmtNow());
            if (text === lastLabel) return;
            label.set_label(text);
        }
        lastLabel = text;
        describe();
    };

    // One timer at a time. Arming a new one bumps `timerGen`; an older timer that
    // still fires sees the mismatch and removes itself. That avoids source_remove
    // on host-tracked ids, which the host prunes on its own.
    let timerGen = 0;
    const arm = () => {
        const gen = ++timerGen;
        if (prefs.seconds) {
            ctx.timeoutAddSeconds(1, () => {
                if (gen !== timerGen) return GLib.SOURCE_REMOVE;
                render();
                return GLib.SOURCE_CONTINUE;
            });
            return;
        }
        ctx.timeoutAdd(msToNextMinute(GLib.DateTime.new_now_local()), () => {
            if (gen === timerGen) {
                render();
                arm();
            }
            return GLib.SOURCE_REMOVE;
        });
    };
    render();
    arm();

    // Re-render on resume from suspend. The monotonic timer above did not count
    // the time asleep.
    let sleepSub = 0;
    try {
        sleepSub = Gio.DBus.system.signal_subscribe('org.freedesktop.login1',
            'org.freedesktop.login1.Manager', 'PrepareForSleep', '/org/freedesktop/login1', null,
            Gio.DBusSignalFlags.NONE, (_c, _s, _p, _i, _m, params) => {
                try {
                    if (params.get_child_value(0).get_boolean()) return; // going to sleep
                    render();
                    arm();
                } catch (e) {
                    ctx.logError(e, 'clock: resume handler threw');
                }
            });
    } catch (e) { /* no system bus: wall clock still right at the next minute */ }
    ctx.onCleanup(() => {
        timerGen++;
        if (sleepSub) Gio.DBus.system.signal_unsubscribe(sleepSub);
    });

    // --- calendar popover ---
    let popover = null;
    let calendar = null;
    let headerDay = null;
    const openCalendar = () => {
        if (!popover) {
            popover = new Gtk.Popover();
            popover.add_css_class('theshell-menu');
            popover.add_css_class('cal-popover');
            const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
            headerDay = new Gtk.Label({ xalign: 0 });
            headerDay.add_css_class('cal-header');
            v.append(headerDay);
            calendar = new Gtk.Calendar();
            calendar.add_css_class('cal-grid');
            calendar.set_show_week_numbers(prefs.weeks);
            v.append(calendar);

            // Inline clock settings — small switches, applied + persisted live.
            const mkToggle = (text, key, extra = null) => {
                const row = new Gtk.Box({ spacing: 8 });
                const l = new Gtk.Label({ label: text, xalign: 0, hexpand: true });
                l.add_css_class('dim-label');
                const sw = new Gtk.Switch({ active: prefs[key], valign: Gtk.Align.CENTER });
                sw.connect('notify::active', () => {
                    prefs[key] = sw.get_active();
                    savePrefs();
                    render();
                    if (key === 'seconds') arm();
                    extra?.();
                });
                row.append(l);
                row.append(sw);
                return row;
            };
            const sep = new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });
            sep.add_css_class('settings-row-sep');
            v.append(sep);
            v.append(mkToggle('Show seconds', 'seconds'));
            v.append(mkToggle('12-hour clock', 'twelveHour'));
            v.append(mkToggle('Week numbers', 'weeks', () => calendar.set_show_week_numbers(prefs.weeks)));

            const todayBtn = new Gtk.Button({ label: 'Today', halign: Gtk.Align.END });
            todayBtn.add_css_class('flat');
            todayBtn.connect('clicked', () => {
                const now = GLib.DateTime.new_now_local();
                calendar.set_date(now); // select_day is deprecated since 4.20
            });
            v.append(todayBtn);
            popover.set_child(v);
            popover.set_parent(button);
        }
        if (popover.get_visible()) {
            // Toggle: a second click on the clock dismisses.
            popover.popdown();
            return;
        }
        render(); // the wall clock may have been set since the last tick
        arm();
        const now = GLib.DateTime.new_now_local();
        headerDay.set_label(now.format('%A %e %B %Y').replace(/\s+/g, ' ').trim());
        calendar.set_date(now); // re-center on today at every open
        popover.popup();
    };
    ctx.connect(button, 'clicked', openCalendar);

    return button;
}

export function disable() {
    // ctx-tracked timers/handlers are freed by the host.
}
