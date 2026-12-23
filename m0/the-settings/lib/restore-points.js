// How the restore points list reads: English dates, reasons, and bursts.
//
// Trying four pre-made workspaces in a row takes four points within a few minutes,
// and a list of ten near-identical rows hides the one a person is after: the setup
// from before the first try. Points with the same reason, each taken within ten
// minutes of the one before, fold into one row whose Restore goes back to the
// earliest of them. Points saved by hand never fold, because each was a choice.
//
// Only GLib here, so tests/restore-points.test.js runs without a display.

import GLib from 'gi://GLib';

/** The longest gap, in seconds, between two points of one burst. */
export const BURST_GAP_SECONDS = 10 * 60;

const MONTHS = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const DAYS = ['Monday', 'Tuesday', 'Wednesday', 'Thursday', 'Friday', 'Saturday', 'Sunday'];

// One point, and several of them, for every reason the session and Settings write.
const REASONS = {
    good: ['After a session that stayed up', 'after sessions that stayed up'],
    manual: ['Saved by hand', 'saved by hand'],
    // The interrupted-restore error in snapshots.js quotes this one.
    'pre-restore': ['Replaced by a restore', 'replaced by restores'],
    'pre-profile': ['Before a pre-made workspace', 'before pre-made workspaces'],
    'pre-theme': ['Before a theme change', 'before theme changes'],
    'pre-plan9': ['Before the Plan 9 look', 'before the Plan 9 look'],
};

/** The reason as a subtitle for one point. An unknown reason shows as written. */
export function reasonText(reason) {
    return REASONS[reason]?.[0] || reason || '';
}

/** "6 points before pre-made workspaces". */
export function burstText(reason, count) {
    const many = REASONS[reason]?.[1];
    return many ? `${count} points ${many}` : `${count} points, ${reason || 'no reason given'}`;
}

/**
 * When a point was taken, in seconds since the epoch, from its directory name
 * `YYYYMMDD-HHMMSS-reason` (UTC). Null for a name that does not start that way.
 */
export function pointTime(name) {
    const m = /^(\d{4})(\d{2})(\d{2})-(\d{2})(\d{2})(\d{2})/.exec(String(name));
    if (!m) return null;
    const utc = GLib.DateTime.new_utc(+m[1], +m[2], +m[3], +m[4], +m[5], +m[6]);
    return utc ? utc.to_unix() : null;
}

/**
 * Fold points (newest first, each { name, reason, ... }) into bursts. Returns an
 * array of arrays, newest burst first, each burst newest point first, so a burst's
 * last element is the point its Restore takes.
 */
export function foldBursts(points, gap = BURST_GAP_SECONDS) {
    const out = [];
    let prevTime = null;
    for (const p of points) {
        const time = pointTime(p.name);
        const run = out[out.length - 1];
        const prev = run?.[run.length - 1];
        const joins = prev && time !== null && prevTime !== null
            && p.reason !== 'manual' && prev.reason === p.reason
            && prevTime - time >= 0 && prevTime - time <= gap;
        if (joins) run.push(p);
        else out.push([p]);
        prevTime = time;
    }
    return out;
}

const startOfDay = (dt) => GLib.DateTime.new_local(dt.get_year(), dt.get_month(), dt.get_day_of_month(), 0, 0, 0);

/** "Today", "Yesterday", "Monday 7 Dec", or "Monday 7 Dec 2025" for another year. */
export function dayLabel(unix, now = GLib.DateTime.new_now_local()) {
    const t = GLib.DateTime.new_from_unix_local(unix);
    const days = Math.round(startOfDay(now).difference(startOfDay(t)) / GLib.TIME_SPAN_DAY);
    if (days === 0) return 'Today';
    if (days === 1) return 'Yesterday';
    const base = `${DAYS[t.get_day_of_week() - 1]} ${t.get_day_of_month()} ${MONTHS[t.get_month() - 1]}`;
    return t.get_year() === now.get_year() ? base : `${base} ${t.get_year()}`;
}

/**
 * "19:35", or "19:35:36" with `seconds`, which tells apart the points of one burst
 * taken in the same minute. The page does not read the clock preference, so this
 * is always 24 h.
 */
export function clockText(unix, { seconds = false } = {}) {
    return GLib.DateTime.new_from_unix_local(unix).format(seconds ? '%H:%M:%S' : '%H:%M');
}

/**
 * When a point was taken, to go inside a sentence: "yesterday at 19:35", "on Monday
 * 7 Dec at 19:50". The name itself when it holds no time.
 */
export function sentenceWhen(point, now = GLib.DateTime.new_now_local()) {
    const t = pointTime(point.name);
    if (t === null) return `at ${point.name}`;
    const day = dayLabel(t, now);
    const lead = day === 'Today' || day === 'Yesterday' ? day.toLowerCase() : `on ${day}`;
    return `${lead} at ${clockText(t)}`;
}

/**
 * The day and the time span of a burst, as separate parts so the page can set the
 * times in tabular figures: { day: "Monday 7 Dec", times: "19:50 to 19:54" }. A
 * burst over midnight names both days in `times`.
 */
export function burstWhen(burst, now) {
    const newest = pointTime(burst[0].name);
    const oldest = pointTime(burst[burst.length - 1].name);
    if (newest === null || oldest === null) return { day: burst[0].name, times: '' };
    const day = dayLabel(oldest, now);
    if (burst.length === 1) return { day, times: clockText(oldest) };
    const lastDay = dayLabel(newest, now);
    const lastDayInText = lastDay === 'Today' || lastDay === 'Yesterday' ? lastDay.toLowerCase() : lastDay;
    const times = lastDay === day
        ? `${clockText(oldest)} to ${clockText(newest)}`
        : `${clockText(oldest)} to ${lastDayInText}, ${clockText(newest)}`;
    return { day, times };
}
