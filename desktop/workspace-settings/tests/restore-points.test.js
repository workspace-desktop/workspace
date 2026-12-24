// Headless checks for how the restore points list folds and labels points
// (lib/restore-points.js). No display and no files: points are plain objects.
//
//   dbus-run-session -- gjs -m desktop/workspace-settings/tests/restore-points.test.js
import System from 'system';
import GLib from 'gi://GLib';
import {
    BURST_GAP_SECONDS, burstText, burstWhen, clockText, dayLabel, foldBursts, pointTime,
    reasonText, sentenceWhen,
} from '../lib/restore-points.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

// A point taken at a local time, named the way the session names it (UTC stamp).
const at = (y, mo, d, h, mi, s, reason) => {
    const local = GLib.DateTime.new_local(y, mo, d, h, mi, s);
    return { name: `${local.to_utc().format('%Y%m%d-%H%M%S')}-${reason}`, reason };
};
const shape = (bursts) => bursts.map((b) => b.length).join(',');
const now = GLib.DateTime.new_local(2026, 12, 9, 12, 0, 0);

// --- Folding ---
{
    const a = at(2026, 12, 7, 19, 50, 0, 'pre-profile');
    const b = at(2026, 12, 7, 20, 0, 0, 'pre-profile');
    check('a gap of exactly ten minutes folds', shape(foldBursts([b, a])) === '2');
    check('the gap is ten minutes', BURST_GAP_SECONDS === 600);
    const c = at(2026, 12, 7, 20, 10, 1, 'pre-profile');
    check('ten minutes and one second starts a new burst', shape(foldBursts([c, b, a])) === '1,2');
}
{
    const pts = [
        at(2026, 12, 7, 19, 54, 0, 'pre-profile'),
        at(2026, 12, 7, 19, 52, 0, 'pre-profile'),
        at(2026, 12, 7, 19, 51, 0, 'pre-theme'),
        at(2026, 12, 7, 19, 50, 0, 'pre-profile'),
    ];
    const bursts = foldBursts(pts);
    check('a reason change splits the burst', shape(bursts) === '2,1,1');
    check('the points after the change do not join the earlier burst', bursts[2][0] === pts[3]);
}
{
    const one = at(2026, 12, 8, 19, 35, 0, 'pre-theme');
    const bursts = foldBursts([one]);
    check('a single point is a burst of one', shape(bursts) === '1' && bursts[0][0] === one);
    check('no points, no bursts', foldBursts([]).length === 0);
}
{
    const pts = [
        at(2026, 12, 7, 19, 54, 0, 'pre-profile'),
        at(2026, 12, 7, 19, 53, 0, 'manual'),
        at(2026, 12, 7, 19, 52, 0, 'pre-profile'),
    ];
    check('a manual point inside a burst stays on its own and splits it', shape(foldBursts(pts)) === '1,1,1');
    const twoManual = [at(2026, 12, 7, 19, 54, 0, 'manual'), at(2026, 12, 7, 19, 53, 0, 'manual')];
    check('manual points never fold with each other', shape(foldBursts(twoManual)) === '1,1');
}
{
    const odd = { name: 'not-a-stamp', reason: 'pre-profile' };
    const pts = [at(2026, 12, 7, 19, 54, 0, 'pre-profile'), odd, at(2026, 12, 7, 19, 53, 0, 'pre-profile')];
    check('a name without a time never folds', shape(foldBursts(pts)) === '1,1,1');
    check('a name without a time has no time', pointTime('not-a-stamp') === null);
}
{
    // The ten points from the report that asked for this.
    const pts = [
        at(2026, 12, 8, 19, 35, 36, 'pre-theme'),
        at(2026, 12, 8, 19, 30, 21, 'pre-theme'),
        at(2026, 12, 7, 19, 54, 30, 'pre-profile'),
        at(2026, 12, 7, 19, 52, 17, 'pre-profile'),
        at(2026, 12, 7, 19, 51, 50, 'pre-profile'),
        at(2026, 12, 7, 19, 51, 28, 'pre-profile'),
        at(2026, 12, 7, 19, 50, 58, 'pre-profile'),
        at(2026, 12, 7, 19, 50, 44, 'pre-profile'),
        at(2026, 12, 4, 22, 0, 6, 'pre-profile'),
        at(2026, 12, 2, 21, 32, 35, 'pre-theme'),
    ];
    const bursts = foldBursts(pts);
    check('ten points become four rows', shape(bursts) === '2,6,1,1');
    check('a burst ends with its earliest point', bursts[1][5] === pts[7]);
    const w = burstWhen(bursts[1], now);
    check('a burst names its day and time span', w.day === 'Monday 7 Dec' && w.times === '19:50 to 19:54');
    check('a burst within one day names the day once', JSON.stringify(burstWhen(bursts[0], now))
        === JSON.stringify({ day: 'Yesterday', times: '19:30 to 19:35' }));
    check('seconds tell apart points from the same minute', clockText(pointTime(pts[4].name), { seconds: true }) === '19:51:50'
        && clockText(pointTime(pts[5].name), { seconds: true }) === '19:51:28');
    check('a burst counts its points', burstText('pre-profile', 6) === '6 points before pre-made workspaces');
    check('a single point names its day and time', JSON.stringify(burstWhen(bursts[2], now))
        === JSON.stringify({ day: 'Friday 4 Dec', times: '22:00' }));
}

// --- Labels ---
{
    const t = (y, mo, d, h, mi) => GLib.DateTime.new_local(y, mo, d, h, mi, 0).to_unix();
    check('today', dayLabel(t(2026, 12, 9, 8, 0), now) === 'Today');
    check('yesterday', dayLabel(t(2026, 12, 8, 23, 59), now) === 'Yesterday');
    check('an older day in this year', dayLabel(t(2026, 12, 2, 21, 32), now) === 'Wednesday 2 Dec');
    check('another year names the year', dayLabel(t(2025, 12, 31, 10, 0), now) === 'Wednesday 31 Dec 2025');
    check('the clock is 24 h with a leading zero', clockText(t(2026, 12, 9, 9, 5)) === '09:05'
        && clockText(t(2026, 12, 9, 21, 5)) === '21:05');
    check('a sentence says yesterday', sentenceWhen(at(2026, 12, 8, 19, 35, 0, 'pre-theme'), now) === 'yesterday at 19:35');
    check('a sentence says on a day', sentenceWhen(at(2026, 12, 7, 19, 50, 0, 'pre-theme'), now) === 'on Monday 7 Dec at 19:50');
    const midnight = foldBursts([at(2026, 12, 8, 0, 3, 0, 'pre-theme'), at(2026, 12, 7, 23, 55, 0, 'pre-theme')]);
    check('a burst over midnight is one burst', shape(midnight) === '2');
    const mw = burstWhen(midnight[0], now);
    check('a burst over midnight names both days', mw.day === 'Monday 7 Dec' && mw.times === '23:55 to yesterday, 00:03');
    check('a known reason reads as a sentence', reasonText('pre-theme') === 'Before a theme change');
    check('an unknown reason shows as written', reasonText('custom-thing') === 'custom-thing'
        && burstText('custom-thing', 2) === '2 points, custom-thing');
}

if (failures) {
    print(`${failures} check(s) failed`);
    System.exit(1);
}
print('all restore points checks passed');
