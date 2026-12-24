// What the host asks the Core: the screens with the room the bars leave, and
// whether anyone can see a widget now. It asks when a refresh is due and listens
// only while a refresh waits, so a still desktop causes no work here.
import GLib from 'gi://GLib';
import Gio from 'gi://Gio';
import { covered } from './grid.js';

const CORE = 'org.workspacedesktop.Core';
const bus = () => Gio.DBus.session;

const call = (path, iface, method, args, reply) => new Promise((resolve, reject) => {
    bus().call(CORE, path, iface, method, args, new GLib.VariantType(reply), Gio.DBusCallFlags.NO_AUTO_START, 2000, null,
        (c, res) => { try { resolve(c.call_finish(res).recursiveUnpack()); } catch (e) { reject(e); } });
});
const property = async (path, iface, name) => (await call(path, 'org.freedesktop.DBus.Properties', 'Get', new GLib.Variant('(ss)', [iface, name]), '(v)'))[0];

/** [{ name, monitor, primary, x, y, usable: { x, y, width, height } }] for the screens that are on. */
export async function readScreens() {
    const [[text], free] = await Promise.all([
        call('/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1', 'GetState', null, '(s)'),
        property('/org/workspacedesktop/Outputs', 'org.workspacedesktop.Outputs1', 'FreeAreas').catch(() => ({})), // an older Core
    ]);
    return JSON.parse(text).outputs.filter((o) => o.enabled && !o.mirror_of && o.width > 0).map((o) => {
        const [x, y, width, height] = free[o.name]?.[2] > 0 ? free[o.name] : [0, 0, o.width, o.height];
        return {
            name: o.name, primary: o.primary, x: o.x, y: o.y, usable: { x, y, width, height },
            // Two screens of one kind without a serial number are told apart by the connector.
            monitor: o.serial ? `${o.make} ${o.model} ${o.serial}` : null,
        };
    });
}

/** `seen({ name, x, y, width, height })` says whether a rectangle of a screen is in sight. */
export async function sight() {
    try {
        const [idle, windows] = await Promise.all([property('/org/workspacedesktop/Core', 'org.workspacedesktop.Core1', 'IdleStatus'), property('/org/workspacedesktop/Windows', 'org.workspacedesktop.Windows1', 'Windows')]);
        if (idle[3]) return () => false; // locked or blank
        return ({ name, ...rect }) => !covered(rect, windows.filter((w) => w.output === name && !w.states.includes('minimized'))
            .map(({ geometry: [x, y, width, height] }) => ({ x, y, width, height })));
    } catch (e) {
        return () => true; // no Core to ask: better a refresh too many than an old widget
    }
}

/** Call `then` at most once a second while the windows, the lock or the blanking change. Returns a stop function. */
export function onSightChange(then) {
    let timer = 0;
    const soon = () => {
        if (timer) return;
        timer = GLib.timeout_add(GLib.PRIORITY_LOW, 1000, () => { timer = 0; then(); return GLib.SOURCE_REMOVE; });
    };
    const onCoreProp = (_c, _s, _p, _i, _sig, params) => {
        try {
            const changed = params.get_child_value(1).deepUnpack();
            if (!('IdleStatus' in changed)) return;
        } catch { /* fall through */ }
        soon();
    };
    const ids = [
        bus().signal_subscribe(CORE, 'org.workspacedesktop.Windows1', 'Changed', '/org/workspacedesktop/Windows', null, Gio.DBusSignalFlags.NONE, soon),
        bus().signal_subscribe(CORE, 'org.freedesktop.DBus.Properties', 'PropertiesChanged', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1', Gio.DBusSignalFlags.NONE, onCoreProp),
    ];
    return () => {
        ids.forEach((id) => bus().signal_unsubscribe(id));
        if (timer) GLib.source_remove(timer);
        timer = 0;
    };
}

/** Call `then` when a screen or the room on it changes. */
export function onScreensChange(then) {
    const listen = (iface, signal, arg0) => bus().signal_subscribe(CORE, iface, signal, '/org/workspacedesktop/Outputs', arg0, Gio.DBusSignalFlags.NONE, () => then());
    listen('org.workspacedesktop.Outputs1', 'Changed', null);
    listen('org.freedesktop.DBus.Properties', 'PropertiesChanged', 'org.workspacedesktop.Outputs1');
}

/** Timers stand still while the computer sleeps. Call `then` when it wakes up. */
export function onWake(then) {
    Gio.bus_get(Gio.BusType.SYSTEM, null, (_s, res) => {
        try {
            Gio.bus_get_finish(res).signal_subscribe('org.freedesktop.login1', 'org.freedesktop.login1.Manager', 'PrepareForSleep', '/org/freedesktop/login1', null,
                Gio.DBusSignalFlags.NONE, (_c, _n, _p, _i, _m, args) => { if (!args.get_child_value(0).get_boolean()) then(); });
        } catch (e) { /* no system bus: the next timer does it */ }
    });
}
