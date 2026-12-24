import { barPopover } from '../../popover.js';

// Clock, GNOME style: "Mon 18 Aug 10:42" in the bar. A click opens a calendar
// popover: a month grid (Gtk.Calendar, which brings the locale's week start
// and month navigation), a long-form today header, a Today button, and a
// collapsed "Clock settings" row that expands in place, like the quick settings
// panels, into switches for seconds, 12-hour, and CALENDAR WEEK numbers
// (standard week-planning in Germany and much of Europe; GTK ships them behind
// a flag).
//
// Per-placement settings (items[].settings) provide the DEFAULTS:
//   { "format": "12h" | "24h",   // default 24h
//     "seconds": true,           // default false (GNOME shows none)
//     "date": false,             // default true; false = time only
//     "weeks": true,             // default false; calendar week numbers
//     "layout": "stacked" }      // default one line; "stacked" puts the time
//                                // over the short numeric date (the locale's %x)
// The popover and Date & time share overrides across all placements.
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

import { clockPrefs } from '../../clock-prefs.js';
import {
    SCREENCAST_ICON, SCREENCAST_TOOLTIP, VOICE_PROPERTY, VOICE_TOOLTIP,
    stopVoiceWork, watchCoreFlag, watchScreencast,
} from '../../screencast.js';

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

    const store = clockPrefs(ctx, ctx.dataDir);
    try {
        ctx.onCleanup(store.watch(() => refresh()));
    } catch (e) {
        ctx.logError(e, 'clock: could not watch preferences');
    }
    let prefs = store.load(ctx.settings);
    const showDate = ctx.settings?.date !== false;

    const timeFmt = () => (prefs.twelveHour
        ? (prefs.seconds ? '%l:%M:%S %p' : '%l:%M %p')
        : (prefs.seconds ? '%H:%M:%S' : '%H:%M'));
    const fmtOf = () => (showDate ? `%a %e %b  ${timeFmt()}` : timeFmt());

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

    // Voice's sign: a red dot and the word Voice, left of the clock, while a
    // Voice task looks at or uses the screens. It is a button of its own, so a
    // click stops Voice and never opens the calendar.
    const voiceIcon = new Gtk.Image({ icon_name: SCREENCAST_ICON, pixel_size: 14 });
    voiceIcon.add_css_class('screencast-indicator');
    const voiceRow = new Gtk.Box({ spacing: 4 });
    voiceRow.append(voiceIcon);
    voiceRow.append(new Gtk.Label({ label: 'Voice' }));
    const voiceButton = new Gtk.Button({ child: voiceRow, visible: false });
    voiceButton.add_css_class('flat');
    voiceButton.add_css_class('voice-indicator');
    voiceButton.set_tooltip_text(VOICE_TOOLTIP);
    voiceButton.update_property([Gtk.AccessibleProperty.LABEL], [VOICE_TOOLTIP]);
    ctx.connect(voiceButton, 'clicked', () => stopVoiceWork(Gio,
        (e) => ctx.logError(e, 'clock: could not stop Voice')));
    ctx.onCleanup(watchCoreFlag(Gio, VOICE_PROPERTY, (on) => voiceButton.set_visible(on),
        (e) => ctx.logError(e, 'clock: Voice indicator threw')));

    const tidy = (s) => (s || '').replace(/\s+/g, ' ').trim();
    const fmtNow = () => GLib.DateTime.new_now_local().format(fmtOf());
    const render = () => {
        let text;
        if (stacked) {
            const now = GLib.DateTime.new_now_local();
            const time = tidy(now.format(timeFmt()));
            const date = showDate ? tidy(now.format('%x')) : '';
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

    // Cancel the previous timer immediately, including when seconds turn off.
    let timer = 0;
    const arm = () => {
        if (timer) ctx.timeoutRemove(timer);
        if (prefs.seconds) {
            timer = ctx.timeoutAddSeconds(1, () => {
                render();
                return GLib.SOURCE_CONTINUE;
            });
            return;
        }
        timer = ctx.timeoutAdd(msToNextMinute(GLib.DateTime.new_now_local()), () => {
            timer = 0;
            render();
            arm();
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
        if (sleepSub) Gio.DBus.system.signal_unsubscribe(sleepSub);
    });

    // --- calendar popover ---
    let popover = null;
    let calendar = null;
    let headerDay = null;
    const selectDate = (date) => {
        if (calendar.set_date) calendar.set_date(date);
        else calendar.select_day(date); // GTK before 4.20
    };
    const toggles = {};
    const refresh = () => {
        const next = store.load(ctx.settings);
        const reschedule = next.seconds !== prefs.seconds;
        if (!reschedule && next.twelveHour === prefs.twelveHour && next.weeks === prefs.weeks) return;
        prefs = next;
        render();
        if (reschedule) arm();
        calendar?.set_show_week_numbers(prefs.weeks);
        for (const sync of Object.values(toggles)) sync();
    };
    const openCalendar = () => {
        if (!popover) {
            popover = barPopover(Gtk);
            popover.add_css_class('workspace-menu');
            popover.add_css_class('cal-popover');
            const v = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 8 });
            headerDay = new Gtk.Label({ xalign: 0 });
            headerDay.add_css_class('cal-header');
            v.append(headerDay);
            calendar = new Gtk.Calendar();
            calendar.add_css_class('cal-grid');
            calendar.set_show_week_numbers(prefs.weeks);
            v.append(calendar);

            // Clock settings behind one collapsed row: the label and a chevron. A
            // click expands the switches in place, in a panel like the quick
            // settings ones. The rows are the bar menus' rows (.menu-item,
            // .menu-switch in bar.js), so the switches take the accent on any GTK
            // theme.
            const chevron = new Gtk.Image({ icon_name: 'pan-end-symbolic', pixel_size: 12 });
            chevron.add_css_class('menu-item-value');
            const headRow = new Gtk.Box({ spacing: 8 });
            headRow.append(new Gtk.Label({ label: 'Clock settings', xalign: 0, hexpand: true }));
            headRow.append(chevron);
            const head = new Gtk.Button({ child: headRow });
            head.add_css_class('menu-item');
            head.add_css_class('cal-settings-head');
            head.update_property([Gtk.AccessibleProperty.LABEL], ['Clock settings']);

            const list = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
            list.add_css_class('menu-sub');
            const rev = new Gtk.Revealer({
                child: list,
                reveal_child: false,
                transition_type: Gtk.RevealerTransitionType.SLIDE_DOWN,
                transition_duration: 120,
            });
            const setExpanded = (open) => {
                rev.set_reveal_child(open);
                chevron.set_from_icon_name(open ? 'pan-down-symbolic' : 'pan-end-symbolic');
                // GTK reads both states as ints. A JS boolean logs a GLib
                // critical and stores false.
                head.update_state([Gtk.AccessibleState.EXPANDED], [open ? 1 : 0]);
            };
            setExpanded(false);
            head.connect('clicked', () => setExpanded(!rev.get_reveal_child()));

            // One row per setting: the whole row is the click target (pointer,
            // Enter, Space) and the switch only shows the state, as in the bar menus.
            const checked = (on) => (on ? Gtk.AccessibleTristate.TRUE : Gtk.AccessibleTristate.FALSE);
            const mkToggle = (text, key) => {
                // The switch only draws the state. The row button is the one
                // switch in the accessibility tree.
                const sw = new Gtk.Switch({
                    can_target: false, can_focus: false, valign: Gtk.Align.CENTER,
                    accessible_role: Gtk.AccessibleRole.PRESENTATION,
                });
                sw.add_css_class('menu-switch');
                const r = new Gtk.Box({ spacing: 8 });
                r.append(new Gtk.Label({ label: text, xalign: 0, hexpand: true }));
                r.append(sw);
                const b = new Gtk.Button({ child: r, accessible_role: Gtk.AccessibleRole.SWITCH });
                b.add_css_class('menu-item');
                b.update_property([Gtk.AccessibleProperty.LABEL], [text]);
                toggles[key] = () => {
                    sw.set_active(prefs[key]);
                    b.update_state([Gtk.AccessibleState.CHECKED], [checked(prefs[key])]);
                };
                toggles[key]();
                b.connect('clicked', () => {
                    try {
                        store.set(key, !prefs[key]);
                        refresh();
                    } catch (e) {
                        ctx.logError(e, 'clock: could not save preference');
                    }
                });
                return b;
            };
            const sep = new Gtk.Separator({ orientation: Gtk.Orientation.HORIZONTAL });
            sep.add_css_class('settings-row-sep');
            v.append(sep);
            // The header and the revealer share one box with no spacing, so the
            // collapsed revealer adds no gap of its own above "Today".
            const settingsBox = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL });
            settingsBox.append(head);
            list.append(mkToggle('Show seconds', 'seconds'));
            list.append(mkToggle('12-hour clock', 'twelveHour'));
            list.append(mkToggle('Week numbers', 'weeks'));
            settingsBox.append(rev);
            v.append(settingsBox);

            const todayBtn = new Gtk.Button({ label: 'Today', halign: Gtk.Align.END });
            todayBtn.add_css_class('flat');
            todayBtn.connect('clicked', () => selectDate(GLib.DateTime.new_now_local()));
            v.append(todayBtn);
            popover.set_child(v);
            popover.set_parent(button);
            // Every open starts collapsed. The popover is hidden by now, so the
            // revealer closes without an animation.
            popover.connect('closed', () => setExpanded(false));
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
        selectDate(now);
        popover.popup();
    };
    ctx.connect(button, 'clicked', openCalendar);

    const outer = new Gtk.Box({ spacing: 2 });
    outer.append(voiceButton);
    outer.append(button);
    return outer;
}

export function disable() {
    // ctx-tracked timers/handlers are freed by the host.
}
