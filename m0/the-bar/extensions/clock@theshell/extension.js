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
//     "weeks": true }            // default false; calendar week numbers
// The popover toggles override them, persisted per-instance in dataDir
// (clock-prefs.json) — same local-state pattern as the dock's pins.
//
// Ticks once per second either way; renders only when the visible text would
// change (every tick with seconds on, on the minute otherwise), so DST jumps
// and manual clock changes are always picked up within a second.

export function enable(ctx) {
    const { Gtk, GLib } = ctx;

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

    const fmtOf = () => {
        const t = prefs.twelveHour
            ? (prefs.seconds ? '%l:%M:%S %p' : '%l:%M %p')
            : (prefs.seconds ? '%H:%M:%S' : '%H:%M');
        return prefs.date ? `%a %e %b  ${t}` : t;
    };

    const label = new Gtk.Label({ label: '' });
    const button = new Gtk.Button({ child: label });
    button.add_css_class('flat');

    const fmtNow = () =>
        GLib.DateTime.new_now_local().format(fmtOf()).replace(/\s+/g, ' ').trim();
    let lastLabel = '';
    const render = () => {
        lastLabel = fmtNow();
        label.set_label(lastLabel);
    };
    render();
    ctx.timeoutAddSeconds(1, () => {
        if (prefs.seconds) {
            render();
        } else {
            // Compare the FORMATTED value, not just the minute: an hour/day/DST/
            // manual time change can keep the same minute yet need a redraw
            // (bot review).
            const label = fmtNow();
            if (label !== lastLabel) {
                lastLabel = label;
                render();
            }
        }
        return GLib.SOURCE_CONTINUE;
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
