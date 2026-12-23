import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import {
    DAEMON_MISSING, availablePowerProfiles, readPowerProfileProperty, setPowerProfile,
    watchPowerProfiles,
} from '../lib/power-profiles.js';

const dbus = { Gio, GLib };
const modern = 'org.freedesktop.UPower.PowerProfiles';
const legacy = 'net.hadess.PowerProfiles';
const pathFor = (name) => '/' + name.replaceAll('.', '/');
const address = GLib.getenv('DBUS_SESSION_BUS_ADDRESS');
if (!address || GLib.getenv('DBUS_SYSTEM_BUS_ADDRESS') !== address
    || Gio.DBus.system.get_guid() !== Gio.DBus.session.get_guid())
    throw new Error('Start a private session bus and set DBUS_SYSTEM_BUS_ADDRESS to its address before starting GJS.');
const server = Gio.DBus.session;
const propsIface = Gio.DBusNodeInfo.new_for_xml(`
<node><interface name="org.freedesktop.DBus.Properties">
  <method name="GetAll"><arg type="s" direction="in"/><arg type="a{sv}" direction="out"/></method>
  <method name="Set"><arg type="s" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/></method>
  <signal name="PropertiesChanged"><arg type="s"/><arg type="a{sv}"/><arg type="as"/></signal>
</interface></node>`).interfaces[0];
const str = (value) => new GLib.Variant('s', value);
const profiles = ['power-saver', 'balanced', 'performance'];
let active = 'balanced';
let failure = null;
let interactive = false;
let count = 0;

function check(condition, message) {
    if (!condition) throw new Error(message);
    print(`ok ${++count} - ${message}`);
}

function daemon(name) {
    const path = pathFor(name);
    const reg = server.register_object(path, propsIface, (connection, _sender, _path, _iface, method, params, invocation) => {
        const [iface, property, value] = params.deepUnpack();
        if (iface !== name) {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.InvalidArgs', 'Wrong power profiles interface');
        } else if (method === 'GetAll') {
            invocation.return_value(new GLib.Variant('(a{sv})', [{
                Profiles: new GLib.Variant('aa{sv}', profiles.map((id) => ({ Profile: str(id) }))),
                ActiveProfile: str(active),
            }]));
        } else if (property !== 'ActiveProfile' || !value.is_of_type(new GLib.VariantType('s'))) {
            invocation.return_dbus_error('org.freedesktop.DBus.Error.InvalidArgs', 'Expected a string ActiveProfile');
        } else if (failure) {
            invocation.return_dbus_error(...failure);
        } else {
            interactive = Boolean(invocation.get_message().get_flags() & Gio.DBusMessageFlags.ALLOW_INTERACTIVE_AUTHORIZATION);
            active = value.deepUnpack();
            connection.emit_signal(null, path, propsIface.name, 'PropertiesChanged',
                new GLib.Variant('(sa{sv}as)', [name, { ActiveProfile: str(active) }, []]));
            invocation.return_value(new GLib.Variant('()', []));
        }
    }, null, null);
    const [acquired] = server.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'RequestName',
        new GLib.Variant('(su)', [name, 4]), null, Gio.DBusCallFlags.NONE, -1, null).deepUnpack();
    if (acquired !== 1) throw new Error(`The mock daemon could not claim ${name}.`);
    return () => {
        server.call_sync('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus', 'ReleaseName',
            new GLib.Variant('(s)', [name]), null, Gio.DBusCallFlags.NONE, -1, null);
        server.unregister_object(reg);
    };
}

let haveStats = true;
const matchRules = () => {
    if (!haveStats) return 0;
    try {
        return Gio.DBus.system.call_sync(
            'org.freedesktop.DBus', '/org/freedesktop/DBus',
            'org.freedesktop.DBus.Debug.Stats', 'GetConnectionStats',
            new GLib.Variant('(s)', [Gio.DBus.system.get_unique_name()]),
            null, 0, -1, null
        ).deepUnpack()[0].MatchRules.deepUnpack();
    } catch (e) {
        haveStats = false;
        return 0;
    }
};
const spin = (ms) => {
    const end = GLib.get_monotonic_time() + ms * 1000;
    while (GLib.get_monotonic_time() < end) GLib.MainContext.default().iteration(false);
};
const watch = (listeners = {}, cancel = null) =>
    new Promise((resolve) => watchPowerProfiles(dbus, cancel, listeners, resolve));

const set = (proxy, id) => {
    if (proxy.get_connection().get_guid() !== server.get_guid())
        throw new Error('The power profiles proxy is connected to a different D-Bus server than the mock.');
    return new Promise((resolve) => setPowerProfile(dbus, proxy, id, null, resolve));
};

// --- watchPowerProfiles: immediate unsubscribe and zero absent-daemon rules ---
spin(200); // GLib watches for the memory monitor on its own
const baselineRules = matchRules();
check(await watch() === null, 'watch reports null when neither daemon is running');
spin(30);
check(!haveStats || matchRules() === baselineRules, 'absent watch adds zero match rules without GC');

const stopLegacyWatch = daemon(legacy);
const legacyWatch = await watch();
check(legacyWatch?.get_name() === legacy, 'watch falls back to the legacy daemon name');
spin(30);
check(!haveStats || matchRules() === baselineRules + 2, 'legacy watch holds only PropertiesChanged and NameOwnerChanged rules');
legacyWatch.close();
spin(30);
check(!haveStats || matchRules() === baselineRules, 'closing legacy watch removes both match rules immediately without GC');
stopLegacyWatch();

let stopModernWatch = daemon(modern);
const events = [];
const modernWatch = await watch({
    onChanged: (keys) => events.push(['changed', keys ? [...keys].sort().join(',') : 'all']),
    onOwnerChanged: (owner) => events.push(['owner', Boolean(owner)]),
});
check(modernWatch?.get_name() === modern, 'watch prefers the current daemon name');
check(availablePowerProfiles(modernWatch).join() === profiles.join(), 'watch reads the daemon profile list');
spin(30);
check(!haveStats || matchRules() === baselineRules + 2, 'modern watch holds two match rules while open');

const watchSetError = await set(modernWatch, 'power-saver');
check(watchSetError === null && active === 'power-saver', 'setPowerProfile works with a watch handle');
spin(40);
check(readPowerProfileProperty(modernWatch, 'ActiveProfile') === 'power-saver'
    && events.some(([kind, keys]) => kind === 'changed' && keys === 'ActiveProfile'),
'watch updates cached properties and notifies on PropertiesChanged');

stopModernWatch();
spin(40);
check(!modernWatch.get_name_owner()
    && availablePowerProfiles(modernWatch).length === 0
    && events.some(([kind, running]) => kind === 'owner' && !running),
'watch clears state and notifies when the daemon stops');

active = 'performance';
stopModernWatch = daemon(modern);
spin(60);
check(Boolean(modernWatch.get_name_owner())
    && readPowerProfileProperty(modernWatch, 'ActiveProfile') === 'performance'
    && events.some(([kind, running]) => kind === 'owner' && running),
'watch reloads properties when the daemon returns');

modernWatch.close();
spin(30);
check(!haveStats || matchRules() === baselineRules, 'closing modern watch drops match rules immediately without GC');
const eventsBeforeClosedChange = events.length;
active = 'balanced';
server.emit_signal(null, pathFor(modern), propsIface.name, 'PropertiesChanged',
    new GLib.Variant('(sa{sv}as)', [modern, { ActiveProfile: str('balanced') }, []]));
spin(40);
check(events.length === eventsBeforeClosedChange, 'closed watch ignores daemon PropertiesChanged signals');

const preCancel = new Gio.Cancellable();
let cancelFired = false;
watchPowerProfiles(dbus, preCancel, {}, () => { cancelFired = true; });
preCancel.cancel();
spin(50);
check(!cancelFired && (!haveStats || matchRules() === baselineRules),
    'cancelling watch mid-connect leaves zero match rules and skips callback');

stopModernWatch();
active = 'balanced';

// --- setPowerProfile: error mapping and legacy daemon fallback ---
const stopModern = daemon(modern);
const stopLegacy = daemon(legacy);
let changedResolve = null;
const changed = new Promise((resolve) => { changedResolve = resolve; });
const proxy = await watch({
    onChanged: () => {
        if (changedResolve) {
            const done = changedResolve;
            changedResolve = null;
            done(readPowerProfileProperty(proxy, 'ActiveProfile'));
        }
    },
});
check(proxy?.get_name() === modern, 'prefers the current daemon name');
check(availablePowerProfiles(proxy).join() === profiles.join(), 'reads the daemon profile list');
const firstError = await set(proxy, 'performance');
if (firstError) throw new Error(firstError);
check(active === 'performance', 'sets the selected profile');
check(await changed === 'performance', 'updates the cached active profile');
check(interactive, 'allows the daemon to request authentication');

failure = ['org.freedesktop.DBus.Error.AccessDenied', 'Not Authorized'];
check(await set(proxy, 'balanced') === 'This session is not allowed to switch power profiles.'
    && active === 'performance', 'explains an authorization denial and preserves the active profile');
failure[1] = 'Not Authorized: No authentication agent found';
check((await set(proxy, 'balanced')).includes('no authentication agent'),
    'explains when the daemon reports a missing authentication agent');

failure = ['org.freedesktop.DBus.Error.Failed', "Failed to activate CPU driver 'amd_pstate': Invalid argument"];
const driverError = await set(proxy, 'balanced');
check(driverError.includes('amd_pstate') && driverError.includes('Invalid argument')
    && !driverError.includes('GDBus.Error'), 'shows the driver failure without the D-Bus prefix');

proxy.close();
stopModern();
const fallback = await watch();
check(fallback?.get_name() === legacy, 'falls back to the legacy daemon name');
failure = null;
check(await set(fallback, 'balanced') === null && active === 'balanced', 'sets the profile over the legacy interface');

stopLegacy();
check(await set(fallback, 'performance') === DAEMON_MISSING, 'explains when the daemon goes away before a switch');
fallback.close();
check(await watch() === null, 'reports no proxy when neither daemon name is available');
