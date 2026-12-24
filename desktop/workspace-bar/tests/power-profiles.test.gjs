// Quick settings power-profiles watcher against a mock daemon on a private bus.
// Verifies no match rules stay on the bus when the panel is closed, no duplicate
// connections per open, unrelated property signals do not wake the panel, and a
// switch still completes if the panel closes for an authentication prompt.
// Run: dbus-run-session -- sh -c 'DBUS_SYSTEM_BUS_ADDRESS="$DBUS_SESSION_BUS_ADDRESS" exec gjs -m desktop/workspace-bar/tests/power-profiles.test.gjs'

import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import system from 'system';
import { watchPowerProfilesForPanel } from '../extensions/system-control@workspace/extension.js';
import { DAEMON_MISSING } from '../../workspace-settings/lib/power-profiles.js';

const address = GLib.getenv('DBUS_SESSION_BUS_ADDRESS');
if (!address || GLib.getenv('DBUS_SYSTEM_BUS_ADDRESS') !== address
    || Gio.DBus.system.get_guid() !== Gio.DBus.session.get_guid()) {
    printerr('power-profiles.test: set DBUS_SYSTEM_BUS_ADDRESS to a private session bus before starting GJS.');
    system.exit(1);
}

const bus = Gio.DBus.system;
const server = Gio.DBus.session;
const modern = 'org.freedesktop.UPower.PowerProfiles';
const path = '/org/freedesktop/UPower/PowerProfiles';
const str = (value) => new GLib.Variant('s', value);

let count = 0;
function check(condition, message) {
    if (!condition) {
        printerr(`FAIL ${message}`);
        system.exit(1);
    }
    print(`ok ${++count} - ${message}`);
}

let haveStats = true;
function matchRules() {
    if (!haveStats) return 0;
    try {
        return bus.call_sync(
            'org.freedesktop.DBus', '/org/freedesktop/DBus',
            'org.freedesktop.DBus.Debug.Stats', 'GetConnectionStats',
            new GLib.Variant('(s)', [bus.get_unique_name()]),
            null, 0, -1, null
        ).deepUnpack()[0].MatchRules.deepUnpack();
    } catch (e) {
        haveStats = false;
        return 0;
    }
}

function spin(ms) {
    const end = GLib.get_monotonic_time() + ms * 1000;
    while (GLib.get_monotonic_time() < end) GLib.MainContext.default().iteration(false);
}
function until(cond, ms = 3000) {
    const end = GLib.get_monotonic_time() + ms * 1000;
    while (!cond() && GLib.get_monotonic_time() < end) GLib.MainContext.default().iteration(false);
    return cond();
}

const propsIface = Gio.DBusNodeInfo.new_for_xml(`
<node><interface name="org.freedesktop.DBus.Properties">
  <method name="GetAll"><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/></method>
  <method name="Set"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/></method>
  <signal name="PropertiesChanged"><arg type="s"/><arg type="a{sv}"/><arg type="as"/></signal>
</interface></node>`).interfaces[0];

const profiles = ['power-saver', 'balanced', 'performance'];
let active = 'balanced';
let getAllCalls = 0;
let heldSet = null;
let holdNextSet = false;
let heldGetAll = [];
let holdNextGetAll = false;

function startDaemon() {
    const reg = server.register_object(path, propsIface, (conn, _s, _p, _i, method, params, inv) => {
        const [iface, prop, val] = params.deepUnpack();
        if (iface !== modern) {
            inv.return_dbus_error('org.freedesktop.DBus.Error.InvalidArgs', 'wrong iface');
        } else if (method === 'GetAll') {
            getAllCalls++;
            const reply = () => inv.return_value(new GLib.Variant('(a{sv})', [{
                Profiles: new GLib.Variant('aa{sv}', profiles.map((id) => ({ Profile: str(id) }))),
                ActiveProfile: str(active),
            }]));
            if (holdNextGetAll) {
                holdNextGetAll = false;
                heldGetAll.push(reply);
            } else {
                reply();
            }
        } else if (method === 'Set' && prop === 'ActiveProfile') {
            if (conn.get_guid() !== server.get_guid())
                throw new Error('Set reached a bus other than the private test bus.');
            const target = val.deepUnpack();
            if (holdNextSet) {
                holdNextSet = false;
                heldSet = { conn, inv, target };
            } else {
                active = target;
                conn.emit_signal(null, path, propsIface.name, 'PropertiesChanged',
                    new GLib.Variant('(sa{sv}as)', [modern, { ActiveProfile: str(active) }, []]));
                inv.return_value(new GLib.Variant('()', []));
            }
        } else {
            inv.return_dbus_error('org.freedesktop.DBus.Error.InvalidArgs', 'bad');
        }
    }, null, null);
    const [acquired] = server.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'RequestName',
        new GLib.Variant('(su)', [modern, 4]), null, 0, -1, null).deepUnpack();
    if (acquired !== 1) throw new Error('The mock daemon could not claim the bus name.');
    return () => {
        server.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ReleaseName',
            new GLib.Variant('(s)', [modern]), null, 0, -1, null);
        server.unregister_object(reg);
    };
}

let stopDaemon = startDaemon();

const openHooks = [];
const closeHooks = [];
const cleanups = [];
let alive = true;
let open = false;
const cancel = new Gio.Cancellable();
const life = {
    cancel,
    alive: () => alive,
    isOpen: () => open,
    onOpen: (fn) => openHooks.push(fn),
    onClose: (fn) => closeHooks.push(fn),
    onCleanup: (fn) => cleanups.push(fn),
};
const ctx = { Gio, GLib };

const states = [];
spin(200); // GLib watches for the memory monitor on its own
const baseRules = matchRules();
const control = watchPowerProfilesForPanel(ctx, life, (state) => states.push(state));
spin(50);
check(getAllCalls === 0 && states.length === 0 && (!haveStats || matchRules() === baseRules),
    'does not connect or install match rules while quick settings stays closed');

const openPanel = () => {
    open = true;
    for (const fn of openHooks) fn();
};
const closePanel = () => {
    open = false;
    for (const fn of closeHooks) fn();
};

// Open once
openPanel();
check(until(() => states.length === 1), 'connects when quick settings opens');
check(states[0].order.join() === 'performance,balanced,power-saver' && states[0].current === 'balanced' && states[0].running,
    'reads reversed profile order and active profile');
spin(30);
check(!haveStats || matchRules() === baseRules + 2, 'holds only two match rules while open');

// Duplicate open call while already open
const callsBeforeDup = getAllCalls;
for (const fn of openHooks) fn();
spin(40);
check(getAllCalls === callsBeforeDup && (!haveStats || matchRules() === baseRules + 2),
    'duplicate open does not create a second watcher');

// Unrelated property change while open does not wake the UI
const statesBeforeUnrelated = states.length;
server.emit_signal(null, path, propsIface.name, 'PropertiesChanged',
    new GLib.Variant('(sa{sv}as)', [modern, { ActiveProfileHolds: new GLib.Variant('aa{sv}', []) }, []]));
spin(40);
check(states.length === statesBeforeUnrelated, 'ignores unrelated PropertiesChanged signals');

// Relevant property change while open updates the UI
active = 'performance';
server.emit_signal(null, path, propsIface.name, 'PropertiesChanged',
    new GLib.Variant('(sa{sv}as)', [modern, { ActiveProfile: str('performance') }, []]));
check(until(() => states.length === statesBeforeUnrelated + 1) && states.at(-1).current === 'performance',
    'updates when ActiveProfile changes while open');

// Close panel: match rules drop immediately without GC, and daemon signals do not wake it
closePanel();
spin(30);
check(!haveStats || matchRules() === baseRules, 'removes match rules immediately on close without GC');
const statesWhileClosed = states.length;
for (let i = 0; i < 20; i++) {
    active = i % 2 === 0 ? 'power-saver' : 'balanced';
    server.emit_signal(null, path, propsIface.name, 'PropertiesChanged',
        new GLib.Variant('(sa{sv}as)', [modern, { ActiveProfile: str(active) }, []]));
}
spin(60);
check(states.length === statesWhileClosed, 'ignores daemon PropertiesChanged signals while closed');

// Rapid open -> close -> open while first GetAll is still pending
holdNextGetAll = true;
openPanel();
check(heldGetAll.length === 0, 'open returns synchronously before the daemon answers GetAll');
check(until(() => heldGetAll.length === 1), 'first GetAll is in flight');
closePanel();
openPanel();
const statesBeforeRace = states.length;
check(until(() => states.length === statesBeforeRace + 1), 'second open connects cleanly');
heldGetAll.shift()();
spin(40);
check(states.length === statesBeforeRace + 1 && (!haveStats || matchRules() === baseRules + 2),
    'stale reply from cancelled open is discarded without duplicating rules');

// Switch profile while open, then close panel before daemon answers (polkit flow)
if (bus.get_guid() !== server.get_guid()) throw new Error('Refusing write outside private bus.');
holdNextSet = true;
const target = active === 'performance' ? 'power-saver' : 'performance';
control.change(target);
check(heldSet === null && states.at(-1).switching === true,
    'change returns synchronously in switching state before the daemon answers Set');
check(until(() => heldSet !== null), 'switch call reaches the mock daemon');
closePanel();
spin(30);
check(!haveStats || matchRules() === baseRules, 'closing during an in-flight switch still drops match rules');
const statesBeforePolkitDenial = states.length;
heldSet.inv.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied', 'Not Authorized');
heldSet = null;
spin(40);
check(states.length === statesBeforePolkitDenial, 'switch error landing while closed does not mutate hidden UI');

openPanel();
check(until(() => states.length === statesBeforePolkitDenial + 1)
    && states.at(-1).error === 'This session is not allowed to switch power profiles.',
'reopening shows the error from a switch that failed while closed');

// Succeeding switch clears the previous error
const statesBeforeOkSwitch = states.length;
control.change(target);
check(until(() => active === target && states.at(-1).current === target && states.at(-1).error === null
    && states.length > statesBeforeOkSwitch),
'successful switch updates active profile and clears prior error');

// Daemon stops while closed, then returns while closed
closePanel();
stopDaemon();
openPanel();
const statesAfterStop = states.length;
check(until(() => states.length === statesAfterStop + 1) && !states.at(-1).running,
    'reopening after daemon stops reports unavailable');
spin(30);
check(!haveStats || matchRules() === baseRules, 'absent daemon adds no match rules on reopen');

closePanel();
stopDaemon = startDaemon();
openPanel();
const statesAfterReturn = states.length;
check(until(() => states.length === statesAfterReturn + 1) && states.at(-1).running && states.at(-1).error === null,
    'reopening after daemon restarts recovers without stale errors');

// Extension cleanup while open drops match rules immediately
alive = false;
cancel.cancel();
for (const fn of cleanups.reverse()) fn();
spin(30);
check(!haveStats || matchRules() === baseRules, 'extension cleanup removes match rules immediately');

stopDaemon();
