// Checks for the Screenshots rows' rules (lib/screenshots.js): both switches
// cannot be off, the default folder is not written into the config, defaults
// stay out of the file, and the switch that is the only one on is locked.
//
//   gjs -m desktop/workspace-settings/tests/screenshots.test.js
import System from 'system';
import { lockedSwitches, nextScreenshots } from '../lib/screenshots.js';

let failures = 0;
let passes = 0;
function check(name, ok, detail = '') {
    if (ok) {
        passes += 1;
    } else {
        failures += 1;
        printerr(`FAIL ${name}${detail ? `: ${detail}` : ''}`);
    }
}
const eq = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const def = '/home/u/Pictures/Screenshots';

check('turning clipboard off', eq(nextScreenshots(undefined, { copyToClipboard: false }, def), { copyToClipboard: false }));
check('turning it back on drops the key', nextScreenshots({ copyToClipboard: false }, { copyToClipboard: true }, def) === undefined);
check('both off is refused', nextScreenshots({ copyToClipboard: false }, { saveToFolder: false }, def) === null);
check('both off is refused the other way', nextScreenshots({ saveToFolder: false }, { copyToClipboard: false }, def) === null);
check('save off with clipboard on', eq(nextScreenshots({}, { saveToFolder: false }, def), { saveToFolder: false }));
check('a chosen folder is kept', eq(nextScreenshots({}, { folder: '/data/shots' }, def), { folder: '/data/shots' }));
check('the default folder is not written', nextScreenshots({ folder: '/data/shots' }, { folder: def }, def) === undefined);
check('null resets the folder', nextScreenshots({ folder: '/data/shots' }, { folder: null }, def) === undefined);
check('a switch change keeps the folder',
    eq(nextScreenshots({ folder: '/data/shots' }, { copyToClipboard: false }, def), { folder: '/data/shots', copyToClipboard: false }));
check('unknown keys a newer version wrote stay',
    eq(nextScreenshots({ future: 1 }, { saveToFolder: false }, def), { future: 1, saveToFolder: false }));
check('a broken section is replaced', eq(nextScreenshots([1, 2], { saveToFolder: false }, def), { saveToFolder: false }));
const before = { copyToClipboard: false };
nextScreenshots(before, { folder: '/x' }, def);
check('the current section is not mutated', eq(before, { copyToClipboard: false }));

check('both on: nothing locked', eq(lockedSwitches({ clipboard: true, save: true }), { clipboard: false, save: false }));
check('clipboard only: clipboard locked', eq(lockedSwitches({ clipboard: true, save: false }), { clipboard: true, save: false }));
check('save only: save locked', eq(lockedSwitches({ clipboard: false, save: true }), { clipboard: false, save: true }));

print(`screenshots: ${passes} passed, ${failures} failed`);
if (failures) System.exit(1);
