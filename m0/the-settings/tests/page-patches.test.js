// Headless checks for the config values two Settings pages write:
// "Add Bar" (pages/bars.js newBar) and "Choose Folder" (pages/appearance.js
// folderWithPath).
//
//   dbus-run-session -- gjs -m m0/the-settings/tests/page-patches.test.js
import System from 'system';
import { barStatuses, newBar } from '../pages/bars.js';
import { folderWithPath } from '../pages/appearance.js';
import { plan9LookInPlace } from '../pages/multitasking.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}

// --- Add Bar ---
{
    const bar = newBar([{ id: 'top-bar' }, { id: 'dock' }]);
    check('a new bar is opt-in (autoMount false), like every preset bar', bar.autoMount === false);
    check('a new bar starts empty', Array.isArray(bar.items) && bar.items.length === 0);
    check('a new bar is enabled', bar.enabled === true);
    check('the id follows the count', bar.id === 'bar-3');
    const taken = newBar([{ id: 'bar-2' }, { id: 'bar-3' }]);
    check('a taken id is skipped', taken.id === 'bar-4' && taken.name === 'Bar 4');
    check('junk entries in bars[] do not throw', newBar([null, 7, { id: 'bar-3' }]).id === 'bar-4');
}

// --- Choose Folder ---
{
    const slideshow = { light: '/a', dark: '/b', rotation: 'random', interval: 300, fade: false };
    const before = JSON.stringify(slideshow);
    const out = folderWithPath(slideshow, '/pics');
    check('both themes point at the picked folder', out.light === '/pics' && out.dark === '/pics');
    check('rotation survives', out.rotation === 'random');
    check('interval survives', out.interval === 300);
    check('fade survives', out.fade === false);
    check('the current value is not mutated', JSON.stringify(slideshow) === before);
    const fromString = folderWithPath('/old/folder', '/pics');
    check('a legacy string folder becomes an object', fromString.light === '/pics' && fromString.dark === '/pics'
        && Object.keys(fromString).length === 2);
    check('a missing folder becomes an object', JSON.stringify(folderWithPath(undefined, '/p')) === '{"light":"/p","dark":"/p"}');
    check('an array is not spread into the object', JSON.stringify(folderWithPath(['x'], '/p')) === '{"light":"/p","dark":"/p"}');
}

// --- Bars the loader drops ---
{
    const st = barStatuses([{ id: 'top' }, { id: 'dock' }, { id: 'top' }, { name: 'x' }, null, [1], { id: '' }]);
    check('later duplicate ids are marked, the first stays active',
        JSON.stringify(st) === JSON.stringify(['active', 'active', 'duplicate', 'noid', 'invalid', 'invalid', 'noid']));
    check('a junk bars value gives no statuses', barStatuses('x').length === 0);
}

// --- Plan 9 look trial revert ---
{
    const before = { accent: '#ed5b00', transparency: 0.4 };
    const set = { accent: '#ed5b00', transparency: 0, transparencyFromProfile: { name: 'Plan 9 look', previous: 0.4 } };
    check('the trial value is recognized', plan9LookInPlace(set, before));
    check('a transparency changed meanwhile is not reverted', !plan9LookInPlace({ ...set, transparency: 0.3 }, before));
    check('a Settings edit (no marker) is not reverted',
        !plan9LookInPlace({ accent: '#ed5b00', transparency: 0 }, before));
    check('a profile applied meanwhile is not reverted',
        !plan9LookInPlace({ ...set, transparencyFromProfile: { name: 'Plan 9', previous: 0.4 } }, before));
    check('no user value before: null matches',
        plan9LookInPlace({ transparency: 0, transparencyFromProfile: { name: 'Plan 9 look', previous: null } }, {}));
    check('junk shell is not ours', !plan9LookInPlace('junk', before) && !plan9LookInPlace([0], before));
}

if (failures) {
    print(`${failures} failure(s)`);
    System.exit(1);
}
print('page-patches: all checks passed');
