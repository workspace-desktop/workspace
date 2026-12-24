// Headless checks of fit.js: how many normal toasts fit in the free height.
// No GTK and no bus.
//   gjs -m desktop/workspace-notifications/tests/fit.test.js
import { normalToastsToShow } from '../fit.js';

let failed = 0;
function check(name, got, want) {
    if (got === want) print(`ok   ${name}`);
    else { print(`FAIL ${name}: got ${got}, want ${want}`); failed += 1; }
}

const GAP = 8;
// 1366x768 at 125 % is 614 logical px tall. A 32 px top bar and the 12 px
// margins above and below the stack leave 558 px for it.
const free768 = 614 - 32 - 2 * 12;
// Three toasts with an action row each: 191 px tall.
const action3 = [191, 191, 191];
check('three action toasts on 768 px: two fit', normalToastsToShow(action3, free768, GAP, true, 0), 2);
check('the same three fit on 1080 px', normalToastsToShow(action3, 864 - 32 - 24, GAP, true, 0), 3);
check('exactly full still fits', normalToastsToShow([100, 100], 208, GAP, true, 0), 2);
check('one px short leaves the second waiting', normalToastsToShow([100, 100], 207, GAP, true, 0), 1);
check('a toast taller than the screen still shows alone', normalToastsToShow([700, 50], 558, GAP, true, 0), 1);
check('with a critical toast up, a too-tall one waits', normalToastsToShow([700], 558, GAP, false, 0), 0);
check('no room under the critical stack: all wait', normalToastsToShow([191, 191], -20, GAP, false, 2), 0);
check('the queue keeps its order: a small toast does not pass a big one',
    normalToastsToShow([300, 300, 50], 558, GAP, true, 0), 1);
check('nothing to show', normalToastsToShow([], 558, GAP, true, 0), 0);
check('free height unknown: the first shows', normalToastsToShow([0, 0, 0], null, GAP, true, 0), 1);
check('free height unknown: the shown ones stay', normalToastsToShow([0, 0, 0], null, GAP, true, 2), 2);
check('free height unknown under a critical toast: none added', normalToastsToShow([0, 0], null, GAP, false, 0), 0);
check('a smaller free height sends the newest back', normalToastsToShow(action3, 390, GAP, true, 3), 2);

if (failed) {
    print(`${failed} failed`);
    imports.system.exit(1);
}
print('all passed');
