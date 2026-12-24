// Headless check of intro-wait.js against a fake org.workspacedesktop.Core on a
// PRIVATE bus. Run:
//   dbus-run-session --config-file=bus-noservices.conf -- gjs -m desktop/workspace-bar/tests/intro-wait.test.gjs
// Never on the live session bus: it would take the real Core's name.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import system from 'system';
import { animationScale, makeIntroWait } from '../intro-wait.js';

const XML = `<node><interface name="org.workspacedesktop.Core1">
<property name="IntroActive" type="b" access="read"/></interface></node>`;

let failed = 0;
function check(c, m) {
    if (!c) {
        failed++;
        print(`  FAIL: ${m}`);
    }
}

const loop = new GLib.MainLoop(null, false);
const later = (ms) => new Promise((r) => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => {
    r();
    return GLib.SOURCE_REMOVE;
}));

async function noCore() {
    // Nobody owns the name yet: the slide must not wait.
    let ran = 0;
    makeIntroWait({ timeoutMs: 5000 }).after(() => ran++);
    await later(300);
    check(ran === 1, `no Core on the bus runs the callback at once (ran ${ran})`);
}

async function withCore() {
    const impl = { active: true, get IntroActive() { return this.active; } };
    const exported = Gio.DBusExportedObject.wrapJSObject(XML, impl);
    exported.export(Gio.DBus.session, '/org/workspacedesktop/Core');
    await new Promise((r) => Gio.DBus.session.own_name('org.workspacedesktop.Core', Gio.BusNameOwnerFlags.NONE,
        () => r(), null, null));

    // Active: wait, then run once when it turns false.
    const w = makeIntroWait({ timeoutMs: 5000 });
    let ran = 0;
    let cancelledRan = 0;
    w.after(() => ran++);
    const cancel = w.after(() => cancelledRan++);
    cancel();
    await later(300);
    check(ran === 0, 'waits while IntroActive is true');
    impl.active = false;
    exported.emit_property_changed('IntroActive', GLib.Variant.new_boolean(false));
    exported.flush();
    await later(300);
    check(ran === 1, `runs when IntroActive turns false (ran ${ran})`);
    check(cancelledRan === 0, 'a cancelled callback never runs');
    let late = 0;
    w.after(() => late++);
    check(late === 1, 'after the intro, callbacks run at once');

    // Already over when the bar starts.
    let ran2 = 0;
    makeIntroWait({ timeoutMs: 5000 }).after(() => ran2++);
    await later(300);
    check(ran2 === 1, 'IntroActive false at start runs at once');

    // A Core that never ends the intro: the timeout still slides the bar in.
    impl.active = true;
    let ran3 = 0;
    makeIntroWait({ timeoutMs: 400 }).after(() => ran3++);
    await later(200);
    check(ran3 === 0, 'still waiting before the timeout');
    await later(500);
    check(ran3 === 1, `the timeout runs it (ran ${ran3})`);
}

function scale() {
    // Read like the Core: a slowed recording slows the bar's wait and slide too.
    check(animationScale(null) === 1, 'unset is 1');
    check(animationScale('') === 1 && animationScale('fast') === 1 && animationScale('30x') === 1, 'junk is 1');
    check(animationScale('0') === 1 && animationScale('-3') === 1, 'zero and below are 1');
    check(animationScale('30') === 30, '30 stays 30');
    check(animationScale(' 2.5 ') === 2.5, 'spaces are trimmed');
    check(animationScale('1000') === 100 && animationScale('0.01') === 0.1, 'clamped to 0.1..100');
}

(async () => {
    try {
        scale();
        await noCore();
        await withCore();
    } catch (e) {
        failed++;
        logError(e);
    }
    print(failed ? `intro-wait.test.gjs: ${failed} FAILED` : 'intro-wait.test.gjs: all assertions passed');
    loop.quit();
})();
loop.run();
system.exit(failed ? 1 : 0);
