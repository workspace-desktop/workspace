// Headless checks for the config values two Settings pages write:
// "Add Bar" (pages/bars.js newBar) and "Choose Folder" (pages/appearance.js
// folderWithPath).
//
//   dbus-run-session -- gjs -m m0/the-settings/tests/page-patches.test.js
import System from 'system';
import { newBar } from '../pages/bars.js';
import { folderWithPath } from '../pages/appearance.js';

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

if (failures) {
    print(`${failures} failure(s)`);
    System.exit(1);
}
print('page-patches: all checks passed');
