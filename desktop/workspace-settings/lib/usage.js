// The usage history as the page shows it. Pure, no gi imports.
// desktop/workspace-usage keeps the file and desktop/workspace-core/src/usage.rs counts.

/** The features the Core counts: id, name, icon, Settings page, what one use is, and its Labs feature. */
const FEATURES = [
    ['overview', 'Overview', 'view-grid-symbolic', 'multitasking'],
    ['app-grid', 'App grid', 'view-app-grid-symbolic', 'multitasking'],
    ['launcher', 'App launcher', 'system-search-symbolic', 'search'],
    ['switcher', 'Window switcher', 'focus-windows-symbolic', 'multitasking'],
    ['workspaces', 'Workspace switches', 'view-paged-symbolic', 'multitasking'],
    ['snap', 'Snapped windows', 'view-dual-symbolic', 'multitasking'],
    ['full-screen', 'Full screen shortcut', 'view-fullscreen-symbolic', 'keyboard'],
    ['screenshot', 'Screenshot tool', 'camera-photo-symbolic', 'keyboard'],
    ['recording', 'Screen recordings', 'media-record-symbolic', 'keyboard'],
    ['magic-cursor', 'Magic Cursor', 'input-mouse-symbolic', 'magic-cursor'],
    ['voice', 'Voice', 'audio-input-microphone-symbolic', 'voice', 'voice'],
    ['ai-workspaces', 'AI workspaces started', 'video-display-symbolic', 'agent-workspaces', 'agentWorkspaces'],
].map(([id, title, icon, page, lab = null]) => ({ id, title, icon, page, lab }));

export const KEEP = [[30, '30 days'], [90, '90 days'], [365, '1 year'], [1825, '5 years'], [0, 'Forever']];
export const KEEP_PROMPTS = [[7, '7 days'], [30, '30 days'], [90, '90 days'], [365, '1 year'], [0, 'Forever']];
export const SIZES = [[10, '10 MB'], [100, '100 MB'], [500, '500 MB'], [2000, '2 GB'], [0, 'No limit']];

/** `usage` in config.json, with the defaults of desktop/workspace-usage. */
export function usageConfig(doc) {
    const own = doc?.usage ?? {};
    const number = (v, d) => (Number.isInteger(v) && v >= 0 ? v : d);
    return { enabled: own.enabled === true, prompts: own.prompts === true,
        keepDays: number(own.keepDays, 365), promptDays: number(own.promptDays, 30), maxMB: number(own.maxMB, 100) };
}

/** The entry of `list` for a value from the file: the next longer one when it is not on the list. */
export function choice(list, value) {
    if (value === 0) return list.length - 1;
    const i = list.findIndex(([v]) => v === 0 || v >= value);
    return i < 0 ? list.length - 1 : i;
}

/** "3 h 20 min" for seconds. */
export function duration(secs) {
    const minutes = Math.round(secs / 60);
    if (minutes < 1) return 'under a minute';
    const h = Math.floor(minutes / 60);
    return [h && `${h} h`, (minutes % 60 || !h) && h < 100 && `${minutes % 60} min`].filter(Boolean).join(' ');
}

/** "12 more than before", or null when there is nothing to compare with. */
export function trend(now, before, text = String) {
    if (!before || now === before) return null;
    return `${text(Math.abs(now - before))} ${now > before ? 'more' : 'less'} than before`;
}

/** One value per day for a chart: [{ from, to, value }], without gaps, at most `most` bars. */
export function series(days, kind, key, from, today, most = 60) {
    const values = new Map();
    for (const d of days) {
        if (d.kind === kind) values.set(d.day, d[key]);
    }
    const length = today - from + 1;
    const step = Math.max(1, Math.ceil(length / most));
    const bars = [];
    for (let end = today; end >= from; end -= step) {
        let value = 0;
        const start = Math.max(from, end - step + 1);
        for (let day = start; day <= end; day++) value += values.get(day) ?? 0;
        bars.push({ from: start, to: end, value });
    }
    bars.reverse();
    return bars;
}

/**
 * What to show for `data`, the answer of `workspace-usage show`, over `range`
 * days (0 for everything), up to `to`. `on(lab)` says whether a Labs feature is on.
 */
export function summary(data, range, on = () => true, to = data.today) {
    const of = (kind) => data.totals.filter((t) => t.kind === kind);
    const from = range ? Math.max(to - range + 1, data.first ?? to) : data.first ?? to;
    // Only a full period before this one can be compared with it.
    const compare = !!range && data.first !== null && data.first <= to - 2 * range + 1;
    const apps = of('app').filter((a) => a.secs >= 30).sort((a, b) => b.secs - a.secs);
    const uses = new Map(of('use').map((u) => [u.name, u]));
    const features = FEATURES.filter((f) => !f.lab || on(f.lab) || uses.get(f.id)?.n).map((f) => {
        const u = uses.get(f.id);
        return { ...f, n: u?.n ?? 0, before: compare ? u?.before ?? 0 : 0, last: u?.last ?? null };
    });
    const scratch = of('scratch').filter((s) => s.n).sort((a, b) => b.bytes - a.bytes);
    const sum = (list, key) => list.reduce((n, x) => n + x[key], 0);
    return {
        from, apps, scratch, compare,
        secs: sum(of('app'), 'secs'), secsBefore: compare ? sum(of('app'), 'secsBefore') : 0,
        freed: sum(scratch, 'bytes'), items: sum(scratch, 'n'),
        used: features.filter((f) => f.n).sort((a, b) => b.n - a.n),
        // A few days say nothing about what somebody needs.
        unused: range !== 1 && data.first !== null && to - data.first >= 6 ? features.filter((f) => !f.n) : [],
        appDays: series(data.days, 'app', 'secs', from, to),
        scratchDays: series(data.days, 'scratch', 'bytes', from, to),
    };
}

// --- calendar --------------------------------------------------------------
// Days are counted from 1970, as the file does. Months are { year, month }, 0 for January.

const dayOf = (year, month, date) => Date.UTC(year, month, date) / 864e5;

export function monthOf(day) {
    const d = new Date(day * 864e5);
    return { year: d.getUTCFullYear(), month: d.getUTCMonth() };
}

/** The month `by` months later. */
export function shiftMonth({ year, month }, by) {
    return monthOf(dayOf(year, month + by, 1));
}

/** The first and last day of a month. */
export function monthSpan({ year, month }) {
    return [dayOf(year, month, 1), dayOf(year, month + 1, 0)];
}

/**
 * The weeks of a month, each with seven entries: a day, or null outside the
 * month. `weekStart` is 0 for Sunday, 1 for Monday.
 */
export function monthWeeks(at, weekStart = 1) {
    const [from, to] = monthSpan(at);
    // 1 January 1970 was a Thursday.
    const lead = (((from + 4) % 7 + 7) % 7 - weekStart + 7) % 7;
    const weeks = [];
    for (let start = from - lead; start <= to; start += 7)
        weeks.push(Array.from({ length: 7 }, (_, i) => (start + i >= from && start + i <= to ? start + i : null)));
    return weeks;
}

/** The first day of the week from `locale -k first_weekday week-1stday`, 0 for Sunday. */
export function weekStart(text) {
    const first = Number(/first_weekday=(\d)/.exec(text ?? '')?.[1]);
    const base = /week-1stday=(\d{4})(\d\d)(\d\d)/.exec(text ?? '');
    if (!first || !base) return 1;
    return (new Date(Date.UTC(+base[1], +base[2] - 1, +base[3])).getUTCDay() + first - 1) % 7;
}

/** How strong the colour of a day is, 0 to 4, against the busiest day shown. */
export function level(value, most) {
    return value > 0 && most > 0 ? Math.min(4, Math.max(1, Math.ceil(value / most * 4))) : 0;
}

/** A short time for a small space: "4 h", "35 m". */
export function brief(secs) {
    const minutes = Math.round(secs / 60);
    return minutes < 1 ? '' : minutes < 60 ? `${minutes} m` : `${Math.round(minutes / 60)} h`;
}
