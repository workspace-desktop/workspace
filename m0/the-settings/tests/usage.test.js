// The sums behind the Usage history page. Run with node --test tests/usage.test.js
import test from 'node:test';
import assert from 'node:assert/strict';
import {
    KEEP, SIZES, brief, choice, duration, level, monthOf, monthSpan, monthWeeks, series, shiftMonth, summary, trend, usageConfig, weekStart,
} from '../lib/usage.js';

test('off and private without a clear yes', () => {
    assert.deepEqual(usageConfig(undefined), { enabled: false, prompts: false, keepDays: 365, promptDays: 30, maxMB: 100 });
    assert.deepEqual(usageConfig({ usage: { enabled: 1, keepDays: 0, maxMB: -1 } }),
        { enabled: false, prompts: false, keepDays: 0, promptDays: 30, maxMB: 100 });
});

test('a number from the file never shows as a shorter time', () => {
    assert.equal(KEEP[choice(KEEP, 200)][1], '1 year');
    assert.equal(KEEP[choice(KEEP, 0)][1], 'Forever');
    assert.equal(SIZES[choice(SIZES, 9999)][1], 'No limit');
});

test('times and changes', () => {
    assert.deepEqual([20, 60, 3600, 12000, 400000].map(duration), ['under a minute', '1 min', '1 h', '3 h 20 min', '111 h']);
    assert.equal(trend(12, 8), '4 more than before');
    assert.equal(trend(60, 3660, duration), '1 h less than before');
    assert.equal(trend(5, 0), null);
});

test('days without use are in the chart, and a long time gets fewer bars', () => {
    const days = [{ day: 10, kind: 'app', secs: 5 }, { day: 12, kind: 'app', secs: 7 }, { day: 12, kind: 'use', secs: 9 }];
    assert.deepEqual(series(days, 'app', 'secs', 10, 13).map((b) => b.value), [5, 0, 7, 0]);
    const year = series([{ day: 1, kind: 'app', secs: 1 }, { day: 365, kind: 'app', secs: 2 }], 'app', 'secs', 1, 365);
    assert.ok(year.length <= 60);
    assert.equal(year.reduce((n, b) => n + b.value, 0), 3);
    assert.equal(year[0].from, 1);
});

const total = (kind, name, o = {}) => ({ kind, name, n: 0, secs: 0, bytes: 0, before: 0, secsBefore: 0, last: 100, ...o });

test('what is used, not used and compared', () => {
    const data = { today: 100, first: 1, days: [], totals: [
        total('app', 'a', { secs: 600, secsBefore: 60 }), total('app', 'short', { secs: 5 }),
        total('use', 'overview', { n: 9, before: 4 }), total('use', 'snap', { before: 2, last: 80 }),
        total('scratch', 'builds', { n: 2, bytes: 50 }),
    ] };
    const s = summary(data, 7, (lab) => lab !== 'voice');
    assert.deepEqual(s.apps.map((a) => a.name), ['a']);
    assert.deepEqual(s.used.map((f) => [f.id, f.before]), [['overview', 4]]);
    assert.equal(s.unused.find((f) => f.id === 'snap').last, 80);
    assert.ok(s.unused.some((f) => f.id === 'ai-workspaces') && !s.unused.some((f) => f.id === 'voice'));
    assert.equal(s.secs, s.apps.reduce((n, a) => n + a.secs, 0) + 5, 'the total has the short ones too, as the one before does');
    assert.deepEqual([s.freed, s.items, s.secsBefore], [50, 2, 60]);
});

test('a young history names nothing as unused and compares nothing', () => {
    const s = summary({ today: 100, first: 97, days: [], totals: [total('use', 'overview', { n: 9, before: 4 })] }, 7);
    assert.deepEqual([s.unused, s.used[0].before, s.appDays.length], [[], 0, 4]);
    const none = summary({ today: 100, first: null, days: [], totals: [] }, 0);
    assert.deepEqual([none.apps, none.used, none.unused, none.appDays.length], [[], [], [], 1]);
});

test('the calendar has every day of a month under its weekday', () => {
    const at = { year: 2026, month: 11 }; // 1 December 2026 is a Tuesday
    const weeks = monthWeeks(at, 1);
    const [from, to] = monthSpan(at);
    assert.deepEqual(weeks[0], [null, from, from + 1, from + 2, from + 3, from + 4, from + 5]);
    assert.deepEqual(weeks.flat().filter((d) => d !== null).length, 31);
    assert.equal(weeks.at(-1)[3], to);
    assert.equal(monthWeeks(at, 0)[0].indexOf(from), 2);
    assert.equal(monthWeeks({ year: 2027, month: 1 }, 1).length, 4, 'February 2027 fills four weeks');
    assert.deepEqual([monthOf(from), monthOf(to), shiftMonth(at, 1), shiftMonth({ year: 2026, month: 0 }, -1)],
        [at, at, { year: 2027, month: 0 }, { year: 2025, month: 11 }]);
});

test('the week starts where the locale says', () => {
    assert.equal(weekStart('first_weekday=2\nweek-1stday=19971130\n'), 1);
    assert.equal(weekStart('first_weekday=1\nweek-1stday=19971130\n'), 0);
    assert.equal(weekStart('first_weekday=1\nweek-1stday=19971201\n'), 1);
    assert.equal(weekStart(undefined), 1);
});

test('a day gets a colour and a short time', () => {
    assert.deepEqual([0, 1, 50, 51, 100].map((v) => level(v, 100)), [0, 1, 2, 3, 4]);
    assert.deepEqual([10, 120, 5400 + 60, 36000].map(brief), ['', '2 m', '2 h', '10 h']);
});

test('one day of the calendar names nothing as unused', () => {
    const data = { today: 100, first: 1, days: [{ day: 50, kind: 'app', secs: 60 }], totals: [total('app', 'a', { secs: 60 })] };
    const s = summary(data, 1, undefined, 50);
    assert.deepEqual([s.from, s.secs, s.unused], [50, 60, []]);
    assert.equal(summary(data, 30, undefined, 60).from, 31);
});
