// Blank and lock count from input. Sleep counts from the first blank or lock.
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import { activeConfig, mutateConfig } from './widgets.js';

export function idleOptions() {
    const value = activeConfig()?.idle;
    return value && typeof value === 'object' && !Array.isArray(value) ? value : {};
}

/** Whether config.json can be read. While it cannot, Core goes on with what it read last. */
export function idleReadable() {
    return activeConfig() !== 'corrupt';
}

export const UNREADABLE = 'Workspace cannot read config.json and keeps the settings it read last.';

/** Whether the screen locks by itself. Core decides the same way: without an answer from the
 *  user it does, unless the screen stays on for good and the computer never goes to sleep. */
export function locksItself() {
    const { automaticLock, blankMinutes, sleep } = idleOptions();
    return automaticLock == null ? blankMinutes !== 0 || sleep === true : automaticLock !== false;
}

export function saveIdle(ctx, change) {
    if (mutateConfig((cfg) => {
        if (cfg.idle != null && (typeof cfg.idle !== 'object' || Array.isArray(cfg.idle)))
            return false;
        cfg.idle = { ...cfg.idle, ...change };
        return true;
    })) return true;
    ctx.oops('Could not save the idle setting. Check config.json and try again.');
    return false;
}

export function delayControl(ctx, key, initialOpts = null) {
    const minutes = [1, 2, 3, 5, 10, 15];
    if (key === 'blankMinutes') minutes.push(0);
    const menu = Gtk.DropDown.new_from_strings(minutes.map((n) =>
        n === 0 ? 'Off' : n === 1 ? '1 minute' : `${n} minutes`));
    const sync = (opts = idleOptions()) => {
        const value = opts[key];
        menu.set_selected(minutes.indexOf(minutes.includes(value) ? value : 5));
    };
    sync(initialOpts ?? idleOptions());
    let reverting = false;
    menu.connect('notify::selected', () => {
        const value = minutes[menu.get_selected()];
        if (reverting || value === undefined || saveIdle(ctx, { [key]: value })) return;
        reverting = true;
        sync();
        reverting = false;
    });
    return menu;
}

// Subscribe only while Power is open. Core also publishes changes on lock,
// window switches, logind restarts and the release of a sleep inhibitor.
export function watchIdle(ctx, card, update) {
    let stop = null;
    const map = card.connect('map', () => { stop = subscribeIdle(update); });
    const unmap = card.connect('unmap', () => { stop?.(); stop = null; });
    ctx.onTeardown(() => {
        card.disconnect(map);
        card.disconnect(unmap);
        stop?.();
    });
}

function subscribeIdle(update) {
    const cancel = new Gio.Cancellable();
    let bus = null;
    let propSub = 0;
    let ownerSub = 0;
    // An answer that a signal overtook is older than what the signal said.
    let turn = 0;
    const fetch = (conn) => {
        const mine = ++turn;
        conn.call('org.workspacedesktop.Core', '/org/workspacedesktop/Core', 'org.freedesktop.DBus.Properties', 'Get',
            new GLib.Variant('(ss)', ['org.workspacedesktop.Core1', 'IdleStatus']),
            new GLib.VariantType('(v)'), Gio.DBusCallFlags.NO_AUTO_START, 2000, cancel,
            (c, res) => {
                if (cancel.is_cancelled() || mine !== turn) return;
                try {
                    update(...c.call_finish(res).get_child_value(0).get_variant().deepUnpack());
                } catch {
                    update();
                }
            });
    };
    Gio.bus_get(Gio.BusType.SESSION, cancel, (_s, res) => {
        if (cancel.is_cancelled()) return;
        try {
            bus = Gio.bus_get_finish(res);
        } catch {
            update();
            return;
        }
        propSub = bus.signal_subscribe('org.workspacedesktop.Core', 'org.freedesktop.DBus.Properties',
            'PropertiesChanged', '/org/workspacedesktop/Core', 'org.workspacedesktop.Core1',
            Gio.DBusSignalFlags.NONE, (_c, _s, _p, _i, _m, params) => {
                if (cancel.is_cancelled()) return;
                const val = params.get_child_value(1).lookup_value('IdleStatus', null);
                if (val) {
                    turn++;
                    update(...val.deepUnpack());
                    return;
                }
                const invalid = params.get_child_value(2);
                for (let i = 0; i < invalid.n_children(); i++) {
                    if (invalid.get_child_value(i).get_string()[0] === 'IdleStatus') {
                        fetch(bus);
                        return;
                    }
                }
            });
        ownerSub = bus.signal_subscribe('org.freedesktop.DBus', 'org.freedesktop.DBus',
            'NameOwnerChanged', '/org/freedesktop/DBus', 'org.workspacedesktop.Core',
            Gio.DBusSignalFlags.NONE, (_c, _s, _p, _i, _m, params) => {
                if (cancel.is_cancelled()) return;
                const newOwner = params.get_child_value(2).get_string()[0];
                turn++;
                if (newOwner) fetch(bus);
                else update();
            });
        fetch(bus);
    });
    return () => {
        cancel.cancel();
        if (propSub) bus.signal_unsubscribe(propSub);
        if (ownerSub) bus.signal_unsubscribe(ownerSub);
    };
}
