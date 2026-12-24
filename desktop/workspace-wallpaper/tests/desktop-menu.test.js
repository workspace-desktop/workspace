// Checks for where the desktop menu opens (desktop-menu.js menuPosition): below
// the click when it fits there or above it, and beside the cursor only when it
// fits neither way, as on a 1366x768 screen at 125% with a top and a bottom bar.
//
//   dbus-run-session -- gjs -m desktop/workspace-wallpaper/tests/desktop-menu.test.js
import Gtk from 'gi://Gtk?version=4.0';
import System from 'system';
import { BAR_ROOM, menuPosition } from '../desktop-menu.js';

let failures = 0;
function check(name, cond) {
    if (cond) print(`ok - ${name}`);
    else { failures++; print(`FAIL - ${name}`); }
}
const { BOTTOM, RIGHT } = Gtk.PositionType;

// The menu's measured box height in a nested 1093x614 logical session.
const MENU = 294;
const SHORT = 614;

check('a click near the top opens below', menuPosition(120, MENU, SHORT) === BOTTOM);
check('a click near the bottom opens below, for the compositor to flip above',
    menuPosition(524, MENU, SHORT) === BOTTOM);
check('a mid-height click on a short screen opens beside the cursor',
    menuPosition(307, MENU, SHORT) === RIGHT);
check('a mid-height click on a 1080 px screen still opens below',
    menuPosition(540, MENU, 1080) === BOTTOM);

const lastBelow = SHORT - MENU - BAR_ROOM;
check('the last y that fits below opens below', menuPosition(lastBelow, MENU, SHORT) === BOTTOM);
check('one px further opens beside the cursor', menuPosition(lastBelow + 1, MENU, SHORT) === RIGHT);
const firstAbove = MENU + BAR_ROOM;
check('the first y that fits above opens below', menuPosition(firstAbove, MENU, SHORT) === BOTTOM);
check('one px higher opens beside the cursor', menuPosition(firstAbove - 1, MENU, SHORT) === RIGHT);

check('an unmeasured menu keeps the usual placement', menuPosition(307, 0, SHORT) === BOTTOM);
check('an unsized surface keeps the usual placement', menuPosition(307, MENU, 0) === BOTTOM);
check('a NaN height keeps the usual placement', menuPosition(307, Number.NaN, SHORT) === BOTTOM);

if (failures) {
    print(`${failures} check(s) failed`);
    System.exit(1);
}
print('all desktop menu checks passed');
