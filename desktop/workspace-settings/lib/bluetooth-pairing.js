import Gdk from 'gi://Gdk?version=4.0';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import Pango from 'gi://Pango';

const BLUEZ = 'org.bluez';
const ADAPTER_IFACE = 'org.bluez.Adapter1';
const DEVICE_IFACE = 'org.bluez.Device1';
const OBJECT_MANAGER_IFACE = 'org.freedesktop.DBus.ObjectManager';
const PROPS_IFACE = 'org.freedesktop.DBus.Properties';
const AGENT_PATH = '/org/workspacedesktop/Settings/BluetoothAgent';
const CALL_TIMEOUT_MS = 8_000;
const PAIR_TIMEOUT_MS = 45_000;
const CANCEL_TIMEOUT_MS = 2_000;
const NOTIFY_COALESCE_MS = 50;
const MAX_TRACKED_DEVICES = 512;
const MAX_JOURNAL_ENTRIES = 4_096;
const MAC = /^([0-9A-Fa-f]{2}:){5}[0-9A-Fa-f]{2}$/;
const SERVICE_UUID = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
const TEXT_ENCODER = new TextEncoder();
const STR_TYPE = new GLib.VariantType('s');
const BOOL_TYPE = new GLib.VariantType('b');
const PATH_TYPE = new GLib.VariantType('o');
const MANAGED_OBJECTS_TYPE = new GLib.VariantType('(a{oa{sa{sv}}})');

const AGENT = Gio.DBusNodeInfo.new_for_xml(`<node><interface name="org.bluez.Agent1">
    <method name="Release"/>
    <method name="RequestPinCode"><arg type="o" direction="in"/><arg type="s" direction="out"/></method>
    <method name="DisplayPinCode"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>
    <method name="RequestPasskey"><arg type="o" direction="in"/><arg type="u" direction="out"/></method>
    <method name="DisplayPasskey"><arg type="o" direction="in"/><arg type="u" direction="in"/><arg type="q" direction="in"/></method>
    <method name="RequestConfirmation"><arg type="o" direction="in"/><arg type="u" direction="in"/></method>
    <method name="RequestAuthorization"><arg type="o" direction="in"/></method>
    <method name="AuthorizeService"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>
    <method name="Cancel"/>
</interface></node>`).interfaces[0];

Gio._promisify(Gio.DBusConnection, 'new_for_address', 'new_for_address_finish');
Gio._promisify(Gio.DBusConnection.prototype, 'call', 'call_finish');
Gio._promisify(Gio.DBusConnection.prototype, 'close', 'close_finish');

export function deviceName(name) {
    let limited = '';
    let length = 0;
    for (const char of name) {
        if (length === 64) {
            limited += '…';
            break;
        }
        limited += char;
        length++;
    }
    return limited.replace(/[\p{Cc}\p{Bidi_Control}\p{Zl}\p{Zp}]/gu, ' ').trim() || 'Bluetooth device';
}

function validCode(method, value) {
    if (method === 'RequestPasskey') return /^[0-9]{1,6}$/.test(value);
    return value.length > 0 && !/\p{Cc}/u.test(value) && TEXT_ENCODER.encode(value).length <= 16;
}

// BlueZ uses the agent registered by the sender of Device1.Pair. This
// connection owns both and disconnects as soon as the attempt ends.
export async function pairDevice(adapterAddress, device, showPrompt, {
    cancellable = new Gio.Cancellable(),
    busAddress = Gio.dbus_address_get_for_bus_sync(Gio.BusType.SYSTEM, null),
    pairTimeoutMs = PAIR_TIMEOUT_MS,
} = {}) {
    let bus;
    let owner;
    let exported;
    let registered = false;
    let released = false;
    let prompt;
    let pairing = false;
    let dismissed = false;

    const clearPrompt = () => {
        if (!prompt) return;
        const previous = prompt;
        prompt = null;
        previous.invocation?.return_dbus_error('org.bluez.Error.Canceled', 'Pairing prompt canceled');
        previous.dialog.close();
    };
    const call = (destination, path, iface, method, params = null, reply = '()',
        timeout = CALL_TIMEOUT_MS, token = cancellable) =>
        bus.call(destination, path, iface, method, params, new GLib.VariantType(reply),
            Gio.DBusCallFlags.NO_AUTO_START, timeout, token);

    try {
        bus = await Gio.DBusConnection.new_for_address(busAddress,
            Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
            null, cancellable);
        const ownerReply = await call('org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
            'GetNameOwner', new GLib.Variant('(s)', [BLUEZ]), '(s)');
        [owner] = ownerReply.deepUnpack();
        const objectsReply = await call(owner, '/', 'org.freedesktop.DBus.ObjectManager',
            'GetManagedObjects', null, '(a{oa{sa{sv}}})');
        const [objects] = objectsReply.deepUnpack();
        const matchingPath = Object.keys(objects).find(path => {
            const props = objects[path]['org.bluez.Device1'];
            if (!props) return false;
            const adapter = objects[props.Adapter?.deepUnpack()]?.['org.bluez.Adapter1'];
            return adapter?.Address?.deepUnpack() === adapterAddress &&
                props.Address?.deepUnpack() === device.mac;
        });
        if (!matchingPath) throw new Error('The device is no longer available. Scan again to find it.');

        const handle = (method, [path, value, entered], invocation) => {
            if (invocation.get_sender() !== owner) {
                invocation.return_dbus_error('org.freedesktop.DBus.Error.AccessDenied', 'Only BlueZ may use this agent');
                return;
            }
            if (method === 'Cancel' || method === 'Release') {
                clearPrompt();
                invocation.return_value(null);
                if (method === 'Release') {
                    released = true;
                    cancellable.cancel();
                }
                return;
            }
            if (!pairing || path !== matchingPath || dismissed || cancellable.is_cancelled()) {
                invocation.return_dbus_error('org.bluez.Error.Rejected', 'This device is not being paired');
                return;
            }

            const display = method === 'DisplayPinCode' || method === 'DisplayPasskey';
            if ((method === 'DisplayPinCode' && !/^[0-9]{6}$/.test(value)) ||
                ((method === 'DisplayPasskey' || method === 'RequestConfirmation') && value > 999999)) {
                invocation.return_dbus_error('org.bluez.Error.Rejected', 'Invalid pairing code');
                return;
            }
            if (method === 'AuthorizeService' && !SERVICE_UUID.test(value)) {
                invocation.return_dbus_error('org.bluez.Error.Rejected', 'Invalid Bluetooth service identifier');
                return;
            }
            if (method === 'DisplayPasskey' && prompt?.method === method && prompt.value === value) {
                prompt.dialog.setEntered(entered);
                invocation.return_value(null);
                return;
            }

            clearPrompt();
            const current = { method, value, invocation: display ? null : invocation };
            try {
                current.dialog = showPrompt({ method, value, entered, name: deviceName(device.name), address: device.mac },
                    answer => {
                        if (prompt !== current) return;
                        if (answer !== null && (method === 'RequestPinCode' || method === 'RequestPasskey') &&
                            !validCode(method, answer)) return;

                        prompt = null;
                        current.dialog.close();
                        if (answer === null) {
                            dismissed = true;
                            if (display) cancellable.cancel();
                            else invocation.return_dbus_error('org.bluez.Error.Rejected', 'Pairing declined');
                        } else if (method === 'RequestPinCode') {
                            invocation.return_value(new GLib.Variant('(s)', [answer]));
                        } else if (method === 'RequestPasskey') {
                            invocation.return_value(new GLib.Variant('(u)', [Number(answer)]));
                        } else {
                            invocation.return_value(null);
                        }
                    });
            } catch {
                invocation.return_dbus_error('org.bluez.Error.Canceled', 'Could not show pairing prompt');
                cancellable.cancel();
                return;
            }
            prompt = current;
            // BlueZ sends these messages to display a code. The remote device
            // still has to enter it. There is no confirmation reply to wait for.
            if (display) invocation.return_value(null);
        };
        const handlers = Object.fromEntries(AGENT.methods.map(({ name }) => [
            `${name}Async`, (args, invocation) => handle(name, args, invocation),
        ]));
        exported = Gio.DBusExportedObject.wrapJSObject(AGENT, handlers);
        exported.export(bus, AGENT_PATH);
        await call(owner, '/org/bluez', 'org.bluez.AgentManager1', 'RegisterAgent',
            new GLib.Variant('(os)', [AGENT_PATH, 'KeyboardDisplay']));
        registered = true;

        pairing = true;
        try {
            await call(owner, matchingPath, 'org.bluez.Device1', 'Pair', null, '()', pairTimeoutMs);
        } catch (error) {
            pairing = false;
            const timedOut = error.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.TIMED_OUT);
            if (timedOut || cancellable.is_cancelled()) {
                clearPrompt();
                try {
                    await call(owner, matchingPath, 'org.bluez.Device1', 'CancelPairing',
                        null, '()', CANCEL_TIMEOUT_MS, null);
                } catch {
                    // BlueZ may have ended the attempt before receiving CancelPairing.
                }
            }
            if (timedOut && !dismissed) throw new Error('Pairing timed out. Put the device in pairing mode and try again.');
            throw error;
        }
        return !dismissed && !cancellable.is_cancelled();
    } catch (error) {
        if (dismissed || cancellable.is_cancelled()) return false;
        throw error;
    } finally {
        pairing = false;
        clearPrompt();
        exported?.unexport();
        if (registered && !released && owner && bus && !bus.is_closed()) {
            try {
                await call(owner, '/org/bluez', 'org.bluez.AgentManager1', 'UnregisterAgent',
                    new GLib.Variant('(o)', [AGENT_PATH]), '()', CANCEL_TIMEOUT_MS, null);
            } catch {
                // BlueZ may have already removed the agent or left the bus.
            }
        }
        if (bus && !bus.is_closed()) {
            try { await bus.close(null); } catch { /* The bus already disconnected. */ }
        }
    }
}

export function showPairingDialog(parent, { method, name, address, value, entered }, respond) {
    let title;
    let detail;
    let action;
    let code;
    const input = method === 'RequestPinCode' || method === 'RequestPasskey';

    switch (method) {
        case 'RequestPinCode':
            title = 'Enter the Bluetooth PIN';
            detail = 'Enter the PIN shown on the device or listed in its manual.';
            action = 'Pair';
            break;
        case 'DisplayPinCode':
            title = 'Type this PIN on the keyboard';
            detail = 'Press Enter on the keyboard after typing the PIN.';
            code = value;
            break;
        case 'RequestPasskey':
            title = 'Enter the Bluetooth passkey';
            detail = 'Enter the numeric passkey shown on the device.';
            action = 'Pair';
            break;
        case 'DisplayPasskey':
            title = 'Type this passkey on the device';
            detail = 'If you are pairing a keyboard, type the passkey and press Enter.';
            code = String(value).padStart(6, '0');
            break;
        case 'RequestConfirmation':
            title = 'Confirm the Bluetooth code';
            detail = 'Does this code match the one on your other device?';
            code = String(value).padStart(6, '0');
            action = 'Codes match';
            break;
        case 'RequestAuthorization':
            title = 'Allow Bluetooth pairing?';
            detail = 'Allow this device to pair without a code?';
            action = 'Allow pairing';
            break;
        case 'AuthorizeService':
            title = 'Allow Bluetooth service access?';
            detail = 'This device wants to use a Bluetooth service. Allow it only if you expect this request.';
            code = value;
            action = 'Allow access';
            break;
    }

    const win = new Gtk.Window({
        css_classes: ['workspace-settings', 'settings-dialog'],
        application: parent?.get_application?.() ?? null,
        title: 'Bluetooth pairing', transient_for: parent ?? null, modal: true,
        resizable: false, default_width: 400,
    });
    const signals = [];
    const on = (object, signal, callback) => {
        const id = object.connect(signal, callback);
        signals.push([object, id]);
    };
    let closed = false;
    const box = new Gtk.Box({
        orientation: Gtk.Orientation.VERTICAL, spacing: 12,
        margin_top: 24, margin_bottom: 24, margin_start: 24, margin_end: 24,
    });
    const label = (text, css) => {
        const widget = new Gtk.Label({ label: text, wrap: true, wrap_mode: Pango.WrapMode.WORD_CHAR,
            max_width_chars: 44, justify: Gtk.Justification.CENTER });
        if (css) widget.add_css_class(css);
        box.append(widget);
        return widget;
    };
    label(title, 'title-2');
    const device = label('', null);
    device.set_markup(`<b>${GLib.markup_escape_text(name, -1)}</b>`);
    label(address, 'dim-label');
    label(detail, null);
    if (code !== undefined) {
        const service = method === 'AuthorizeService';
        label(code, service ? null : 'title-1').add_css_class('monospace');
    }
    const progress = method === 'DisplayPasskey' ? label('', 'dim-label') : null;
    const setEntered = count => {
        if (!closed) progress?.set_label(`${Math.min(count, 6)} of 6 digits entered`);
    };
    if (progress) setEntered(entered);

    const entry = input ? new Gtk.Entry({
        max_length: method === 'RequestPasskey' ? 6 : 16,
        input_purpose: method === 'RequestPasskey' ? Gtk.InputPurpose.DIGITS : Gtk.InputPurpose.FREE_FORM,
        placeholder_text: method === 'RequestPasskey' ? 'Passkey' : 'PIN',
    }) : null;
    if (entry) box.append(entry);

    const buttons = new Gtk.Box({ spacing: 8, homogeneous: true, margin_top: 8 });
    const cancel = new Gtk.Button({ label: 'Cancel' });
    on(cancel, 'clicked', () => respond(null));
    buttons.append(cancel);
    if (action) {
        const accept = new Gtk.Button({ label: action, sensitive: !entry });
        accept.add_css_class('suggested-action');
        on(accept, 'clicked', () => respond(entry ? entry.get_text() : true));
        if (entry) {
            on(entry, 'changed', () => accept.set_sensitive(validCode(method, entry.get_text())));
            on(entry, 'activate', () => {
                if (accept.get_sensitive()) accept.emit('clicked');
            });
        }
        buttons.append(accept);
    }
    box.append(buttons);
    win.set_child(box);

    const keys = new Gtk.EventControllerKey({ propagation_phase: Gtk.PropagationPhase.CAPTURE });
    // Disconnect signal handlers and detach the controller and child tree on
    // close so GJS does not keep the window alive through closure cycles.
    const close = () => {
        if (closed) return;
        closed = true;
        for (const [object, id] of signals.splice(0)) object.disconnect(id);
        win.remove_controller(keys);
        win.set_child(null);
        win.set_transient_for(null);
        win.destroy();
    };
    on(win, 'close-request', () => {
        respond(null);
        close();
        return true;
    });
    on(keys, 'key-pressed', (_controller, key) => {
        if (key !== Gdk.KEY_Escape) return false;
        respond(null);
        return true;
    });
    win.add_controller(keys);
    win.present();
    (entry ?? cancel).grab_focus();
    return { close, setEntered };
}

function lookupString(dict, key) {
    const value = dict.lookup_value(key, STR_TYPE);
    return value ? value.get_string()[0] : undefined;
}

function lookupBool(dict, key) {
    const value = dict.lookup_value(key, BOOL_TYPE);
    return value ? value.get_boolean() : undefined;
}

function lookupPath(dict, key) {
    const value = dict.lookup_value(key, PATH_TYPE);
    return value ? value.get_string()[0] : undefined;
}

function lookupMac(dict) {
    const raw = lookupString(dict, 'Address');
    if (raw === undefined) return undefined;
    const normalized = raw.toUpperCase();
    return MAC.test(normalized) ? normalized : undefined;
}

function updateFields(next, updates) {
    let changed = false;
    for (const [key, value] of updates) {
        if (value !== undefined && next[key] !== value) {
            next[key] = value;
            changed = true;
        }
    }
    return changed;
}

function applyAdapterProps(adapters, path, props) {
    const prev = adapters.get(path);
    const next = prev ? { ...prev } : { path, address: null, alias: '', name: '', powered: false };
    const changed = updateFields(next, [
        ['address', lookupMac(props)],
        ['alias', lookupString(props, 'Alias')],
        ['name', lookupString(props, 'Name')],
        ['powered', lookupBool(props, 'Powered')],
    ]);
    if (!next.address) return false;
    if (!prev || changed) {
        adapters.set(path, next);
        return true;
    }
    return false;
}

function evictDisposableDevice(devices) {
    for (const [key, entry] of devices) {
        if (!entry.paired && !entry.connected) {
            devices.delete(key);
            return true;
        }
    }
    return false;
}

function applyDeviceProps(devices, path, props, maxDevices) {
    const prev = devices.get(path);
    const next = prev ? { ...prev } : { path, adapter: null, mac: null, alias: '', name: '', paired: false, connected: false };
    const changed = updateFields(next, [
        ['adapter', lookupPath(props, 'Adapter')],
        ['mac', lookupMac(props)],
        ['alias', lookupString(props, 'Alias')],
        ['name', lookupString(props, 'Name')],
        ['paired', lookupBool(props, 'Paired')],
        ['connected', lookupBool(props, 'Connected')],
    ]);
    if (!next.mac || !next.adapter) return false;
    if (!prev) {
        if (devices.size >= maxDevices && !evictDisposableDevice(devices) && !next.paired && !next.connected) {
            return false;
        }
        devices.set(path, next);
        return true;
    }
    if (changed) {
        devices.set(path, next);
        return true;
    }
    return false;
}

function removeObjectInterfaces(adapters, devices, path, ifaces) {
    let changed = false;
    if (ifaces.includes(ADAPTER_IFACE) && adapters.delete(path)) {
        changed = true;
        for (const [devPath, dev] of devices) {
            if (dev.adapter === path) devices.delete(devPath);
        }
    }
    if (ifaces.includes(DEVICE_IFACE) && devices.delete(path)) changed = true;
    return changed;
}

// Track BlueZ adapters and devices from ObjectManager and PropertiesChanged
// signals instead of polling bluetoothctl. Signals received while a
// GetManagedObjects call is in flight are replayed onto the snapshot so no
// state change is lost.
export function watchBluezState(onChange, {
    bus = null,
    maxDevices = MAX_TRACKED_DEVICES,
    coalesceMs = NOTIFY_COALESCE_MS,
} = {}) {
    let conn = bus;
    let active = false;
    let ready = false;
    let adapters = new Map();
    let devices = new Map();
    let journal = null;
    let syncGen = 0;
    let syncCancel = null;
    let notifyTimer = 0;
    /** The lists came from this BlueZ, and its signals have reached them since. */
    let current = false;
    const subIds = [];

    const snapshot = () => {
        const sortedPaths = [...adapters.keys()].sort();
        const primary = sortedPaths.length ? adapters.get(sortedPaths[0]) : null;
        if (!primary) return { ready, adapter: null, devices: [] };
        const adapter = {
            path: primary.path,
            address: primary.address,
            alias: (primary.alias || primary.name || 'Adapter').trim() || 'Adapter',
            powered: primary.powered,
        };
        const list = [];
        for (const dev of devices.values()) {
            if (dev.adapter !== primary.path) continue;
            list.push({
                path: dev.path,
                mac: dev.mac,
                name: deviceName(dev.alias || dev.name || dev.mac),
                paired: dev.paired,
                connected: dev.connected,
            });
        }
        return { ready, adapter, devices: list };
    };

    const cancelNotify = () => {
        if (notifyTimer) {
            GLib.source_remove(notifyTimer);
            notifyTimer = 0;
        }
    };

    const notifyNow = () => {
        cancelNotify();
        if (active) onChange(snapshot());
    };

    const scheduleNotify = () => {
        if (!active || !ready || notifyTimer) return;
        if (coalesceMs <= 0) {
            notifyNow();
            return;
        }
        notifyTimer = GLib.timeout_add(GLib.PRIORITY_DEFAULT, coalesceMs, () => {
            notifyTimer = 0;
            if (active) onChange(snapshot());
            return GLib.SOURCE_REMOVE;
        });
    };

    const recordAndApply = (applyFn) => {
        if (journal && journal.length < MAX_JOURNAL_ENTRIES) journal.push(applyFn);
        if (applyFn(adapters, devices)) scheduleNotify();
    };

    const sync = async () => {
        if (!active || !conn) return snapshot();
        const gen = ++syncGen;
        syncCancel?.cancel();
        const cancel = new Gio.Cancellable();
        syncCancel = cancel;
        journal = [];
        try {
            const reply = await conn.call(BLUEZ, '/', OBJECT_MANAGER_IFACE, 'GetManagedObjects',
                null, MANAGED_OBJECTS_TYPE, Gio.DBusCallFlags.NO_AUTO_START, CALL_TIMEOUT_MS, cancel);
            if (!active || gen !== syncGen) return snapshot();

            const nextAdapters = new Map();
            const nextDevices = new Map();
            const objs = reply.get_child_value(0);
            const count = objs.n_children();
            for (let i = 0; i < count; i++) {
                const entry = objs.get_child_value(i);
                const path = entry.get_child_value(0).get_string()[0];
                const ifaces = entry.get_child_value(1);
                const adapterProps = ifaces.lookup_value(ADAPTER_IFACE, null);
                if (adapterProps) applyAdapterProps(nextAdapters, path, adapterProps);
                const deviceProps = ifaces.lookup_value(DEVICE_IFACE, null);
                if (deviceProps) applyDeviceProps(nextDevices, path, deviceProps, maxDevices);
            }
            const missed = journal;
            journal = null;
            if (missed) {
                for (const replay of missed) replay(nextAdapters, nextDevices);
            }
            adapters = nextAdapters;
            devices = nextDevices;
            current = true;
            ready = true;
            notifyNow();
        } catch (error) {
            if (!active || gen !== syncGen || error.matches?.(Gio.IOErrorEnum, Gio.IOErrorEnum.CANCELLED)) {
                return snapshot();
            }
            journal = null;
            if (!current) {
                adapters.clear();
                devices.clear();
            }
            ready = true;
            notifyNow();
        }
        return snapshot();
    };

    const subscribe = (sender, iface, member, path, arg0, handler) => {
        const id = conn.signal_subscribe(sender, iface, member, path, arg0, Gio.DBusSignalFlags.NONE,
            (_c, _s, objPath, _i, _m, params) => {
                if (!active) return;
                try {
                    handler(objPath, params);
                } catch (error) {
                    logError(error, `workspace-settings: BlueZ ${member} handler failed`);
                }
            });
        subIds.push(id);
    };

    const start = () => {
        if (active) return;
        active = true;
        if (!conn) {
            try {
                conn = Gio.DBus.system;
            } catch {
                ready = true;
                notifyNow();
                return;
            }
        }
        subscribe(BLUEZ, OBJECT_MANAGER_IFACE, 'InterfacesAdded', '/', null, (_path, params) => {
            const objPath = params.get_child_value(0).get_string()[0];
            const ifaces = params.get_child_value(1);
            const adapterProps = ifaces.lookup_value(ADAPTER_IFACE, null);
            const deviceProps = ifaces.lookup_value(DEVICE_IFACE, null);
            if (!adapterProps && !deviceProps) return;
            recordAndApply((a, d) => {
                let changed = false;
                if (adapterProps && applyAdapterProps(a, objPath, adapterProps)) changed = true;
                if (deviceProps && applyDeviceProps(d, objPath, deviceProps, maxDevices)) changed = true;
                return changed;
            });
        });
        subscribe(BLUEZ, OBJECT_MANAGER_IFACE, 'InterfacesRemoved', '/', null, (_path, params) => {
            const objPath = params.get_child_value(0).get_string()[0];
            const ifaces = params.get_child_value(1).get_strv();
            if (!ifaces.includes(ADAPTER_IFACE) && !ifaces.includes(DEVICE_IFACE)) return;
            recordAndApply((a, d) => removeObjectInterfaces(a, d, objPath, ifaces));
        });
        subscribe(BLUEZ, PROPS_IFACE, 'PropertiesChanged', null, ADAPTER_IFACE, (objPath, params) => {
            const props = params.get_child_value(1);
            recordAndApply((a) => applyAdapterProps(a, objPath, props));
        });
        subscribe(BLUEZ, PROPS_IFACE, 'PropertiesChanged', null, DEVICE_IFACE, (objPath, params) => {
            const props = params.get_child_value(1);
            // The signal has only what changed. Read a device that is not in the list as a whole.
            if (ready && !devices.has(objPath) && (lookupBool(props, 'Paired') || lookupBool(props, 'Connected'))) sync();
            recordAndApply((_a, d) => applyDeviceProps(d, objPath, props, maxDevices));
        });
        subscribe('org.freedesktop.DBus', 'org.freedesktop.DBus', 'NameOwnerChanged',
            '/org/freedesktop/DBus', BLUEZ, (_path, params) => {
                const newOwner = params.get_child_value(2).get_string()[0];
                current = false;
                if (newOwner) {
                    sync();
                    return;
                }
                syncGen++;
                syncCancel?.cancel();
                syncCancel = null;
                journal = null;
                adapters.clear();
                devices.clear();
                ready = true;
                notifyNow();
            });
        sync();
    };

    const stop = () => {
        if (!active) return;
        active = false;
        current = false;
        syncGen++;
        syncCancel?.cancel();
        syncCancel = null;
        journal = null;
        cancelNotify();
        for (const id of subIds.splice(0)) {
            try { conn?.signal_unsubscribe(id); } catch { /* connection closed */ }
        }
    };

    return { start, stop, sync, snapshot };
}
