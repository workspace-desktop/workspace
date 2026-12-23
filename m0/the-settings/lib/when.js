import GLib from 'gi://GLib';

/** "Today, 09:14" for seconds since 1970. */
export function when(seconds, now = GLib.DateTime.new_now_local()) {
    const then = GLib.DateTime.new_from_unix_local(seconds);
    const day = d => GLib.DateTime.new_local(d.get_year(), d.get_month(), d.get_day_of_month(), 12, 0, 0);
    const ago = Math.round(day(now).difference(day(then)) / GLib.TIME_SPAN_DAY);
    const name = ago === 0 ? 'Today' : ago === 1 ? 'Yesterday'
        : then.format(then.get_year() === now.get_year() ? '%-d %B' : '%-d %B %Y');
    return `${name}, ${then.format('%H:%M')}`;
}
