import Gio from 'gi://Gio';
import GLib from 'gi://GLib';

Gio._promisify(Gio.DBusConnection, 'new_for_address', 'new_for_address_finish');
Gio._promisify(Gio.DBusConnection.prototype, 'call', 'call_finish');
Gio._promisify(Gio.DBusConnection.prototype, 'close', 'close_finish');

export const ADAPTER = '00:01:02:03:04:05';
export const DEVICE = { mac: '01:02:03:04:05:06', name: 'Test keyboard' };
const ADAPTER_PATH = '/org/bluez/hci0';
export const DEVICE_PATH = ADAPTER_PATH + '/dev_01_02_03_04_05_06';
const OTHER_ADAPTER = '/org/bluez/hci1';

function call(bus, to, path, iface, method, params = null, reply = '()') {
    return bus.call(to, path, iface, method, params, new GLib.VariantType(reply),
        Gio.DBusCallFlags.NO_AUTO_START, 3_000, null);
}

export async function openMockBluez() {
    const address = GLib.getenv('WORKSPACE_TEST_BUS_ADDRESS');
    if (!address || address !== GLib.getenv('DBUS_SESSION_BUS_ADDRESS') ||
        address === Gio.dbus_address_get_for_bus_sync(Gio.BusType.SYSTEM, null)) {
        throw new Error('Run this test on a private dbus-run-session with WORKSPACE_TEST_BUS_ADDRESS set.');
    }
    const connect = () => Gio.DBusConnection.new_for_address(address,
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION,
        null, null);
    const bus = await connect();
    const stranger = await connect();
    const acquired = await call(bus, 'org.freedesktop.DBus', '/org/freedesktop/DBus', 'org.freedesktop.DBus',
        'RequestName', new GLib.Variant('(su)', ['org.bluez', 4]), '(u)');
    if (acquired.deepUnpack()[0] !== 1) throw new Error('The mock could not own org.bluez');

    let agent;
    let lastAgent;
    let pending;
    const mock = {
        address,
        registrations: 0,
        unregistrations: 0,
        cancellations: 0,
        get activeAgent() { return agent; },
        onPair: () => { throw new Error('Unexpected Pair call'); },
        agent(method, signature = '()', args = [], reply = '()', fromBluez = true) {
            const target = agent ?? lastAgent;
            return call(fromBluez ? bus : stranger, target.owner, target.path, 'org.bluez.Agent1',
                method, new GLib.Variant(signature, args), reply);
        },
        complete() {
            pending.return_value(null);
            pending = null;
        },
        fail(error = 'org.bluez.Error.AuthenticationRejected') {
            pending.return_dbus_error(error, 'Pairing failed');
            pending = null;
        },
    };

    const device = (adapter, { mac = DEVICE.mac, alias = DEVICE.name, paired = false, connected = false } = {}) => ({
        Address: new GLib.Variant('s', mac),
        Adapter: new GLib.Variant('o', adapter),
        Alias: new GLib.Variant('s', alias),
        Paired: new GLib.Variant('b', paired),
        Connected: new GLib.Variant('b', connected),
    });
    const adapterProps = (address, { alias = 'Test adapter', powered = true } = {}) => ({
        Address: new GLib.Variant('s', address),
        Alias: new GLib.Variant('s', alias),
        Powered: new GLib.Variant('b', powered),
    });
    let currentObjects = {
        [OTHER_ADAPTER]: { 'org.bluez.Adapter1': adapterProps('10:11:12:13:14:15', { alias: 'Other adapter' }) },
        [OTHER_ADAPTER + '/dev_01_02_03_04_05_06']: { 'org.bluez.Device1': device(OTHER_ADAPTER) },
        [ADAPTER_PATH]: { 'org.bluez.Adapter1': adapterProps(ADAPTER) },
        [DEVICE_PATH]: { 'org.bluez.Device1': device(ADAPTER_PATH) },
    };
    let heldManagedObjects = null;
    let holdNextManagedObjects = false;
    let failNextManagedObjects = false;

    mock.managedObjectsCalls = 0;
    mock.connectClient = () => connect();
    mock.setObjects = (next) => { currentObjects = next; };
    mock.holdNextGetManagedObjects = () => {
        holdNextManagedObjects = true;
        return new Promise((resolve) => { heldManagedObjects = resolve; });
    };
    mock.failNextGetManagedObjects = () => { failNextManagedObjects = true; };
    mock.emitInterfacesAdded = (path, interfaces) => {
        bus.emit_signal(null, '/', 'org.freedesktop.DBus.ObjectManager', 'InterfacesAdded',
            new GLib.Variant('(oa{sa{sv}})', [path, interfaces]));
    };
    mock.emitInterfacesRemoved = (path, interfaces) => {
        bus.emit_signal(null, '/', 'org.freedesktop.DBus.ObjectManager', 'InterfacesRemoved',
            new GLib.Variant('(oas)', [path, interfaces]));
    };
    mock.emitPropertiesChanged = (path, iface, changed) => {
        bus.emit_signal(null, path, 'org.freedesktop.DBus.Properties', 'PropertiesChanged',
            new GLib.Variant('(sa{sv}as)', [iface, changed, []]));
    };
    mock.releaseBusName = () => call(bus, 'org.freedesktop.DBus', '/org/freedesktop/DBus',
        'org.freedesktop.DBus', 'ReleaseName', new GLib.Variant('(s)', ['org.bluez']), '(u)');
    mock.acquireBusName = () => call(bus, 'org.freedesktop.DBus', '/org/freedesktop/DBus',
        'org.freedesktop.DBus', 'RequestName', new GLib.Variant('(su)', ['org.bluez', 4]), '(u)');
    mock.deviceProps = device;
    mock.adapterProps = adapterProps;

    const exported = [];
    function expose(path, iface, methods, handlers) {
        const object = Gio.DBusExportedObject.wrapJSObject(
            `<node><interface name="${iface}">${methods}</interface></node>`, handlers);
        object.export(bus, path);
        exported.push(object);
    }
    expose('/', 'org.freedesktop.DBus.ObjectManager',
        '<method name="GetManagedObjects"><arg type="a{oa{sa{sv}}}" direction="out"/></method>', {
            GetManagedObjectsAsync(_args, invocation) {
                mock.managedObjectsCalls++;
                const reply = () => invocation.return_value(new GLib.Variant('(a{oa{sa{sv}}})', [currentObjects]));
                if (failNextManagedObjects) {
                    failNextManagedObjects = false;
                    invocation.return_dbus_error('org.bluez.Error.Failed', 'Busy');
                    return;
                }
                if (holdNextManagedObjects) {
                    holdNextManagedObjects = false;
                    const resolve = heldManagedObjects;
                    heldManagedObjects = null;
                    resolve(reply);
                    return;
                }
                reply();
            },
        });
    expose('/org/bluez', 'org.bluez.AgentManager1',
        '<method name="RegisterAgent"><arg type="o" direction="in"/><arg type="s" direction="in"/></method>' +
        '<method name="UnregisterAgent"><arg type="o" direction="in"/></method>', {
            RegisterAgentAsync([path, capability], invocation) {
                if (capability !== 'KeyboardDisplay') {
                    invocation.return_dbus_error('org.bluez.Error.InvalidArguments', 'Expected KeyboardDisplay');
                    return;
                }
                agent = { owner: invocation.get_sender(), path };
                lastAgent = agent;
                mock.registrations++;
                invocation.return_value(null);
            },
            UnregisterAgentAsync([path], invocation) {
                if (!agent || agent.owner !== invocation.get_sender() || agent.path !== path) {
                    invocation.return_dbus_error('org.bluez.Error.DoesNotExist', 'Agent is not registered');
                    return;
                }
                agent = null;
                mock.unregistrations++;
                invocation.return_value(null);
            },
        });
    expose(DEVICE_PATH, 'org.bluez.Device1', '<method name="Pair"/><method name="CancelPairing"/>', {
        PairAsync(_args, invocation) {
            if (invocation.get_sender() !== agent?.owner) {
                invocation.return_dbus_error('org.bluez.Error.Rejected', 'Pair must use the agent connection');
                return;
            }
            pending = invocation;
            mock.onPair();
        },
        CancelPairingAsync(_args, invocation) {
            mock.cancellations++;
            if (pending) mock.fail('org.bluez.Error.AuthenticationCanceled');
            invocation.return_value(null);
        },
    });
    mock.close = async () => {
        for (const object of exported) object.unexport();
        await stranger.close(null);
        await bus.close(null);
    };
    return mock;
}
