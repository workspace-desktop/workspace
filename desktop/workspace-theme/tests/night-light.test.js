// Night light's config rules and status lines (night-light.js, no gi
// imports), and the quick settings' copies of them.
// Run: node desktop/workspace-theme/tests/night-light.test.js
import assert from 'node:assert/strict';

import {
    WARMTH, PREVIEW_STEP_MS, mergeNightLight, normalizeNightLight, parseState, parseTime, scheduleText, statusText,
} from '../night-light.js';
import * as qs from '../../workspace-bar/extensions/system-control@workspace/extension.js';

// Times.
assert.equal(parseTime('7:05'), '07:05');
assert.equal(parseTime('23:59'), '23:59');
for (const bad of ['24:00', '12:60', '1200', '', null, 7]) assert.equal(parseTime(bad), null, String(bad));

// Defaults and clamps match the Core (workspace-core/src/nightlight.rs parse_cfg).
assert.deepEqual(normalizeNightLight(undefined), {
    enabled: false, temperature: 4000, schedule: 'sunset', from: '20:00', to: '07:00',
});
assert.deepEqual(normalizeNightLight({ enabled: 'yes', temperature: 900, schedule: 'x', from: '25:00', to: '6:30' }), {
    enabled: false, temperature: 1700, schedule: 'sunset', from: '20:00', to: '06:30',
});
assert.equal(normalizeNightLight({ temperature: 9999 }).temperature, 6500);
assert.equal(WARMTH.default, 4000);

// A merge keeps keys it does not touch, including unknown ones, and drops
// invalid values instead of writing them.
{
    const raw = { enabled: false, temperature: 3500, custom: 1 };
    const out = mergeNightLight(raw, { enabled: true, from: 'soon', schedule: 'manual' });
    assert.deepEqual(out, { enabled: true, temperature: 3500, custom: 1, schedule: 'manual' });
    assert.notEqual(out, raw);
    assert.deepEqual(mergeNightLight(null, { temperature: 2000.4 }), { temperature: 2000 });
    assert.deepEqual(mergeNightLight([], { schedule: 'never' }), {});
}

const base = {
    enabled: true, temperature: 4000, schedule: 'sunset', from: '20:00', to: '07:00',
    warm: false, nextChange: '15:52', sunrise: '08:07', sunset: '15:52', polar: null,
    zone: 'Europe/Berlin', located: true, usingManualTimes: false, supported: true,
};

// The pill's line.
assert.equal(statusText({ ...base, enabled: false }), '');
assert.equal(statusText(null), '');
assert.equal(statusText(base), 'Starts at 15:52');
assert.equal(statusText({ ...base, warm: true, nextChange: '08:08' }), 'On until 08:08');
assert.equal(statusText({ ...base, warm: true, schedule: 'always', nextChange: null }), 'On');
assert.equal(statusText({ ...base, polar: 'day', nextChange: null }), 'The sun does not set today');
assert.equal(statusText({ ...base, supported: false }), 'Not supported by these screens');

// The schedule line.
assert.equal(scheduleText(base), 'Sunset 15:52, sunrise 08:07 (estimated for Europe/Berlin).');
assert.equal(scheduleText({ ...base, schedule: 'manual', from: '21:00' }), 'From 21:00 to 07:00.');
assert.equal(scheduleText({ ...base, schedule: 'always' }), 'On all day while night light is on.');
assert.equal(scheduleText({ ...base, zone: 'UTC', located: false, usingManualTimes: true }),
    'UTC has no location, so night light uses 20:00 to 07:00.');
assert.equal(scheduleText({ ...base, polar: 'night', sunrise: null, sunset: null }),
    'The sun does not rise today (estimated for Europe/Berlin).');

// The Core's state JSON.
assert.equal(parseState('{"enabled":true}').enabled, true);
assert.equal(parseState('nope'), null);
assert.equal(parseState('{}'), null);

// The quick settings carry copies (bar extensions import nothing from the
// tree): they must say the same.
const states = [
    base, { ...base, enabled: false }, { ...base, warm: true, nextChange: '08:08' },
    { ...base, warm: true, schedule: 'always' }, { ...base, polar: 'day', nextChange: null },
    { ...base, supported: false }, { ...base, schedule: 'manual' },
    { ...base, located: false, usingManualTimes: true, zone: null }, { ...base, polar: 'night' }, null,
];
for (const s of states) {
    assert.equal(qs.nightLightStatus(s), statusText(s), JSON.stringify(s));
    assert.equal(qs.nightScheduleText(s), scheduleText(s), JSON.stringify(s));
}
const patches = [
    [{ enabled: false, x: 1 }, { enabled: true }],
    [null, { temperature: 99999, schedule: 'manual', from: '7:00', to: 'bad' }],
    [{ schedule: 'always' }, { schedule: 'nope', temperature: 'warm' }],
];
for (const [raw, patch] of patches) {
    assert.deepEqual(qs.mergeNightLight(raw, patch), mergeNightLight(raw, patch), JSON.stringify(patch));
}
assert.deepEqual(qs.NIGHT_WARMTH, WARMTH);
assert.equal(qs.NIGHT_PREVIEW_STEP_MS, PREVIEW_STEP_MS);

// The drop-down's rows: the times that apply, or a line that says why not.
assert.deepEqual(qs.nightScheduleMenu(base),
    { values: { sunset: '15:52 to 08:07', manual: '20:00 to 07:00', always: '' }, note: '' });
assert.equal(qs.nightScheduleMenu({ ...base, schedule: 'manual', sunset: null, sunrise: null }).values.sunset, '');
for (const odd of [{ located: false, usingManualTimes: true }, { polar: 'day', sunset: null, sunrise: null }]) {
    const { values, note } = qs.nightScheduleMenu({ ...base, ...odd });
    assert.equal(values.sunset, '');
    assert.equal(note, scheduleText({ ...base, ...odd }));
}

console.log('night-light: all passed');
