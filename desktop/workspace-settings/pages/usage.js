// Usage history: which apps and features you use, on this computer only.
import Gtk from 'gi://Gtk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Pango from 'gi://Pango';
import { confirmDialog } from '../lib/dialog.js';
import { desktopAppIcon, onAccentChange } from '../../workspace-theme/accent-icons.js';
import {
    page, group, row, switchRow, comboRow, buttonRow, addRow, clearCard, setRowVisible, segmentedControl, setAppIcon,
    activeConfig, mutateConfig, runCmd, READ_TIMEOUT_MS, ROOT,
} from '../lib/widgets.js';
import {
    KEEP, KEEP_PROMPTS, SIZES, brief, choice, duration, level, monthSpan, monthWeeks, shiftMonth, summary, trend,
    usageConfig, weekStart,
} from '../lib/usage.js';
import { labOn } from '../lib/labs.js';
import { when } from '../lib/when.js';

const RANGES = [[7, '7 days'], [30, '30 days'], [365, '1 year'], [0, 'Everything'], ['calendar', 'Calendar']];
const APPS = 8;
const size = (n) => GLib.format_size(Math.round(n));
const times = (n) => (n === 1 ? 'once' : n === 2 ? 'twice' : `${n.toLocaleString()} times`);
const date = (day, format = '%-d %B') => GLib.DateTime.new_from_unix_utc(day * 86400).format(format);
const program = () => GLib.getenv('WORKSPACE_USAGE_BIN') || `${ROOT}/workspace-usage`;

async function ask(...args) {
    const result = await runCmd([program(), ...args], { timeoutMs: READ_TIMEOUT_MS });
    if (!result.ok) throw new Error(result.stderr?.trim() || 'workspace-usage failed');
    return result.stdout.trim() ? JSON.parse(result.stdout) : null;
}

/** Resolve names and icons only for the app ids shown, avoiding retaining all desktop entries. */
function resolveApps(ids, cache) {
    const missing = new Set();
    for (const id of ids) {
        const key = id.toLowerCase();
        if (cache.has(key)) continue;
        // Direct lookup hits exact .desktop ids without scanning every installed app.
        const direct = Gio.DesktopAppInfo.new(`${id}.desktop`) ?? (key !== id ? Gio.DesktopAppInfo.new(`${key}.desktop`) : null);
        if (direct) {
            cache.set(key, { name: direct.get_display_name(), icon: desktopAppIcon(direct) });
        } else {
            missing.add(key);
        }
    }
    if (!missing.size) return;
    const found = new Map();
    for (const info of Gio.AppInfo.get_all()) {
        const file = (info.get_id() ?? '').replace(/\.desktop$/, '').toLowerCase();
        const wm = info.get_startup_wm_class?.()?.toLowerCase();
        if (missing.has(file) && (info.should_show() || !found.has(file))) {
            found.set(file, { name: info.get_display_name(), icon: desktopAppIcon(info) });
        }
        if (wm && missing.has(wm) && !found.has(wm)) {
            found.set(wm, { name: info.get_display_name(), icon: desktopAppIcon(info) });
        }
    }
    for (const key of missing) {
        cache.set(key, found.get(key) ?? null);
    }
}

/** Bars over time in the accent colour. Each bar says its value under the pointer. */
function chart(bars, text, name) {
    const area = new Gtk.DrawingArea({ content_height: 96, hexpand: true, has_tooltip: true, css_classes: ['usage-chart'],
        accessible_role: Gtk.AccessibleRole.IMG });
    const most = Math.max(...bars.map((b) => b.value), 0);
    area.update_property([Gtk.AccessibleProperty.LABEL], [`${name}. At most ${text(most)}.`]);
    const span = (width) => Math.min(width / bars.length, 40);
    area.set_draw_func((_a, cr, width, height) => {
        const c = area.get_color();
        const slot = span(width);
        const gap = slot > 6 ? 2 : slot > 3 ? 1 : 0;
        bars.forEach((b, i) => {
            const h = most ? Math.max(b.value ? 2 : 1, Math.round(b.value / most * height)) : 1;
            cr.setSourceRGBA(c.red, c.green, c.blue, b.value ? c.alpha : c.alpha * 0.25);
            const r = Math.min(3, (slot - gap) / 2, h / 2);
            const [x, y, w] = [i * slot, height - h, slot - gap];
            cr.newSubPath();
            cr.arc(x + r, y + r, r, Math.PI, 1.5 * Math.PI);
            cr.arc(x + w - r, y + r, r, 1.5 * Math.PI, 2 * Math.PI);
            cr.lineTo(x + w, height);
            cr.lineTo(x, height);
            cr.closePath();
            cr.fill();
        });
        cr.$dispose();
    });
    area.connect('query-tooltip', (_a, x, _y, _k, tip) => {
        const b = bars[Math.floor(x / span(area.get_width()))];
        if (!b) return false;
        tip.set_text(`${b.from === b.to ? date(b.from, '%A, %-d %B') : `${date(b.from)} to ${date(b.to)}`}: ${b.value ? text(b.value) : 'nothing'}`);
        return true;
    });
    const box = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 6, css_classes: ['settings-row'] });
    box.append(area);
    const ends = new Gtk.Box();
    const end = (day, xalign) => new Gtk.Label({ label: date(day), xalign, hexpand: true, css_classes: ['dim-label', 'settings-row-subtitle'] });
    ends.append(end(bars[0].from, 0));
    if (bars.length > 1 && bars.length * 40 >= 560) ends.append(end(bars.at(-1).to, 1));
    box.append(ends);
    return box;
}

/** A month with one button per day, stronger in colour the longer apps were used. */
function monthCard({ at, data, firstDay, picked, onMonth, onDay }) {
    const secs = new Map(data.days.filter((d) => d.kind === 'app').map((d) => [d.day, d.secs]));
    const most = Math.max(...secs.values(), 0);
    const used = new Set(data.days.map((d) => d.day));
    const [from, to] = monthSpan(at);
    const all = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 10, css_classes: ['settings-row', 'usage-month'] });

    const head = new Gtk.Box({ spacing: 8 });
    const step = (icon_name, label, by, sensitive) => {
        const b = new Gtk.Button({ icon_name, tooltip_text: label, sensitive, css_classes: ['flat', 'usage-step'] });
        b.connect('clicked', () => onMonth(shiftMonth(at, by)));
        return b;
    };
    head.append(step('go-previous-symbolic', 'Previous month', -1, data.first !== null && data.first < from));
    head.append(new Gtk.Label({ label: date(from, '%B %Y'), hexpand: true, css_classes: ['settings-row-title'] }));
    head.append(step('go-next-symbolic', 'Next month', 1, to < data.today));
    all.append(head);

    const grid = new Gtk.Grid({ column_homogeneous: true, column_spacing: 6, row_spacing: 6 });
    const weeks = monthWeeks(at, firstDay);
    // 4 January 1970 was a Sunday.
    for (let i = 0; i < 7; i++) grid.attach(new Gtk.Label({ label: date(3 + (firstDay + i) % 7, '%a'), css_classes: ['dim-label', 'usage-weekday'] }), i, 0, 1, 1);
    weeks.forEach((week, y) => week.forEach((day, x) => {
        if (day === null) return;
        const time = secs.get(day) ?? 0;
        const face = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, valign: Gtk.Align.CENTER });
        face.append(new Gtk.Label({ label: date(day, '%-d'), css_classes: day === data.today ? ['usage-today'] : [] }));
        face.append(new Gtk.Label({ label: brief(time), css_classes: ['usage-time'] }));
        const button = new Gtk.ToggleButton({ child: face, active: day === picked, sensitive: used.has(day),
            css_classes: ['flat', 'usage-day', `usage-level-${level(time, most)}`] });
        const says = `${date(day, '%A, %-d %B')}: ${time ? duration(time) : 'nothing'}`;
        button.tooltip_text = says;
        button.update_property([Gtk.AccessibleProperty.LABEL], [says]);
        button.connect('clicked', () => onDay(day === picked ? null : day));
        grid.attach(button, x, y + 1, 1, 1);
    }));
    all.append(grid);
    return all;
}

function build(ctx) {
    const { widget, box } = page('Usage history',
        'See which apps and features you use, and which you do not need. It stays on this computer.');
    let closed = false, applying = false, run = 0, range = 30, allApps = false, asking = false;
    // The calendar: the month shown, the day picked in it, and the first day of the week.
    let month = null, picked = null, firstDay = null;
    const appCache = new Map();
    const appOf = (id) => appCache.get(id.toLowerCase()) ?? { name: id, icon: null };
    const config = () => { const doc = activeConfig(); return usageConfig(doc === 'corrupt' ? {} : doc); };
    const save = async (patch) => {
        if (applying || closed) return;
        if (!mutateConfig((doc) => { doc.usage = { ...doc.usage, ...patch }; })) ctx.oops('Could not save the usage history settings.');
        settings();
        // A shorter time or a smaller size counts right away.
        if (!('enabled' in patch)) await ask('tidy').catch(() => {});
        load();
    };
    const enabled = switchRow('Keep a usage history',
        'Counts how long you use each app and how often you use a feature. Never saves window titles, websites, pictures or what you type.',
        false, (on) => save({ enabled: on }));
    const prompts = switchRow('Save what I ask the Magic Cursor', 'Keeps the text of each message. It can hold private things.',
        false, (on) => save({ prompts: on }));
    box.append(group(null, [enabled, prompts]));

    const picker = segmentedControl(RANGES.map(([value, label]) => ({ value, label })), { onSelect: (v) => { range = v; month = picked = null; load(); } });
    picker.setValue(range);
    picker.widget.halign = Gtk.Align.START;
    box.append(picker.widget);
    const empty = group(null, [row('Nothing to show yet', 'Workspace saves what it counted every ten minutes, and when you log out.')]);
    box.append(empty);

    const results = new Gtk.Box({ orientation: Gtk.Orientation.VERTICAL, spacing: 22 });
    box.append(results);

    const keep = comboRow('Keep the history for', null, KEEP.map(([, l]) => l), 2, (i) => save({ keepDays: KEEP[i][0] }));
    const keepPrompts = comboRow('Keep messages for', null, KEEP_PROMPTS.map(([, l]) => l), 1, (i) => save({ promptDays: KEEP_PROMPTS[i][0] }));
    const limit = comboRow('Use at most', 'When it is full, the oldest messages go first, then the oldest days.', SIZES.map(([, l]) => l), 1,
        (i) => save({ maxMB: SIZES[i][0] }));
    const clear = buttonRow('Delete everything', ' ', 'Delete', () => {
        if (asking) return;
        asking = true;
        confirmDialog(ctx.getWindow(), {
            message: 'Delete the whole usage history?',
            detail: 'This deletes all counts and all saved messages. You cannot undo this.',
            action: 'Delete',
        }).then((yes) => {
            asking = false;
            if (!yes || closed) return;
            // The Core forgets what it has not saved yet, else that would come back.
            if (config().enabled && !mutateConfig((doc) => { doc.usage = { ...doc.usage, cleared: Date.now() }; })) return ctx.oops('Could not delete the usage history.');
            ask('delete').catch(() => ctx.oops('Could not delete the usage history.')).then(load);
        });
    });
    clear.get_last_child().add_css_class('destructive-action');
    box.append(group('Space', [keep, keepPrompts, limit, clear]));

    function settings() {
        const c = config();
        applying = true;
        enabled._switch.active = c.enabled;
        prompts._switch.active = c.prompts;
        prompts.sensitive = c.enabled;
        keep._dropdown.selected = choice(KEEP, c.keepDays);
        keepPrompts._dropdown.selected = choice(KEEP_PROMPTS, c.promptDays);
        setRowVisible(keepPrompts, c.prompts);
        limit._dropdown.selected = choice(SIZES, c.maxMB);
        applying = false;
    }

    const amount = (label) => new Gtk.Label({ label, css_classes: ['restore-time'], valign: Gtk.Align.CENTER });

    /** Show another month or day without losing the place on the page. */
    function pick(at, day) {
        month = at;
        picked = day;
        load();
    }

    function draw(data, texts, of) {
        const doc = activeConfig();
        const calendar = range === 'calendar';
        const s = calendar ? summary(of.data, of.to - of.from + 1, (lab) => labOn(doc, lab), of.to)
            : summary(data, range, (lab) => labOn(doc, lab));
        clearCard(results);
        // A month or a day against the same number of days before it says little.
        const before = (now, old, text) => (calendar ? '' : trend(now, old, text) ?? '');

        if (calendar) {
            const card = group('Calendar', [], picked !== null ? `Below is only ${date(picked, '%A, %-d %B')}. Click it again for the whole month.`
                : 'Below is the whole month. Click a day to see only that day.');
            addRow(card._card, monthCard({ at: month, data, firstDay, picked,
                onMonth: (at) => pick(at, null), onDay: (d) => pick(month, d) }));
            results.append(card);
        }

        if (s.apps.length) {
            const shownApps = s.apps.slice(0, allApps ? 100 : APPS);
            resolveApps(shownApps.map((a) => a.name), appCache);
            const card = group('Time in apps', [], [`${duration(s.secs)} in total.`, before(s.secs, s.secsBefore, duration) && `${before(s.secs, s.secsBefore, duration)}.`].filter(Boolean).join(' '));
            if (!calendar) addRow(card._card, chart(s.appDays, duration, 'Time in apps for each day'));
            for (const a of shownApps) {
                const app = appOf(a.name);
                const end = new Gtk.Box({ spacing: 12 });
                end.append(new Gtk.ProgressBar({ fraction: a.secs / s.apps[0].secs, width_request: 120, valign: Gtk.Align.CENTER }));
                const time = amount(duration(a.secs));
                time.width_chars = 10;
                time.xalign = 1;
                end.append(time);
                const line = row(app.name, null, end);
                line._title.ellipsize = Pango.EllipsizeMode.END;
                const icon = new Gtk.Image({ pixel_size: 24 });
                setAppIcon(icon, app.icon);
                line.prepend(icon);
                addRow(card._card, line);
            }
            if (!allApps && s.apps.length > APPS)
                addRow(card._card, buttonRow(`${s.apps.length - APPS} more apps`, null, 'Show all', () => { allApps = true; draw(data, texts, of); }));
            results.append(card);
        }

        const feature = (f, subtitle, end) => {
            const line = row(f.title, subtitle, end);
            line.prepend(new Gtk.Image({ icon_name: f.icon, pixel_size: 18 }));
            return line;
        };
        if (s.used.length) {
            results.append(group('Features you use', s.used.map((f) => feature(f, before(f.n, f.before, (n) => n.toLocaleString()) || null, amount(times(f.n))))));
        }
        if (s.unused.length) {
            results.append(group('Not used', s.unused.map((f) => {
                const open = new Gtk.Button({ label: 'Open settings' });
                open.connect('clicked', () => ctx.openPage(f.page));
                return feature(f, f.last ? `Last used on ${date(f.last, '%-d %B %Y')}.` : null, open);
            }), range !== 0 ? 'Not once in this time. Turn off what you do not need.' : 'Never used since the history began.'));
        }
        if (s.scratch.length) {
            const card = group('Scratch space', [], `Cleanups freed ${size(s.freed)} and deleted ${s.items.toLocaleString()} ${s.items === 1 ? 'item' : 'items'}.`);
            if (!calendar) addRow(card._card, chart(s.scratchDays, size, 'Space freed for each day'));
            for (const c of s.scratch) addRow(card._card, row(c.name, `${c.n.toLocaleString()} ${c.n === 1 ? 'item' : 'items'}`, amount(size(c.bytes))));
            results.append(card);
        }
        if (texts.length && !calendar) {
            const now = GLib.DateTime.new_now_local();
            results.append(group('Messages to the Magic Cursor', texts.slice(0, 20).map((p) => {
                const line = row(p.text.replace(/\s+/g, ' '), when(p.time, now));
                line._title.wrap_mode = Pango.WrapMode.WORD_CHAR;
                line._title.lines = 2;
                line._title.ellipsize = Pango.EllipsizeMode.END;
                return line;
            })));
        }
        const some = data.first !== null && !!results.get_first_child();
        results.visible = picker.widget.visible = some;
        empty.visible = !some && config().enabled;
        clear._subtitle.label = data.bytes ? `The file uses ${size(data.bytes)}.` : 'Nothing is saved.';
        clear.sensitive = data.bytes > 0;
    }

    async function load() {
        const mine = ++run;
        try {
            let data, of = null;
            if (range === 'calendar') {
                // runCmd asks for English answers. The week has to follow the user's own region.
                firstDay ??= weekStart((await runCmd(['env', `LC_ALL=${GLib.getenv('LC_ALL') ?? ''}`, 'locale', '-k', 'first_weekday', 'week-1stday'],
                    { timeoutMs: READ_TIMEOUT_MS })).stdout);
                const now = GLib.DateTime.new_now_local();
                month ??= { year: now.get_year(), month: now.get_month() - 1 };
                const [from, last] = monthSpan(month);
                data = await ask('between', `${from}`, `${last}`);
                const to = Math.min(last, data.today ?? last);
                of = picked === null ? { data, from, to } : { data: await ask('between', `${picked}`, `${picked}`), from: picked, to: picked };
            } else {
                data = await ask('show', `${range}`);
            }
            const texts = data.prompts && !of ? await ask('prompts') : [];
            if (!closed && mine === run) draw(data, texts, of);
        } catch (e) {
            if (closed || mine !== run) return;
            results.visible = picker.widget.visible = empty.visible = false;
            clear._subtitle.label = /newer Workspace/.test(e.message) ? 'A newer version of Workspace wrote this history. Update Workspace to see it.'
                : 'Could not read the history.';
        }
    }
    widget.connect('map', () => { settings(); load(); });
    widget.connect('unmap', () => {
        run++;
        clearCard(results);
    });
    const stopAccent = onAccentChange(() => {
        appCache.clear();
        if (widget.get_mapped()) load();
    });
    ctx.onTeardown(() => { closed = true; stopAccent(); appCache.clear(); });
    return widget;
}

export default {
    id: 'usage',
    title: 'Usage history',
    icon: 'document-open-recent-symbolic',
    group: 'Security',
    keywords: ['usage', 'history', 'calendar', 'month', 'day', 'statistics', 'stats', 'screen time', 'tracking', 'trends', 'how often', 'privacy', 'unused'],
    sections: [
        { title: 'Keep a usage history', keywords: ['track', 'screen time', 'app time', 'count'] },
        { title: 'Save what I ask the Magic Cursor', keywords: ['prompts', 'messages'] },
        { title: 'Keep the history for', keywords: ['retention', 'days', 'forever'] },
        { title: 'Use at most', keywords: ['size', 'limit', 'storage', 'database'] },
    ],
    build,
};
