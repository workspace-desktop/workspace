// node desktop/workspace-grid/tests/lifecycle.test.js
//   (or: dbus-run-session -- gjs -m desktop/workspace-grid/tests/lifecycle.test.js)
//
// Startup, remote-invocation, and idle-exit decisions for workspace-grid.
import {
    canIdleExit, gridIdleExitMs, keepGridLoaded, resolveInvocation,
} from '../lifecycle.js';
import { IDLE_EXIT_MS } from '../../workspace-theme/idle-exit.js';

let failures = 0;
const say = typeof print === 'function' ? print : console.log;
const check = (name, ok) => {
    if (ok) say(`ok - ${name}`);
    else {
        failures++;
        say(`FAIL - ${name}`);
    }
};

check('first bare run opens and requests stage 2', resolveInvocation({
    firstRun: true,
}) === 'show');

check('later bare run toggles visibility', resolveInvocation({
    firstRun: false,
    visible: true,
}) === 'toggle');

check('--show while stage 2 is active follows without echoing SetState', resolveInvocation({
    firstRun: true,
    showFlag: true,
    visible: false,
    overviewState: 2,
}) === 'show-follow');

check('--show while already visible never toggles off', resolveInvocation({
    firstRun: false,
    showFlag: true,
    visible: true,
    overviewState: 2,
}) === 'noop');

check('--show after overview returned to hidden cancels and arms idle exit', resolveInvocation({
    firstRun: true,
    showFlag: true,
    visible: false,
    overviewState: 0,
}) === 'idle-cancel');

check('--show after overview moved to picker cancels and arms idle exit', resolveInvocation({
    firstRun: false,
    showFlag: true,
    visible: false,
    overviewState: 1,
}) === 'idle-cancel');

check('--show falls back to showing when Core state is unreachable', resolveInvocation({
    firstRun: true,
    showFlag: true,
    visible: false,
    overviewState: null,
}) === 'show-follow');

check('idle exit allowed only when hidden, unmapped, and no workspace launch pending',
    canIdleExit({ visible: false, unmapPending: false, pendingLaunches: 0 }) === true);
check('idle exit blocked while visible',
    canIdleExit({ visible: true, unmapPending: false, pendingLaunches: 0 }) === false);
check('idle exit blocked during fade-out unmap delay',
    canIdleExit({ visible: false, unmapPending: true, pendingLaunches: 0 }) === false);
check('idle exit blocked while a workspace-switch launch is pending',
    canIdleExit({ visible: false, unmapPending: false, pendingLaunches: 1 }) === false);

check('idle exit blocked while the overview is open (an app grid open is likely)',
    canIdleExit({ visible: false, unmapPending: false, pendingLaunches: 0, overviewOpen: true }) === false);

// Pre-warm: get ready without showing, unless stage 2 already waits for a grid.
check('--prewarm on a fresh grid with the overview closed prewarms', resolveInvocation({
    firstRun: true, prewarmFlag: true, overviewState: 0,
}) === 'prewarm');
check('--prewarm during the window picker prewarms', resolveInvocation({
    firstRun: true, prewarmFlag: true, overviewState: 1,
}) === 'prewarm');
check('--prewarm with stage 2 already up shows without echoing SetState', resolveInvocation({
    firstRun: true, prewarmFlag: true, overviewState: 2,
}) === 'show-follow');
check('--prewarm with the Core unreachable stays hidden', resolveInvocation({
    firstRun: true, prewarmFlag: true, overviewState: null,
}) === 'prewarm');
check('--prewarm on a visible grid changes nothing', resolveInvocation({
    firstRun: false, prewarmFlag: true, visible: true, overviewState: 2,
}) === 'noop');
check('a prewarm action on a running hidden grid prewarms (re-arms its exit)', resolveInvocation({
    firstRun: false, prewarmFlag: true, visible: false, overviewState: 0,
}) === 'prewarm');
check('--show wins over --prewarm', resolveInvocation({
    firstRun: true, showFlag: true, prewarmFlag: true, overviewState: 2,
}) === 'show-follow');

// How long a closed grid stays.
check('a grid that was shown stays the normal time',
    gridIdleExitMs({ shown: true }) === IDLE_EXIT_MS.grid.normal);
check('a pre-warmed grid nobody opened has the short time',
    gridIdleExitMs({ shown: false }) === IDLE_EXIT_MS.grid.low);
check('low memory mode has the short time',
    gridIdleExitMs({ shown: true, lowMemory: true }) === IDLE_EXIT_MS.grid.low);
check('keep loaded never exits, also in low memory mode',
    gridIdleExitMs({ shown: true, lowMemory: true, keepLoaded: true }) === null
    && gridIdleExitMs({ shown: false, keepLoaded: true }) === null);
check('only keepGridLoaded: true keeps the grid loaded',
    keepGridLoaded({ keepGridLoaded: true }) === true
    && keepGridLoaded({ keepGridLoaded: 'true' }) === false
    && keepGridLoaded({ keepGridLoaded: 1 }) === false
    && keepGridLoaded([]) === false
    && keepGridLoaded(null) === false
    && keepGridLoaded({}) === false);

if (failures) {
    say(`${failures} failed`);
    if (typeof process !== 'undefined') process.exit(1);
    else imports.system.exit(1);
} else {
    say('all grid lifecycle checks passed');
}
