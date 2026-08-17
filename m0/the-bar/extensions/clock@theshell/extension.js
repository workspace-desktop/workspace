// Clock — GNOME-style: "Mon 18 Aug 10:42" in the bar, click for a calendar
// popover (month grid via Gtk.Calendar — locale-aware week start and
// navigation for free — with a long-form today header and a Today button).
//
// Per-placement settings (items[].settings):
//   { "format": "12h" | "24h",   // default 24h
//     "seconds": true,           // default false (GNOME shows none)
//     "date": false }            // default true; false = time only
//
// Ticks once per minute (aligned to the minute) unless seconds are shown.

export function enable(ctx) {
    const { Gtk, GLib } = ctx;

    const twelveHour = ctx.settings?.format === '12h';
    const showSeconds = ctx.settings?.seconds === true;
    const showDate = ctx.settings?.date !== false;

    const fmtTime = twelveHour
        ? (showSeconds ? '%l:%M:%S %p' : '%l:%M %p')
        : (showSeconds ? '%H:%M:%S' : '%H:%M');
    const fmt = showDate ? `%a %e %b  ${fmtTime}` : fmtTime;

    const label = new Gtk.Label({ label: '' });
    const button = new Gtk.Button({ child: label });
    button.add_css_class('flat');

    const render = () => {
        label.set_label(GLib.DateTime.new_now_local().format(fmt).replace(/\s+/g, ' ').trim());
    };
    render();
    if (showSeconds) {
        ctx.timeoutAddSeconds(1, () => {
            render();
            return GLib.SOURCE_CONTINUE;
        });
    } else {
        // A 1s heartbeat that re-renders only when the wall-clock MINUTE
        // changes: unlike a fixed 60s timer this never drifts and survives
        // DST jumps and manual clock changes (the check is a cheap compare).
        let lastMinute = -1;
        ctx.timeoutAddSeconds(1, () => {
            const m = GLib.DateTime.new_now_local().get_minute();
            if (m !== lastMinute) {
                lastMinute = m;
                render();
            }
            return GLib.SOURCE_CONTINUE;
        });
    }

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
            v.append(calendar);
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
